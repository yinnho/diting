// web 存储与字节仓：localStorage 持久化 + cookie 双 op + blob 注册 + 图片字节 — split out of the god file (ratchet, #75).

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::sync::PoisonError;

use diting_ops::diting_op;
use diting_runtime::state::OpState;

#[cfg(feature = "screenshot")]
use super::JsState;
use super::SharedState;

/// Mirror a `URL.createObjectURL` registration into the Rust-side blob
/// table. The JS-side `__blobObjs` map is unreachable from the module
/// loader (which resolves outside the realm), so `import("blob:…")` and
/// `<script type=module src="blob:…">` resolve through this mirror.
#[diting_op]
pub(super) fn op_blob_register(
    state: &OpState,
    #[string] id: String,
    #[buffer] bytes: &[u8],
    #[string] mime: String,
) {
    const MAX_BLOBS: usize = 512;
    const MAX_BLOB_TOTAL_BYTES: usize = 64 * 1024 * 1024;
    if bytes.len() > MAX_BLOB_TOTAL_BYTES {
        return;
    }
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let mut store = gs.blob_store.borrow_mut();
    let mut total_bytes: usize = store.values().map(|(b, _)| b.len()).sum();
    while store.len() >= MAX_BLOBS || total_bytes.saturating_add(bytes.len()) > MAX_BLOB_TOTAL_BYTES
    {
        let Some(evict) = store.keys().next().cloned() else {
            break;
        };
        if let Some((old, _)) = store.remove(&evict) {
            total_bytes = total_bytes.saturating_sub(old.len());
        }
    }
    store.insert(id, (bytes.to_vec(), mime));
}

/// Drop a mirrored blob registration (`URL.revokeObjectURL`).
#[diting_op]
pub(super) fn op_blob_revoke(state: &OpState, #[string] id: String) {
    let shared = state.borrow::<SharedState>().clone();
    shared.borrow().blob_store.borrow_mut().remove(&id);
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

// localStorage persistence (obscura#629 class): the bootstrap store is a
// plain JS map, so logins/flags a page keeps in localStorage died with the
// process. The store now loads through op_storage_read on first access and
// flushes per-key mutations through op_storage_write; the authoritative copy
// lives in this process-global map, mirrored to one JSON file per origin
// under DITING_STORAGE_DIR (falling back to the cookie store dir). Mutation
// writes, not whole-object snapshots, keep same-origin realms from clobbering
// each other. sessionStorage deliberately stays memory-only — per-tab
// lifetime is the spec'd behavior. Both locks recover from poison (#336):
// they are process-wide, and the guarded sections are single insert/get calls.
pub(super) static LOCAL_STORAGE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, HashMap<String, String>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
pub(super) static LOCAL_STORAGE_LOADED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

pub(super) fn storage_file(origin: &str) -> Option<std::path::PathBuf> {
    if diting_env::env_knobs::ephemeral() {
        return None;
    }
    let dir = std::env::var("DITING_STORAGE_DIR")
        .ok()
        .or_else(|| std::env::var("DITING_COOKIE_STORE_DIR").ok())
        .or_else(|| diting_env::env_knobs::app_data_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| ".".to_string());
    let mut sanitized = String::with_capacity(origin.len());
    for c in origin.chars() {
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
        std::path::Path::new(&dir)
            .join("localStorage")
            .join(format!("{sanitized}-{:016x}.json", hash)),
    )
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
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(entries) = serde_json::from_str::<HashMap<String, String>>(&raw) else {
        return;
    };
    LOCAL_STORAGE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), entries);
}

#[diting_op]
#[string]
pub(super) fn op_storage_read(state: &OpState, #[string] origin: &str) -> String {
    let partition = state
        .borrow::<SharedState>()
        .borrow()
        .storage_partition
        .clone();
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
            *entries = snapshot;
            true
        }
        Err(_) => false,
    }
}

fn apply_storage_write_locked(
    map: &mut HashMap<String, HashMap<String, String>>,
    key: &str,
    write: &serde_json::Value,
) -> bool {
    let entries = map.entry(key.to_string()).or_default();
    apply_storage_write(entries, write)
}

#[diting_op]
pub(super) fn op_storage_write(state: &OpState, #[string] origin: &str, #[string] json: &str) {
    let Ok(write) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let partition = state
        .borrow::<SharedState>()
        .borrow()
        .storage_partition
        .clone();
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
    let Some(path) = storage_path else {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        apply_storage_write_locked(&mut map, &key, &write);
        return;
    };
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
    // Keep the map lock through the file swap. The lock is what orders both
    // the in-memory mutation and its serialized payload; dropping it before
    // the write lets an older payload rename after a newer one.
    let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
    if !apply_storage_write_locked(&mut map, &key, &write) {
        return;
    }
    let payload = map
        .get(&key)
        .map(|entries| serde_json::to_string(entries).unwrap_or_else(|_| "{}".to_string()))
        .unwrap_or_else(|| "{}".to_string());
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
        if let Err(e) = std::fs::rename(&tmp, &path) {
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
}
