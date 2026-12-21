//! Disk persistence, debounced background flusher, retry-on-failure dirty
//! retention, and idle RAM eviction for `localStorage` and `IndexedDB`.

use std::collections::HashSet;
use std::sync::PoisonError;

use super::{
    maybe_prune_storage_dirs, write_storage_entries, IDB_DIRTY, IDB_STORAGE, IDB_STORAGE_LOADED,
    LOCAL_STORAGE, LOCAL_STORAGE_LOADED, PENDING_EVICTED_IDB, PENDING_EVICTED_LOCAL, STORAGE_DIRTY,
    STORAGE_FLUSH_DEBOUNCE, STORAGE_FLUSH_IO,
};

const STORAGE_FLUSH_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(5);
const MAX_RETRY_PENDING_EVICTED: usize = 64;

pub(super) fn ensure_storage_flusher() {
    static FLUSHER: std::sync::Once = std::sync::Once::new();
    FLUSHER.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("localstorage-flush".to_string())
            .spawn(|| {
                let mut backoff = STORAGE_FLUSH_DEBOUNCE;
                loop {
                    let (lock, cvar) = &*STORAGE_DIRTY;
                    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    let guard = cvar
                        .wait_while(guard, |dirty| {
                            dirty.is_empty()
                                && IDB_DIRTY
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_empty()
                                && PENDING_EVICTED_LOCAL
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_empty()
                                && PENDING_EVICTED_IDB
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .is_empty()
                        })
                        .unwrap_or_else(PoisonError::into_inner);
                    drop(guard);
                    std::thread::sleep(backoff);
                    let had_failures = flush_local_storage_now_checked();
                    backoff = if had_failures {
                        (backoff * 2).min(STORAGE_FLUSH_RETRY_MAX)
                    } else {
                        STORAGE_FLUSH_DEBOUNCE
                    };
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("localStorage persist: flusher thread spawn failed: {}", e);
        }
    });
}

pub(super) fn mark_storage_dirty(origin: &str, path: std::path::PathBuf) {
    ensure_storage_flusher();
    let (lock, cvar) = &*STORAGE_DIRTY;
    lock.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), path);
    cvar.notify_one();
}

pub(super) fn mark_idb_dirty(origin: &str, path: std::path::PathBuf) {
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
/// Failed writes automatically re-mark their origin dirty for retry instead of
/// silently dropping data.
pub fn flush_local_storage_now() {
    if flush_local_storage_now_checked() {
        tracing::warn!("storage persist: one or more origins failed synchronous flush and remain dirty for retry");
    }
}

fn flush_local_storage_now_checked() -> bool {
    let io_guard = STORAGE_FLUSH_IO
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (failed_local, failed_idb) = flush_local_storage_with_io_lock(&io_guard);
    !failed_local.is_empty() || !failed_idb.is_empty()
}

fn flush_local_storage_with_io_lock(
    _io: &std::sync::MutexGuard<'_, ()>,
) -> (HashSet<String>, HashSet<String>) {
    let pending_local = std::mem::take(
        &mut *PENDING_EVICTED_LOCAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let pending_idb = std::mem::take(
        &mut *PENDING_EVICTED_IDB
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let dirty = std::mem::take(
        &mut *STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let idb_dirty = std::mem::take(&mut *IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner));
    let dirty_local_paths: HashSet<&std::path::Path> =
        dirty.values().map(|p| p.as_path()).collect();
    let dirty_idb_paths: HashSet<&std::path::Path> =
        idb_dirty.values().map(|p| p.as_path()).collect();
    let mut any_wrote = false;
    let mut retry_evicted_local = Vec::new();
    let mut retry_evicted_idb = Vec::new();
    for (path, entries) in pending_local {
        if dirty_local_paths.contains(path.as_path()) {
            continue;
        }
        if write_storage_entries(&path, &entries) {
            any_wrote = true;
        } else if retry_evicted_local.len() < MAX_RETRY_PENDING_EVICTED {
            retry_evicted_local.push((path, entries));
        }
    }
    for (path, entries) in pending_idb {
        if dirty_idb_paths.contains(path.as_path()) {
            continue;
        }
        if write_storage_entries(&path, &entries) {
            any_wrote = true;
        } else if retry_evicted_idb.len() < MAX_RETRY_PENDING_EVICTED {
            retry_evicted_idb.push((path, entries));
        }
    }
    let mut failed_local = HashSet::new();
    let mut failed_idb = HashSet::new();
    let mut retry_local: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut retry_idb: Vec<(String, std::path::PathBuf)> = Vec::new();
    for (origin, path) in dirty {
        // Short lock: clone this origin only. A missing entry (the map
        // was reset) is skipped — writing "{}" would wipe the disk copy.
        let snapshot = {
            let map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&origin) {
                Some(entries) => entries.clone(),
                None => continue,
            }
        };
        if write_storage_entries(&path, &snapshot) {
            any_wrote = true;
        } else {
            failed_local.insert(origin.clone());
            retry_local.push((origin, path));
        }
    }
    for (origin, path) in idb_dirty {
        let snapshot = {
            let map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&origin) {
                Some(entries) => entries.clone(),
                None => continue,
            }
        };
        if write_storage_entries(&path, &snapshot) {
            any_wrote = true;
        } else {
            failed_idb.insert(origin.clone());
            retry_idb.push((origin, path));
        }
    }
    if !retry_evicted_local.is_empty() {
        let mut q = PENDING_EVICTED_LOCAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (path, entries) in retry_evicted_local {
            if q.len() >= MAX_RETRY_PENDING_EVICTED {
                break;
            }
            q.entry(path).or_insert(entries);
        }
    }
    if !retry_evicted_idb.is_empty() {
        let mut q = PENDING_EVICTED_IDB
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (path, entries) in retry_evicted_idb {
            if q.len() >= MAX_RETRY_PENDING_EVICTED {
                break;
            }
            q.entry(path).or_insert(entries);
        }
    }
    if !retry_local.is_empty() {
        tracing::warn!(
            "localStorage persist: {} origin(s) failed to flush; keeping dirty for retry",
            retry_local.len()
        );
        let mut d = STORAGE_DIRTY
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (origin, path) in retry_local {
            d.entry(origin).or_insert(path);
        }
    }
    if !retry_idb.is_empty() {
        tracing::warn!(
            "IndexedDB persist: {} origin(s) failed to flush; keeping dirty for retry",
            retry_idb.len()
        );
        let mut d = IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner);
        for (origin, path) in retry_idb {
            d.entry(origin).or_insert(path);
        }
    }
    if any_wrote && !diting_env::env_knobs::ephemeral() {
        let root = diting_env::env_knobs::storage_data_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        maybe_prune_storage_dirs(&root);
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
