// web 存储与字节仓：localStorage 持久化 + cookie 双 op + blob 注册 + 图片字节 — split out of the god file (ratchet, #75).

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;

use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, FromV8Arg, ToV8Object, v8_str_map_obj};
use diting_runtime::state::OpState;

use crate::storage_disk::{maybe_prune_storage_dirs, read_storage_entries, write_storage_entries};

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
    let seq = gs.js_network_events.len() + 1;
    gs.push_js_network_event(super::JsNetworkEvent {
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
    super::layout_run::clear_thread_iframe_geom_cache();
    gs.incremental_sessions.borrow_mut().clear();
}

/// Trim [`JsState::image_bytes`] on iframe teardown when fetched image bodies
/// exceed a modest cross-suite budget (`16` entries / `4 MiB`), preferring to
/// keep URLs still referenced by connected main-document `<img>` elements.
#[cfg(feature = "screenshot")]
pub(crate) fn trim_image_bytes_on_iframe_unload(gs: &JsState) {
    const TRIM_CAP: usize = 16;
    const TRIM_BYTES: usize = 4 * 1024 * 1024;
    let mut map = gs.image_bytes.borrow_mut();
    if map.is_empty() {
        return;
    }
    let mut total_bytes: usize = map
        .values()
        .map(|v| v.len())
        .fold(0usize, usize::saturating_add);
    if map.len() <= TRIM_CAP && total_bytes <= TRIM_BYTES {
        return;
    }
    let main_srcs: Vec<String> = gs
        .dom
        .as_ref()
        .map(|dom| {
            let mut srcs = Vec::new();
            if let Ok(imgs) = dom.query_selector_all("img[src]") {
                for id in imgs {
                    if dom.is_connected(id)
                        && let Some(src) = dom
                            .with_node(id, |n| n.get_attribute("src").map(str::to_string))
                            .flatten()
                        && !src.is_empty()
                    {
                        srcs.push(src);
                    }
                }
            }
            srcs
        })
        .unwrap_or_default();
    let is_main_img = |url: &str| {
        main_srcs.iter().any(|s| {
            let st = s.trim();
            url == st || (!st.is_empty() && url.ends_with(st.trim_start_matches('.')))
        })
    };
    let mut order = gs.image_order.borrow_mut();
    // Pass 1: evict non-main-document image entries first.
    if !main_srcs.is_empty() {
        let mut i = 0usize;
        while i < order.len() && (map.len() > TRIM_CAP || total_bytes > TRIM_BYTES) {
            if !is_main_img(&order[i]) {
                if let Some(u) = order.remove(i)
                    && let Some(removed) = map.remove(&u)
                {
                    total_bytes = total_bytes.saturating_sub(removed.len());
                }
            } else {
                i += 1;
            }
        }
    }
    // Pass 2: FIFO evict oldest entries until within budget.
    while map.len() > TRIM_CAP || total_bytes > TRIM_BYTES {
        let Some(oldest) = order.pop_front() else {
            map.clear();
            break;
        };
        if let Some(removed) = map.remove(&oldest) {
            total_bytes = total_bytes.saturating_sub(removed.len());
        }
    }
    if map.is_empty() {
        map.shrink_to_fit();
        order.clear();
        order.shrink_to_fit();
    }
}

fn resolve_cookie_url_with_site(
    realm_url_str: &str,
    doc_url_str: &str,
) -> Option<(url::Url, bool)> {
    let realm = url::Url::parse(realm_url_str).ok()?;
    let (url_part, chain_part) = doc_url_str.split_once('\0').unwrap_or((doc_url_str, ""));
    let trimmed = url_part.trim();
    let cand = if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed.eq_ignore_ascii_case("about:srcdoc")
    {
        realm.clone()
    } else {
        let u = url::Url::parse(trimmed).ok()?;
        if !matches!(u.scheme(), "http" | "https") {
            return None;
        }
        u
    };
    let mut same_site = diting_net::site::is_same_site(&realm, &cand);
    if same_site && !chain_part.is_empty() {
        for anc in chain_part.split('\n').filter(|s| !s.is_empty()) {
            if anc == "null" {
                same_site = false;
                break;
            }
            if let Ok(anc_u) = url::Url::parse(anc)
                && !diting_net::site::is_same_site(&anc_u, &cand)
            {
                same_site = false;
                break;
            }
        }
    }
    Some((cand, same_site))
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
    let Some((url, same_site)) = resolve_cookie_url_with_site(&gs.document.url(), doc_url) else {
        return String::new();
    };
    jar.get_js_visible_cookies_in_context(&url, same_site)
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
    let Some((url, same_site)) = resolve_cookie_url_with_site(&gs.document.url(), doc_url) else {
        return;
    };
    jar.set_cookie_from_js_in_context(cookie_str, &url, same_site);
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
/// Global cap on distinct disk-backed origins retained in-memory per storage
/// table (`LOCAL_STORAGE` / `IDB_STORAGE`), with LRU eviction keeping active
/// origins resident while bounding multi-origin memory growth.
const MAX_STORAGE_ORIGINS: usize = 64;
/// Global total-byte cap across disk-backed origins per table (64 MiB),
/// still allowing any single active origin up to `MAX_ORIGIN_STORAGE_BYTES`.
const MAX_TOTAL_STORAGE_BYTES: usize = 64 * 1024 * 1024;
/// Separate cap for memory-only partitioned buckets (`account:*`, `wd:*`,
/// `cdp:*` — keys containing `"::"`) so disk-backed browsing can never evict
/// live account, WebDriver, or incognito CDP storage.
const MAX_PARTITIONED_ORIGINS: usize = 512;
const MAX_PARTITIONED_STORAGE_BYTES: usize = 128 * 1024 * 1024;
/// Cap on per-key epoch tracking entries before folding into `base_epoch`.
const MAX_STORAGE_EPOCH_KEYS: usize = 4096;
/// Cap on `*_LOADED` disk-probe sets so visiting thousands of empty origins
/// cannot accumulate unbounded origin strings in memory.
const MAX_STORAGE_LOADED: usize = MAX_STORAGE_ORIGINS * 4;

#[inline]
fn is_partitioned_key(key: &str) -> bool {
    key.contains("::")
}

struct StorageBucket {
    entries: HashMap<String, String>,
    bytes: usize,
    last_used: u64,
}

type EvictedOrigins = Vec<(String, HashMap<String, String>)>;

pub(super) struct OriginStorageCache {
    buckets: HashMap<String, StorageBucket>,
    disk_origins: usize,
    total_bytes: usize,
    part_origins: usize,
    part_bytes: usize,
    tick: u64,
    max_origins: usize,
    max_total_bytes: usize,
    base_epoch: u64,
    next_epoch: u64,
    key_epochs: HashMap<String, u64>,
}

impl OriginStorageCache {
    fn new() -> Self {
        Self::with_limits(MAX_STORAGE_ORIGINS, MAX_TOTAL_STORAGE_BYTES)
    }

    fn with_limits(max_origins: usize, max_total_bytes: usize) -> Self {
        Self {
            buckets: HashMap::new(),
            disk_origins: 0,
            total_bytes: 0,
            part_origins: 0,
            part_bytes: 0,
            tick: 0,
            max_origins,
            max_total_bytes,
            base_epoch: 1,
            next_epoch: 2,
            key_epochs: HashMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn alloc_epoch(&mut self) -> u64 {
        let ep = self.next_epoch;
        self.next_epoch = self.next_epoch.saturating_add(1).max(2);
        ep
    }

    fn epoch_for(&self, key: &str) -> u64 {
        self.key_epochs.get(key).copied().unwrap_or(self.base_epoch)
    }

    fn bump_key_epoch(&mut self, key: &str) -> u64 {
        let ep = self.alloc_epoch();
        if self.key_epochs.len() >= MAX_STORAGE_EPOCH_KEYS && !self.key_epochs.contains_key(key) {
            self.base_epoch = ep;
            self.key_epochs.clear();
            let next = self.alloc_epoch();
            self.key_epochs.insert(key.to_string(), next);
            return next;
        }
        self.key_epochs.insert(key.to_string(), ep);
        ep
    }

    fn bump_prefix_epochs(&mut self, prefix: &str) {
        let ep = self.alloc_epoch();
        let matched: Vec<String> = self
            .key_epochs
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        for k in matched {
            self.key_epochs.insert(k, ep);
        }
    }

    fn account_insert(&mut self, key: &str, bytes: usize) {
        if is_partitioned_key(key) {
            self.part_origins = self.part_origins.saturating_add(1);
            self.part_bytes = self.part_bytes.saturating_add(bytes);
        } else {
            self.disk_origins = self.disk_origins.saturating_add(1);
            self.total_bytes = self.total_bytes.saturating_add(bytes);
        }
    }

    fn account_remove(&mut self, key: &str, bytes: usize) {
        if is_partitioned_key(key) {
            self.part_origins = self.part_origins.saturating_sub(1);
            self.part_bytes = self.part_bytes.saturating_sub(bytes);
        } else {
            self.disk_origins = self.disk_origins.saturating_sub(1);
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    fn account_replace_bytes(&mut self, key: &str, old_bytes: usize, new_bytes: usize) {
        if is_partitioned_key(key) {
            self.part_bytes = self
                .part_bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes);
        } else {
            self.total_bytes = self
                .total_bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes);
        }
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
        let target_part = is_partitioned_key(protected);
        if target_part {
            while self.part_origins > MAX_PARTITIONED_ORIGINS
                || self.part_bytes > MAX_PARTITIONED_STORAGE_BYTES
            {
                let victim = self
                    .buckets
                    .iter()
                    .filter(|(k, _)| is_partitioned_key(k) && k.as_str() != protected)
                    .min_by_key(|(k, b)| (b.last_used, k.as_str()))
                    .map(|(k, _)| k.clone());
                let Some(victim_key) = victim else {
                    break;
                };
                if let Some(removed) = self.buckets.remove(&victim_key) {
                    self.account_remove(&victim_key, removed.bytes);
                    evicted.push((victim_key, removed.entries));
                }
            }
        } else {
            // Disk-backed LRU NEVER evicts memory-only partitioned buckets (`::`).
            while self.disk_origins > self.max_origins || self.total_bytes > self.max_total_bytes {
                let victim = self
                    .buckets
                    .iter()
                    .filter(|(k, _)| !is_partitioned_key(k) && k.as_str() != protected)
                    .min_by_key(|(k, b)| (b.last_used, k.as_str()))
                    .map(|(k, _)| k.clone());
                let Some(victim_key) = victim else {
                    break;
                };
                if let Some(removed) = self.buckets.remove(&victim_key) {
                    self.account_remove(&victim_key, removed.bytes);
                    evicted.push((victim_key, removed.entries));
                }
            }
        }
        evicted
    }

    fn merge_loaded(
        &mut self,
        key: String,
        entries: HashMap<String, String>,
        overwrite_existing: bool,
    ) -> EvictedOrigins {
        let tick = self.next_tick();
        if let Some(bucket) = self.buckets.get_mut(&key) {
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
            let new_bytes = bucket.bytes;
            self.account_replace_bytes(&key, old_bytes, new_bytes);
        } else {
            let bytes = bucket_bytes(&entries);
            self.buckets.insert(
                key.clone(),
                StorageBucket {
                    entries,
                    bytes,
                    last_used: tick,
                },
            );
            self.account_insert(&key, bytes);
        }
        self.evict_lru_except(&key)
    }

    fn apply_write(&mut self, key: &str, write: &StorageWrite) -> (bool, EvictedOrigins) {
        let tick = self.next_tick();
        if let Some(bucket) = self.buckets.get_mut(key) {
            if !apply_storage_write(&mut bucket.entries, write) {
                return (false, Vec::new());
            }
            let old_bytes = bucket.bytes;
            bucket.bytes = bucket_bytes(&bucket.entries);
            bucket.last_used = tick;
            let new_bytes = bucket.bytes;
            self.account_replace_bytes(key, old_bytes, new_bytes);
            self.bump_key_epoch(key);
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
        self.account_insert(key, bytes);
        self.bump_key_epoch(key);
        let evicted = self.evict_lru_except(key);
        (true, evicted)
    }

    fn retain_keys<F>(&mut self, mut keep: F)
    where
        F: FnMut(&str) -> bool,
    {
        let mut drop_keys = Vec::new();
        for k in self.buckets.keys() {
            if !keep(k) {
                drop_keys.push(k.clone());
            }
        }
        for k in drop_keys {
            if let Some(b) = self.buckets.remove(&k) {
                self.account_remove(&k, b.bytes);
            }
        }
    }

    fn compact_repack(&mut self) {
        if self.buckets.is_empty() {
            if self.buckets.capacity() > 0 {
                self.buckets = HashMap::new();
            }
            self.disk_origins = 0;
            self.total_bytes = 0;
            self.part_origins = 0;
            self.part_bytes = 0;
            return;
        }
        let non_empty = self
            .buckets
            .values()
            .filter(|b| !b.entries.is_empty())
            .count();
        if non_empty == 0 {
            self.buckets = HashMap::new();
            self.disk_origins = 0;
            self.total_bytes = 0;
            self.part_origins = 0;
            self.part_bytes = 0;
            return;
        }
        let mut fresh = HashMap::with_capacity(non_empty);
        let (mut disk_n, mut disk_b, mut part_n, mut part_b) = (0usize, 0usize, 0usize, 0usize);
        for (origin, bucket) in self.buckets.drain() {
            if bucket.entries.is_empty() {
                continue;
            }
            let mut entries = HashMap::with_capacity(bucket.entries.len());
            for (k, v) in bucket.entries {
                entries.insert(String::from(k.as_str()), String::from(v.as_str()));
            }
            let bytes = bucket_bytes(&entries);
            if is_partitioned_key(&origin) {
                part_n = part_n.saturating_add(1);
                part_b = part_b.saturating_add(bytes);
            } else {
                disk_n = disk_n.saturating_add(1);
                disk_b = disk_b.saturating_add(bytes);
            }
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
        self.disk_origins = disk_n;
        self.total_bytes = disk_b;
        self.part_origins = part_n;
        self.part_bytes = part_b;
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.buckets.clear();
        self.disk_origins = 0;
        self.total_bytes = 0;
        self.part_origins = 0;
        self.part_bytes = 0;
        self.tick = 0;
        let next = self.alloc_epoch();
        self.base_epoch = next;
        self.key_epochs.clear();
    }
}

pub(super) static LOCAL_STORAGE: std::sync::LazyLock<std::sync::Mutex<OriginStorageCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(OriginStorageCache::new()));
pub(super) static LOCAL_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));
pub(super) static IDB_STORAGE: std::sync::LazyLock<std::sync::Mutex<OriginStorageCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(OriginStorageCache::new()));
pub(super) static IDB_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// Dirty disk-backed buckets evicted from the in-memory LRU cache while still
/// awaiting background flush (plus in-flight flush snapshots). Each entry carries
/// a monotonic sequence number so a completing flush never deletes a newer
/// eviction. Keeps V8 threads 100% free of synchronous disk writes while
/// `storage_load_locked` / `idb_load_locked` read them back first to preserve
/// read-your-own-writes consistency.
pub(super) type PendingEvictedMap =
    HashMap<std::path::PathBuf, (u64, std::sync::Arc<HashMap<String, String>>)>;

static NEXT_PENDING_EVICTED_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

pub(super) fn next_pending_evicted_seq() -> u64 {
    NEXT_PENDING_EVICTED_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

static PENDING_EVICTED_LOCAL: std::sync::LazyLock<std::sync::Mutex<PendingEvictedMap>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
static PENDING_EVICTED_IDB: std::sync::LazyLock<std::sync::Mutex<PendingEvictedMap>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

const LEGACY_IDB_PREFIX: &str = "__diting_idb__";

fn origin_bucket_file(subdir: &str, origin: &str) -> Option<std::path::PathBuf> {
    let subdir_path = diting_env::atomic_fs::StorageRoot::resolve().origin_storage_dir(subdir)?;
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
    Some(subdir_path.join(format!("{sanitized}-{:016x}.json", hash)))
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

/// Atomically hand off LRU-evicted dirty buckets into `PENDING_EVICTED_*` and
/// optionally mark an active origin dirty while the caller still holds
/// `*_STORAGE`. Enforces the global lock hierarchy:
/// `STORAGE_FLUSH_IO -> *_STORAGE -> *_LOADED -> *_DIRTY -> PENDING_EVICTED_*`.
fn handoff_evicted_locked(
    loaded_lock: &std::sync::Mutex<HashSet<String>>,
    dirty_lock: &std::sync::Mutex<HashMap<String, std::path::PathBuf>>,
    pending_lock: &std::sync::Mutex<PendingEvictedMap>,
    evicted: EvictedOrigins,
    drop_from_loaded: bool,
    mark_dirty: Option<(&str, std::path::PathBuf)>,
) -> bool {
    if evicted.is_empty() && mark_dirty.is_none() {
        return false;
    }
    if drop_from_loaded && !evicted.is_empty() {
        let mut loaded = loaded_lock.lock().unwrap_or_else(PoisonError::into_inner);
        for (k, _) in &evicted {
            loaded.remove(k);
        }
    }
    let mut schedule = false;
    let mut dirty = dirty_lock.lock().unwrap_or_else(PoisonError::into_inner);
    if !evicted.is_empty() {
        let mut pending = pending_lock.lock().unwrap_or_else(PoisonError::into_inner);
        for (k, entries) in evicted {
            if let Some(path) = dirty.remove(&k) {
                pending.insert(
                    path,
                    (next_pending_evicted_seq(), std::sync::Arc::new(entries)),
                );
                schedule = true;
            }
        }
    }
    if let Some((origin, path)) = mark_dirty {
        dirty.insert(origin.to_string(), path);
        schedule = true;
    }
    schedule
}

pub(super) fn storage_load_locked(origin: &str) {
    {
        let loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if loaded.contains(origin) {
            return;
        }
    }
    let Some(path) = storage_file(origin) else {
        let mut loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loaded.insert(origin.to_string());
        return;
    };
    // Read outside locks so concurrent V8 threads never block behind disk I/O
    // for another origin. Peek `PENDING_EVICTED_LOCAL` first; if a concurrent
    // flush finishes writing and clears the pending entry before we acquire the
    // table locks, fall back to reading from disk BEFORE marking `origin` loaded.
    let has_pending = PENDING_EVICTED_LOCAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(&path);
    let mut disk_entries = if has_pending {
        None
    } else {
        read_storage_entries(&path)
    };
    let mut disk_read_done = !has_pending;
    loop {
        let mut need_disk_fallback = false;
        let mut migrated_idb = HashMap::new();
        let mut schedule = false;
        {
            let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let mut loaded = LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if loaded.contains(origin) {
                return;
            }
            let from_pending = PENDING_EVICTED_LOCAL
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&path)
                .map(|(_, entries)| (*entries).clone());
            if from_pending.is_none() && !disk_read_done {
                need_disk_fallback = true;
            } else {
                if loaded.len() >= MAX_STORAGE_LOADED {
                    loaded.retain(|k| map.contains_key(k));
                }
                loaded.insert(origin.to_string());
                let from_pending_hit = from_pending.is_some();
                if let Some(mut entries) = from_pending.or_else(|| disk_entries.take()) {
                    entries.retain(|k, v| {
                        if let Some(db_name) = k.strip_prefix(LEGACY_IDB_PREFIX) {
                            migrated_idb.insert(db_name.to_string(), v.clone());
                            false
                        } else {
                            true
                        }
                    });
                    // `overwrite_existing = false` preserves any concurrent in-memory
                    // write that landed while we were reading disk.
                    let evicted_local = map.merge_loaded(origin.to_string(), entries, false);
                    for (k, _) in &evicted_local {
                        loaded.remove(k);
                    }
                    drop(loaded);
                    schedule |= handoff_evicted_locked(
                        &LOCAL_STORAGE_LOADED,
                        &STORAGE_DIRTY,
                        &PENDING_EVICTED_LOCAL,
                        evicted_local,
                        false,
                        from_pending_hit.then(|| (origin, path.clone())),
                    );
                }
            }
        }
        if need_disk_fallback {
            disk_entries = read_storage_entries(&path);
            disk_read_done = true;
            continue;
        }
        if !migrated_idb.is_empty() {
            let mut idb_map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let evicted_idb = idb_map.merge_loaded(origin.to_string(), migrated_idb, false);
            schedule |= handoff_evicted_locked(
                &IDB_STORAGE_LOADED,
                &IDB_DIRTY,
                &PENDING_EVICTED_IDB,
                evicted_idb,
                true,
                None,
            );
        }
        if schedule {
            schedule_storage_flush();
        }
        return;
    }
}

fn idb_load_locked(origin: &str) {
    storage_load_locked(origin);
    {
        let loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if loaded.contains(origin) {
            return;
        }
    }
    let Some(path) = idb_storage_file(origin) else {
        let mut loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        loaded.insert(origin.to_string());
        return;
    };
    let has_pending = PENDING_EVICTED_IDB
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(&path);
    let mut disk_entries = if has_pending {
        None
    } else {
        read_storage_entries(&path)
    };
    let mut disk_read_done = !has_pending;
    loop {
        let mut need_disk_fallback = false;
        let mut schedule = false;
        {
            let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let mut loaded = IDB_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if loaded.contains(origin) {
                return;
            }
            let from_pending = PENDING_EVICTED_IDB
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&path)
                .map(|(_, entries)| (*entries).clone());
            if from_pending.is_none() && !disk_read_done {
                need_disk_fallback = true;
            } else {
                if loaded.len() >= MAX_STORAGE_LOADED {
                    loaded.retain(|k| map.contains_key(k));
                }
                loaded.insert(origin.to_string());
                let from_pending_hit = from_pending.is_some();
                if let Some(entries) = from_pending.or_else(|| disk_entries.take()) {
                    let evicted = map.merge_loaded(origin.to_string(), entries, false);
                    for (k, _) in &evicted {
                        loaded.remove(k);
                    }
                    drop(loaded);
                    schedule |= handoff_evicted_locked(
                        &IDB_STORAGE_LOADED,
                        &IDB_DIRTY,
                        &PENDING_EVICTED_IDB,
                        evicted,
                        false,
                        from_pending_hit.then(|| (origin, path.clone())),
                    );
                }
            }
        }
        if need_disk_fallback {
            disk_entries = read_storage_entries(&path);
            disk_read_done = true;
            continue;
        }
        if schedule {
            schedule_storage_flush();
        }
        return;
    }
}

pub(super) struct StorageEntriesObj(HashMap<String, String>);

impl ToV8Object for StorageEntriesObj {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        Ok(v8_str_map_obj(scope, &self.0).into())
    }
}

pub(super) enum StorageWrite {
    Set { key: String, value: String },
    Remove { key: String },
    Clear,
    Replace(HashMap<String, String>),
    Invalid,
}

fn decode_storage_write_obj(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
) -> StorageWrite {
    let op_k =
        v8::String::new_from_utf8(scope, b"__diting_op", v8::NewStringType::Internalized).unwrap();
    if let Some(op_v) = obj.get(scope, op_k.into()).filter(|v| v.is_string()) {
        let op = op_v.to_rust_string_lossy(scope);
        match op.as_str() {
            "set" => {
                let kk = v8::String::new_from_utf8(scope, b"key", v8::NewStringType::Internalized)
                    .unwrap();
                let vk =
                    v8::String::new_from_utf8(scope, b"value", v8::NewStringType::Internalized)
                        .unwrap();
                let Some(kv) = obj.get(scope, kk.into()).filter(|v| v.is_string()) else {
                    return StorageWrite::Invalid;
                };
                let Some(vv) = obj.get(scope, vk.into()).filter(|v| v.is_string()) else {
                    return StorageWrite::Invalid;
                };
                let key = kv.to_rust_string_lossy(scope);
                let value = vv.to_rust_string_lossy(scope);
                if key.len().saturating_add(value.len()) > MAX_STORAGE_WRITE_JSON_BYTES {
                    return StorageWrite::Invalid;
                }
                return StorageWrite::Set { key, value };
            }
            "remove" => {
                let kk = v8::String::new_from_utf8(scope, b"key", v8::NewStringType::Internalized)
                    .unwrap();
                let Some(kv) = obj.get(scope, kk.into()).filter(|v| v.is_string()) else {
                    return StorageWrite::Invalid;
                };
                let key = kv.to_rust_string_lossy(scope);
                if key.len() > MAX_STORAGE_WRITE_JSON_BYTES {
                    return StorageWrite::Invalid;
                }
                return StorageWrite::Remove { key };
            }
            "clear" => return StorageWrite::Clear,
            _ => return StorageWrite::Invalid,
        }
    }
    let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return StorageWrite::Invalid;
    };
    let len = keys.length();
    let mut map = HashMap::with_capacity(len as usize);
    let mut total = 0usize;
    for i in 0..len {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(v) = obj.get(scope, k) else {
            return StorageWrite::Invalid;
        };
        if !v.is_string() {
            return StorageWrite::Invalid;
        }
        let ks = k.to_rust_string_lossy(scope);
        let vs = v.to_rust_string_lossy(scope);
        total = total.saturating_add(ks.len()).saturating_add(vs.len());
        if total > MAX_ORIGIN_STORAGE_BYTES {
            return StorageWrite::Invalid;
        }
        map.insert(ks, vs);
    }
    StorageWrite::Replace(map)
}

impl FromV8Arg for StorageWrite {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        if let Ok(obj) = v8::Local::<v8::Object>::try_from(val) {
            return decode_storage_write_obj(scope, obj);
        }
        if let Ok(s) = v8::Local::<v8::String>::try_from(val) {
            if s.utf8_length(scope) > MAX_STORAGE_WRITE_JSON_BYTES {
                return StorageWrite::Invalid;
            }
            v8::tc_scope!(let tc, scope);
            if let Some(parsed) = v8::json::parse(tc, s)
                && let Ok(obj) = v8::Local::<v8::Object>::try_from(parsed)
            {
                return decode_storage_write_obj(tc, obj);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        StorageWrite::Invalid
    }
}

#[diting_op]
pub(super) fn op_storage_epoch(state: &OpState, #[string] origin: &str) -> f64 {
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return 0.0;
    }
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => origin.to_string(),
    };
    let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    map.epoch_for(&key) as f64
}

#[diting_op]
#[object]
pub(super) fn op_storage_read(state: &OpState, #[string] origin: &str) -> StorageEntriesObj {
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return StorageEntriesObj(HashMap::new());
    }
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            storage_load_locked(origin);
            origin.to_string()
        }
    };
    let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get_touch(&key).cloned().unwrap_or_default();
    StorageEntriesObj(entries)
}

fn bucket_bytes(entries: &HashMap<String, String>) -> usize {
    entries.iter().fold(0usize, |acc, (k, v)| {
        acc.saturating_add(k.len()).saturating_add(v.len())
    })
}

fn apply_storage_write(entries: &mut HashMap<String, String>, write: &StorageWrite) -> bool {
    match write {
        StorageWrite::Set { key, value } => {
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
            entries.insert(key.clone(), value.clone());
            true
        }
        StorageWrite::Remove { key } => {
            entries.remove(key);
            true
        }
        StorageWrite::Clear => {
            entries.clear();
            true
        }
        StorageWrite::Replace(snapshot) => {
            if bucket_bytes(snapshot) > MAX_ORIGIN_STORAGE_BYTES {
                return false;
            }
            *entries = snapshot.clone();
            true
        }
        StorageWrite::Invalid => false,
    }
}

const MAX_STORAGE_WRITE_JSON_BYTES: usize = MAX_ORIGIN_STORAGE_BYTES * 2;

#[diting_op]
pub(super) fn op_storage_write(
    state: &OpState,
    #[string] origin: &str,
    #[from_v8] write: StorageWrite,
) -> f64 {
    if matches!(write, StorageWrite::Invalid) {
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
    let (next_epoch, schedule) = {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let (ok, evicted) = map.apply_write(&key, &write);
        if !ok {
            return 0.0;
        }
        let ep = map.epoch_for(&key);
        let sched = handoff_evicted_locked(
            &LOCAL_STORAGE_LOADED,
            &STORAGE_DIRTY,
            &PENDING_EVICTED_LOCAL,
            evicted,
            true,
            storage_path.map(|p| (key.as_str(), p)),
        );
        (ep, sched)
    };
    if schedule {
        schedule_storage_flush();
    }
    next_epoch as f64
}

#[diting_op]
#[object]
pub(super) fn op_idb_read(state: &OpState, #[string] origin: &str) -> StorageEntriesObj {
    let (doc_url, partition) = {
        let shared = state.borrow::<SharedState>();
        let gs = shared.borrow();
        (gs.document.url(), gs.storage_partition.clone())
    };
    if !storage_key_allowed_for_doc(&doc_url, origin) {
        return StorageEntriesObj(HashMap::new());
    }
    let key = match partition {
        Some(part) => format!("{part}::{origin}"),
        None => {
            idb_load_locked(origin);
            origin.to_string()
        }
    };
    let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get_touch(&key).cloned().unwrap_or_default();
    StorageEntriesObj(entries)
}

#[diting_op]
pub(super) fn op_idb_write(
    state: &OpState,
    #[string] origin: &str,
    #[from_v8] write: StorageWrite,
) {
    if matches!(write, StorageWrite::Invalid) {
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
    let schedule = {
        let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let (ok, evicted) = map.apply_write(&key, &write);
        if !ok {
            return;
        }
        handoff_evicted_locked(
            &IDB_STORAGE_LOADED,
            &IDB_DIRTY,
            &PENDING_EVICTED_IDB,
            evicted,
            true,
            storage_path.map(|p| (key.as_str(), p)),
        )
    };
    if schedule {
        schedule_storage_flush();
    }
}

/// Origins whose in-memory map is ahead of disk → the file to write.
/// The path is captured at mutation time (the storage dir is env-derived).
static STORAGE_DIRTY: std::sync::LazyLock<std::sync::Mutex<HashMap<String, std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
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

#[path = "storage_persist.rs"]
mod persist;

pub(crate) use persist::flush_and_evict_idle_storage;
pub use persist::flush_local_storage_now;
use persist::schedule_storage_flush;
#[cfg(test)]
use persist::{flush_local_storage_now_checked, mark_idb_dirty, mark_storage_dirty};

/// Drop every in-memory localStorage entry whose key begins with `prefix`
/// (called when a CDP BrowserContext is disposed or a CDP socket closes).
pub fn clear_storage_partition(prefix: &str) {
    {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain_keys(|k| !k.starts_with(prefix));
        map.bump_prefix_epochs(prefix);
    }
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
    LOCAL_STORAGE_LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    STORAGE_DIRTY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
    PENDING_EVICTED_LOCAL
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
    PENDING_EVICTED_IDB
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

#[cfg(test)]
mod tests {
    use super::{StorageWrite, apply_storage_write};
    use std::collections::HashMap;
    use std::sync::PoisonError;

    #[test]
    fn storage_delta_set_preserves_keys_written_by_other_realms() {
        let mut entries = HashMap::from([("other".to_string(), "kept".to_string())]);
        assert!(apply_storage_write(
            &mut entries,
            &StorageWrite::Set {
                key: "token".to_string(),
                value: "abc".to_string(),
            }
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
            &StorageWrite::Remove {
                key: "token".to_string(),
            }
        ));
        assert_eq!(
            entries,
            HashMap::from([("other".to_string(), "kept".to_string())])
        );
        assert!(apply_storage_write(&mut entries, &StorageWrite::Clear));
        assert!(entries.is_empty());
    }

    #[test]
    fn storage_legacy_snapshot_still_replaces_and_malformed_delta_is_ignored() {
        let mut entries = HashMap::from([("old".to_string(), "gone".to_string())]);
        assert!(apply_storage_write(
            &mut entries,
            &StorageWrite::Replace(HashMap::from([("fresh".to_string(), "value".to_string())]))
        ));
        assert_eq!(
            entries,
            HashMap::from([("fresh".to_string(), "value".to_string())])
        );
        assert!(!apply_storage_write(&mut entries, &StorageWrite::Invalid));
        assert_eq!(
            entries,
            HashMap::from([("fresh".to_string(), "value".to_string())])
        );
    }

    #[test]
    fn round49_storage_key_blocks_cross_site_spoofing_and_enforces_quota() {
        use super::{MAX_ORIGIN_STORAGE_BYTES, storage_key_allowed_for_doc};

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
            &StorageWrite::Set {
                key: "k".to_string(),
                value: huge,
            }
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

    fn set_w(k: &str, v: impl Into<String>) -> StorageWrite {
        StorageWrite::Set {
            key: k.to_string(),
            value: v.into(),
        }
    }

    #[test]
    fn origin_storage_cache_caps_origins_with_lru_and_protects_active_origin() {
        use super::{MAX_ORIGIN_STORAGE_BYTES, MAX_STORAGE_ORIGINS, OriginStorageCache};

        let mut cache = OriginStorageCache::with_limits(4, 1024 * 1024);
        for i in 0..4 {
            let origin = format!("https://o{i}.example");
            let (ok, evicted) = cache.apply_write(&origin, &set_w("k", format!("v{i}")));
            assert!(ok);
            assert!(evicted.is_empty());
        }
        // Touch o0 so it stays hotter than o1.
        assert_eq!(
            cache.get_touch("https://o0.example").unwrap().get("k"),
            Some(&"v0".to_string())
        );
        // Writing a 5th origin must evict o1 (LRU), preserving o0 (recently read) and o4 (active write).
        let (ok, evicted) = cache.apply_write("https://o4.example", &set_w("k", "v4"));
        assert!(ok);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, "https://o1.example");
        assert!(cache.contains_key("https://o0.example"));
        assert!(!cache.contains_key("https://o1.example"));
        assert!(cache.contains_key("https://o4.example"));
        assert_eq!(cache.buckets.len(), 4);

        // Failed oversized write must not insert or evict existing origins.
        let huge = "x".repeat(MAX_ORIGIN_STORAGE_BYTES + 1);
        let (ok, evicted) = cache.apply_write("https://o5.example", &set_w("k", huge));
        assert!(!ok);
        assert!(evicted.is_empty());
        assert_eq!(cache.buckets.len(), 4);

        // Default cache caps total distinct origins at MAX_STORAGE_ORIGINS (64).
        let mut default_cache = OriginStorageCache::new();
        for i in 0..(MAX_STORAGE_ORIGINS + 16) {
            let origin = format!("https://site-{i}.example");
            let (ok, _) = default_cache.apply_write(&origin, &set_w("k", "v"));
            assert!(ok);
            assert!(default_cache.buckets.len() <= MAX_STORAGE_ORIGINS);
            assert!(default_cache.contains_key(&origin));
        }
        assert_eq!(default_cache.buckets.len(), MAX_STORAGE_ORIGINS);

        // Total-byte cap evicts LRU origins while never evicting the active write origin.
        let mut byte_cache = OriginStorageCache::with_limits(64, 100);
        let (ok, _) = byte_cache.apply_write("https://a.example", &set_w("k", "a".repeat(60)));
        assert!(ok);
        let (ok, evicted) =
            byte_cache.apply_write("https://b.example", &set_w("k", "b".repeat(60)));
        assert!(ok);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, "https://a.example");
        assert!(byte_cache.contains_key("https://b.example"));
        assert!(byte_cache.total_bytes <= 100);
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn store_image_bytes_enforces_total_byte_and_entry_caps() {
        use super::{JsState, store_image_bytes_with_limits};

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
        assert!(
            !gs_small
                .image_bytes
                .borrow()
                .contains_key("https://cdn.example/s0.png")
        );
        assert!(
            gs_small
                .image_bytes
                .borrow()
                .contains_key("https://cdn.example/s4.png")
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn trim_image_bytes_on_iframe_unload_preserves_main_imgs_and_bounds_budget() {
        use super::{JsState, store_image_bytes_with_limits, trim_image_bytes_on_iframe_unload};

        let mut gs = JsState::new();
        gs.dom = Some(diting_dom::parse_html(
            r#"<html><body><img src="/hero.png"></body></html>"#,
        ));
        store_image_bytes_with_limits(
            &mut gs,
            "https://example.test/hero.png".to_string(),
            vec![7u8; 1024],
            64,
            16 * 1024 * 1024,
        );
        for i in 0..24 {
            store_image_bytes_with_limits(
                &mut gs,
                format!("https://example.test/suite/pic{i}.png"),
                vec![i as u8; 300 * 1024],
                64,
                16 * 1024 * 1024,
            );
        }
        trim_image_bytes_on_iframe_unload(&gs);
        let map = gs.image_bytes.borrow();
        let total: usize = map.values().map(|v| v.len()).sum();
        assert!(map.contains_key("https://example.test/hero.png"));
        assert!(map.len() <= 16 && total <= 4 * 1024 * 1024);
    }

    #[test]
    fn flush_and_evict_idle_storage_persists_disk_backed_and_preserves_ephemeral_and_partitions() {
        use super::{
            IDB_STORAGE, IDB_STORAGE_LOADED, LOCAL_STORAGE, LOCAL_STORAGE_LOADED,
            clear_storage_partition, flush_and_evict_idle_storage, idb_load_locked,
            idb_storage_file, mark_idb_dirty, mark_storage_dirty, storage_file,
            storage_load_locked,
        };

        struct EnvGuard {
            prev_dir: Option<std::ffi::OsString>,
            prev_eph: Option<std::ffi::OsString>,
            temp_dir: std::path::PathBuf,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.prev_dir {
                    Some(v) => unsafe { std::env::set_var("DITING_STORAGE_DIR", v) },
                    None => unsafe { std::env::remove_var("DITING_STORAGE_DIR") },
                }
                match &self.prev_eph {
                    Some(v) => unsafe { std::env::set_var("DITING_EPHEMERAL", v) },
                    None => unsafe { std::env::remove_var("DITING_EPHEMERAL") },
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
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_EPHEMERAL") };
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_STORAGE_DIR", &temp_dir) };

        let origin = "https://idle-evict-disk.example";
        let part_key = "cdp:ctx:test::https://idle-evict-disk.example";
        let ls_path = storage_file(origin).expect("disk-backed localStorage path");
        let idb_path = idb_storage_file(origin).expect("disk-backed idb path");

        {
            let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(origin, &set_w("tok", "persisted"));
            let _ = map.apply_write(part_key, &set_w("incog", "kept"));
        }
        LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin.to_string());
        mark_storage_dirty(origin, ls_path.clone());

        {
            let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(origin, &set_w("db1", "v1"));
        }
        IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin.to_string());
        mark_idb_dirty(origin, idb_path.clone());

        // Disk-backed flush + evict writes dirty origins to disk, drops them from
        // RAM + *_LOADED, and preserves partitioned incognito entries.
        flush_and_evict_idle_storage();

        assert!(
            std::fs::read_to_string(&ls_path)
                .expect("flushed localStorage file")
                .contains("\"tok\":\"persisted\"")
        );
        assert!(
            std::fs::read_to_string(&idb_path)
                .expect("flushed idb file")
                .contains("\"db1\":\"v1\"")
        );
        {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(!map.contains_key(origin), "idle disk-backed origin evicted");
            assert!(
                map.contains_key(part_key),
                "partitioned entry must survive idle flush"
            );
        }
        assert!(
            !LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(origin)
        );
        assert!(
            !IDB_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(origin)
        );
        assert!(
            !IDB_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(origin)
        );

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
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_EPHEMERAL", "1") };
        let eph_origin = "https://idle-evict-ephemeral.example";
        let empty_eph_origin = "https://idle-evict-ephemeral-empty.example";
        {
            let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = map.apply_write(eph_origin, &set_w("mem", "stay"));
            let _ = map.apply_write(empty_eph_origin, &set_w("tmp", "gone"));
            let _ = map.apply_write(empty_eph_origin, &StorageWrite::Clear);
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

    #[test]
    fn per_origin_epoch_isolation_partition_lru_and_pending_evicted_ryow() {
        use super::{
            LOCAL_STORAGE, LOCAL_STORAGE_LOADED, MAX_STORAGE_ORIGINS, OriginStorageCache,
            PENDING_EVICTED_LOCAL,
        };

        // 1. Per-key epoch isolation: writing origin A never invalidates origin B's epoch.
        let mut cache = OriginStorageCache::with_limits(4, 1024 * 1024);
        let a = "https://shop-a.example";
        let b = "https://shop-b.example";
        let (ok, _) = cache.apply_write(a, &set_w("k", "1"));
        assert!(ok);
        let (ok, _) = cache.apply_write(b, &set_w("k", "1"));
        assert!(ok);
        let epoch_a0 = cache.epoch_for(a);
        let epoch_b0 = cache.epoch_for(b);
        let (ok, _) = cache.apply_write(a, &set_w("k", "2"));
        assert!(ok);
        assert!(
            cache.epoch_for(a) > epoch_a0,
            "origin A epoch must advance on write"
        );
        assert_eq!(
            cache.epoch_for(b),
            epoch_b0,
            "writing origin A must not invalidate sibling origin B's cache epoch"
        );

        // 2. Disk-backed LRU pressure MUST NEVER evict memory-only partitioned buckets
        // (account/webdriver/cdp partitions contain "::").
        let mut part_cache = OriginStorageCache::new();
        let acc_key = "account:default:shop1::https://seller.example";
        let wd_key = "wd:sess1::https://seller.example";
        let cdp_key = "cdp:ctx1::https://seller.example";
        for k in [acc_key, wd_key, cdp_key] {
            let (ok, evicted) = part_cache.apply_write(k, &set_w("token", "keep-me"));
            assert!(ok);
            assert!(evicted.is_empty());
        }
        for i in 0..(MAX_STORAGE_ORIGINS + 32) {
            let origin = format!("https://anon-site-{i}.example");
            let (ok, _) = part_cache.apply_write(&origin, &set_w("k", "v"));
            assert!(ok);
        }
        assert!(
            part_cache.disk_origins <= MAX_STORAGE_ORIGINS,
            "disk-backed origins must remain bounded at MAX_STORAGE_ORIGINS"
        );
        for k in [acc_key, wd_key, cdp_key] {
            assert_eq!(
                part_cache
                    .get(k)
                    .and_then(|m| m.get("token"))
                    .map(String::as_str),
                Some("keep-me"),
                "partitioned bucket {k} must never be evicted by disk-backed LRU churn"
            );
        }

        // 3. Evicted dirty bucket queued in PENDING_EVICTED_LOCAL is recovered
        // immediately on storage_load_locked (read-your-own-writes without blocking
        // V8 threads on disk flush).
        use super::{storage_file, storage_load_locked};
        let _ephemeral = diting_env::env_knobs::EPHEMERAL_ENV_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let temp_dir = std::env::temp_dir().join(format!(
            "diting-ryow-wave2-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let prev_dir = std::env::var_os("DITING_STORAGE_DIR");
        let prev_eph = std::env::var_os("DITING_EPHEMERAL");
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_EPHEMERAL") };
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_STORAGE_DIR", &temp_dir) };

        let origin = "https://pending-ryow-wave2.example";
        let ls_path = storage_file(origin).expect("disk-backed path");
        {
            LOCAL_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain_keys(|k| k != origin);
            LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(origin);
            let mut entries = HashMap::new();
            entries.insert("fresh".to_string(), "before-flush".to_string());
            PENDING_EVICTED_LOCAL
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(
                    ls_path.clone(),
                    (
                        super::next_pending_evicted_seq(),
                        std::sync::Arc::new(entries),
                    ),
                );
        }
        storage_load_locked(origin);
        assert_eq!(
            LOCAL_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(origin)
                .and_then(|m| m.get("fresh"))
                .map(String::as_str),
            Some("before-flush"),
            "storage_load_locked must serve evicted-but-unflushed entries from PENDING_EVICTED_LOCAL"
        );
        // Wave R (P1-11): reloading from PENDING_EVICTED_LOCAL must re-mark
        // STORAGE_DIRTY so idle flush/evict persists the write to disk!
        assert!(
            super::STORAGE_DIRTY
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(origin),
            "reloading from PENDING_EVICTED_LOCAL must re-insert origin into STORAGE_DIRTY"
        );
        super::flush_and_evict_idle_storage();
        let persisted = crate::storage_disk::read_storage_entries(&ls_path)
            .expect("flushed file must exist on disk");
        assert_eq!(
            persisted.get("fresh").map(String::as_str),
            Some("before-flush"),
            "re-dirtied entry must reach disk on flush"
        );
        LOCAL_STORAGE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain_keys(|k| k != origin);
        LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(origin);
        PENDING_EVICTED_LOCAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&ls_path);
        match prev_dir {
            Some(v) => unsafe { std::env::set_var("DITING_STORAGE_DIR", v) },
            None => unsafe { std::env::remove_var("DITING_STORAGE_DIR") },
        }
        match prev_eph {
            Some(v) => unsafe { std::env::set_var("DITING_EPHEMERAL", v) },
            None => unsafe { std::env::remove_var("DITING_EPHEMERAL") },
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    struct StorageTestEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_dir: Option<std::ffi::OsString>,
        prev_eph: Option<std::ffi::OsString>,
        temp_dir: std::path::PathBuf,
    }

    impl StorageTestEnv {
        fn new(tag: &str) -> Self {
            let lock = diting_env::env_knobs::EPHEMERAL_ENV_LOCK
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let temp_dir = std::env::temp_dir().join(format!(
                "diting-p1-11-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&temp_dir);
            std::fs::create_dir_all(&temp_dir).unwrap();
            let prev_dir = std::env::var_os("DITING_STORAGE_DIR");
            let prev_eph = std::env::var_os("DITING_EPHEMERAL");
            // SAFETY: serialized under `EPHEMERAL_ENV_LOCK`.
            unsafe { std::env::remove_var("DITING_EPHEMERAL") };
            // SAFETY: serialized under `EPHEMERAL_ENV_LOCK`.
            unsafe { std::env::set_var("DITING_STORAGE_DIR", &temp_dir) };
            super::reset_local_storage_for_tests();
            Self {
                _lock: lock,
                prev_dir,
                prev_eph,
                temp_dir,
            }
        }
    }

    impl Drop for StorageTestEnv {
        fn drop(&mut self) {
            super::reset_local_storage_for_tests();
            match &self.prev_dir {
                Some(v) => unsafe { std::env::set_var("DITING_STORAGE_DIR", v) },
                None => unsafe { std::env::remove_var("DITING_STORAGE_DIR") },
            }
            match &self.prev_eph {
                Some(v) => unsafe { std::env::set_var("DITING_EPHEMERAL", v) },
                None => unsafe { std::env::remove_var("DITING_EPHEMERAL") },
            }
            let _ = std::fs::remove_dir_all(&self.temp_dir);
        }
    }

    #[test]
    fn p1_11_concurrent_dirty_eviction_and_flush_never_drops_local_or_idb_data() {
        use super::{
            IDB_DIRTY, IDB_STORAGE, IDB_STORAGE_LOADED, LOCAL_STORAGE, LOCAL_STORAGE_LOADED,
            MAX_STORAGE_ORIGINS, PENDING_EVICTED_IDB, PENDING_EVICTED_LOCAL, STORAGE_DIRTY,
            flush_local_storage_now, handoff_evicted_locked, idb_storage_file, storage_file,
        };
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let _env = StorageTestEnv::new("concurrent-evict");
        let total_origins = MAX_STORAGE_ORIGINS + 32;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flusher = Arc::clone(&stop);

        // Concurrent flusher thread hammering flush while writers trigger heavy LRU eviction.
        let flusher = std::thread::spawn(move || {
            while !stop_flusher.load(Ordering::Relaxed) {
                flush_local_storage_now();
                std::thread::yield_now();
            }
        });

        for i in 0..total_origins {
            let origin = format!("https://p1-11-evict-{i}.example");
            let ls_path = storage_file(&origin).expect("ls path");
            let idb_path = idb_storage_file(&origin).expect("idb path");
            {
                let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
                let (ok, evicted) = map.apply_write(&origin, &set_w("v", format!("ls-{i}")));
                assert!(ok);
                let _ = handoff_evicted_locked(
                    &LOCAL_STORAGE_LOADED,
                    &STORAGE_DIRTY,
                    &PENDING_EVICTED_LOCAL,
                    evicted,
                    true,
                    Some((origin.as_str(), ls_path)),
                );
            }
            {
                let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
                let (ok, evicted) = map.apply_write(&origin, &set_w("db", format!("idb-{i}")));
                assert!(ok);
                let _ = handoff_evicted_locked(
                    &IDB_STORAGE_LOADED,
                    &IDB_DIRTY,
                    &PENDING_EVICTED_IDB,
                    evicted,
                    true,
                    Some((origin.as_str(), idb_path)),
                );
            }
            if i % 4 == 0 {
                std::thread::yield_now();
            }
        }

        stop.store(true, Ordering::Relaxed);
        flusher.join().unwrap();
        flush_local_storage_now();

        for i in 0..total_origins {
            let origin = format!("https://p1-11-evict-{i}.example");
            let ls_path = storage_file(&origin).expect("ls path");
            let idb_path = idb_storage_file(&origin).expect("idb path");
            let ls_disk =
                crate::storage_disk::read_storage_entries(&ls_path).unwrap_or_else(|| {
                    panic!("lost localStorage origin {origin} during concurrent eviction+flush")
                });
            assert_eq!(
                ls_disk.get("v").map(String::as_str),
                Some(format!("ls-{i}").as_str())
            );
            let idb_disk =
                crate::storage_disk::read_storage_entries(&idb_path).unwrap_or_else(|| {
                    panic!("lost IndexedDB origin {origin} during concurrent eviction+flush")
                });
            assert_eq!(
                idb_disk.get("db").map(String::as_str),
                Some(format!("idb-{i}").as_str())
            );
        }
    }

    #[test]
    fn p1_11_load_falls_back_to_disk_when_pending_evicted_flushes_mid_load() {
        use super::{
            IDB_STORAGE, IDB_STORAGE_LOADED, LOCAL_STORAGE, LOCAL_STORAGE_LOADED,
            PENDING_EVICTED_IDB, PENDING_EVICTED_LOCAL, idb_load_locked, idb_storage_file,
            next_pending_evicted_seq, storage_file, storage_load_locked,
        };
        use std::sync::Arc;

        let _env = StorageTestEnv::new("pending-toctou");
        let origin = "https://p1-11-toctou.example";
        let ls_path = storage_file(origin).expect("ls path");
        let idb_path = idb_storage_file(origin).expect("idb path");

        // Write authoritative data to disk first (as if flush just wrote it).
        assert!(crate::storage_disk::write_storage_entries(
            &ls_path,
            &HashMap::from([("secret".to_string(), "disk-ls".to_string())])
        ));
        assert!(crate::storage_disk::write_storage_entries(
            &idb_path,
            &HashMap::from([("store".to_string(), "disk-idb".to_string())])
        ));

        // 1. localStorage TOCTOU: seed PENDING_EVICTED_LOCAL and hold LOCAL_STORAGE
        // so the loader observes `has_pending == true`, then clear pending before
        // releasing LOCAL_STORAGE. Loader must fall back to disk instead of marking
        // `origin` loaded with an empty bucket!
        PENDING_EVICTED_LOCAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                ls_path.clone(),
                (
                    next_pending_evicted_seq(),
                    Arc::new(HashMap::from([(
                        "secret".to_string(),
                        "pending".to_string(),
                    )])),
                ),
            );
        {
            let _hold_map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let loader = std::thread::spawn(move || storage_load_locked(origin));
            // Wait until the loader has peeked `PENDING_EVICTED_LOCAL` and is waiting
            // on `LOCAL_STORAGE` (brief yield/sleep is deterministic because `hold_map`
            // blocks the loader right after its peek).
            std::thread::sleep(std::time::Duration::from_millis(25));
            PENDING_EVICTED_LOCAL
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&ls_path);
            drop(_hold_map);
            loader.join().unwrap();
        }
        assert!(
            LOCAL_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(origin)
        );
        assert_eq!(
            LOCAL_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(origin)
                .and_then(|m| m.get("secret"))
                .map(String::as_str),
            Some("disk-ls"),
            "storage_load_locked must fall back to disk when pending entry vanishes mid-load"
        );

        // 2. IndexedDB TOCTOU: same race on IDB_STORAGE + PENDING_EVICTED_IDB.
        PENDING_EVICTED_IDB
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                idb_path.clone(),
                (
                    next_pending_evicted_seq(),
                    Arc::new(HashMap::from([(
                        "store".to_string(),
                        "pending".to_string(),
                    )])),
                ),
            );
        {
            let _hold_map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            let loader = std::thread::spawn(move || idb_load_locked(origin));
            std::thread::sleep(std::time::Duration::from_millis(25));
            PENDING_EVICTED_IDB
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&idb_path);
            drop(_hold_map);
            loader.join().unwrap();
        }
        assert!(
            IDB_STORAGE_LOADED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(origin)
        );
        assert_eq!(
            IDB_STORAGE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(origin)
                .and_then(|m| m.get("store"))
                .map(String::as_str),
            Some("disk-idb"),
            "idb_load_locked must fall back to disk when pending entry vanishes mid-load"
        );
    }

    #[test]
    fn p1_11_evicted_flush_failure_reports_retry_and_recovers_once_writable() {
        use super::{
            PENDING_EVICTED_IDB, PENDING_EVICTED_LOCAL, flush_local_storage_now_checked,
            next_pending_evicted_seq,
        };
        use std::sync::Arc;

        let env = StorageTestEnv::new("evicted-retry");
        // Block parent directories with regular files so atomic writes fail deterministically.
        let blocker_ls = env.temp_dir.join("blocked-ls");
        let blocker_idb = env.temp_dir.join("blocked-idb");
        std::fs::write(&blocker_ls, b"not-a-dir").unwrap();
        std::fs::write(&blocker_idb, b"not-a-dir").unwrap();
        let ls_path = blocker_ls.join("origin.json");
        let idb_path = blocker_idb.join("origin.json");

        PENDING_EVICTED_LOCAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                ls_path.clone(),
                (
                    next_pending_evicted_seq(),
                    Arc::new(HashMap::from([("k".to_string(), "evicted-ls".to_string())])),
                ),
            );
        assert!(
            flush_local_storage_now_checked(),
            "failed evicted localStorage flush must return true so retry is scheduled"
        );
        assert!(
            PENDING_EVICTED_LOCAL
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&ls_path),
            "failed evicted localStorage entry must remain queued for retry"
        );

        // Unblock localStorage path and verify retry succeeds and clears pending queue.
        std::fs::remove_file(&blocker_ls).unwrap();
        assert!(
            !flush_local_storage_now_checked(),
            "retry flush should succeed once directory is writable"
        );
        assert!(
            !PENDING_EVICTED_LOCAL
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&ls_path)
        );
        assert_eq!(
            crate::storage_disk::read_storage_entries(&ls_path)
                .and_then(|m| m.get("k").cloned())
                .as_deref(),
            Some("evicted-ls")
        );

        // Same check for evicted IndexedDB bucket failure -> retry flag -> recovery.
        PENDING_EVICTED_IDB
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                idb_path.clone(),
                (
                    next_pending_evicted_seq(),
                    Arc::new(HashMap::from([(
                        "d".to_string(),
                        "evicted-idb".to_string(),
                    )])),
                ),
            );
        assert!(
            flush_local_storage_now_checked(),
            "failed evicted IndexedDB flush must return true so retry is scheduled"
        );
        assert!(
            PENDING_EVICTED_IDB
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&idb_path)
        );
        std::fs::remove_file(&blocker_idb).unwrap();
        assert!(!flush_local_storage_now_checked());
        assert!(
            !PENDING_EVICTED_IDB
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&idb_path)
        );
        assert_eq!(
            crate::storage_disk::read_storage_entries(&idb_path)
                .and_then(|m| m.get("d").cloned())
                .as_deref(),
            Some("evicted-idb")
        );
    }
}
