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

/// Insert a fetched image body into [`JsState::image_bytes`] (FIFO eviction
/// at the entry cap) and drop `layout_cache`: placeholder boxes and real
/// intrinsic sizes can reflow differently, so memoized geometry from the
/// pre-fetch run must not survive the insert.
#[cfg(feature = "screenshot")]
pub fn store_image_bytes(gs: &mut JsState, url: String, bytes: Vec<u8>) {
    const IMAGE_TABLE_CAP: usize = 64;
    let mut map = gs.image_bytes.borrow_mut();
    if map.contains_key(&url) {
        return;
    }
    if map.len() >= IMAGE_TABLE_CAP {
        if let Some(oldest) = gs.image_order.borrow_mut().pop_front() {
            map.remove(&oldest);
        }
    }
    map.insert(url.clone(), std::sync::Arc::new(bytes));
    drop(map);
    gs.image_order.borrow_mut().push_back(url);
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
pub(super) static LOCAL_STORAGE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, HashMap<String, String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
static LOCAL_STORAGE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn bump_local_storage_epoch() -> u64 {
    LOCAL_STORAGE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}
pub(super) static LOCAL_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));
pub(super) static IDB_STORAGE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, HashMap<String, String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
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

pub(super) fn storage_load_locked(origin: &str) {
    let mut loaded = LOCAL_STORAGE_LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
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
    LOCAL_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), entries);
    if !migrated_idb.is_empty() {
        let mut idb_map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let bucket = idb_map.entry(origin.to_string()).or_default();
        for (db_name, meta) in migrated_idb {
            bucket.entry(db_name).or_insert(meta);
        }
    }
}

fn idb_load_locked(origin: &str) {
    storage_load_locked(origin);
    let mut loaded = IDB_STORAGE_LOADED
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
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
    let mut idb_map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let bucket = idb_map.entry(origin.to_string()).or_default();
    for (k, v) in entries {
        bucket.insert(k, v);
    }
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
    let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get(&key);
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

const MAX_STORAGE_BUCKETS: usize = 1024;
const MAX_STORAGE_WRITE_JSON_BYTES: usize = MAX_ORIGIN_STORAGE_BYTES * 2;

fn apply_storage_write_locked(
    map: &mut HashMap<String, HashMap<String, String>>,
    key: &str,
    write: &serde_json::Value,
) -> bool {
    if !map.contains_key(key) && map.len() >= MAX_STORAGE_BUCKETS {
        return false;
    }
    let entries = map.entry(key.to_string()).or_default();
    apply_storage_write(entries, write)
}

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
    let next_epoch = {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        if !apply_storage_write_locked(&mut map, &key, &write) {
            return 0.0;
        }
        bump_local_storage_epoch()
    };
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
    let map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let entries = map.get(&key);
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
    {
        let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        if !apply_storage_write_locked(&mut map, &key, &write) {
            return;
        }
    }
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
    let _io = STORAGE_FLUSH_IO
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dirty = std::mem::take(
        &mut *STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let idb_dirty = std::mem::take(&mut *IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner));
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
        write_storage_file(&path, &payload);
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
        write_storage_file(&path, &payload);
    }
}

fn write_storage_file(path: &std::path::Path, payload: &str) {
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
            return;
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
        }
    } else {
        tracing::warn!("localStorage persist: write to {} failed", tmp.display());
    }
}

/// Drop every in-memory localStorage entry whose key begins with `prefix`
/// (called when a CDP BrowserContext is disposed or a CDP socket closes).
pub fn clear_storage_partition(prefix: &str) {
    LOCAL_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|k, _| !k.starts_with(prefix));
    bump_local_storage_epoch();
    IDB_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|k, _| !k.starts_with(prefix));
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
}
