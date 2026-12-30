//! Disk persistence, debounced background flusher, retry-on-failure dirty
//! retention, and idle RAM eviction for `localStorage` and `IndexedDB`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError};

use super::{
    IDB_DIRTY, IDB_STORAGE, IDB_STORAGE_LOADED, LOCAL_STORAGE, LOCAL_STORAGE_LOADED,
    OriginStorageCache, PENDING_EVICTED_IDB, PENDING_EVICTED_LOCAL, PendingEvictedMap,
    STORAGE_DIRTY, STORAGE_FLUSH_DEBOUNCE, STORAGE_FLUSH_IO, maybe_prune_storage_dirs,
    next_pending_evicted_seq, write_storage_entries,
};

const STORAGE_FLUSH_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(5);
const MAX_RETRY_PENDING_EVICTED: usize = 64;

pub(super) fn schedule_storage_flush() {
    diting_env::atomic_fs::schedule_debounced_flush(
        "web-storage",
        STORAGE_FLUSH_DEBOUNCE,
        STORAGE_FLUSH_RETRY_MAX,
        flush_local_storage_now_checked,
    );
}

#[cfg(test)]
pub(super) fn mark_storage_dirty(origin: &str, path: std::path::PathBuf) {
    STORAGE_DIRTY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), path);
    schedule_storage_flush();
}

#[cfg(test)]
pub(super) fn mark_idb_dirty(origin: &str, path: std::path::PathBuf) {
    IDB_DIRTY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(origin.to_string(), path);
    schedule_storage_flush();
}

/// Synchronously write every dirty localStorage and IndexedDB origin to disk.
/// The shared `diting-disk-flush` background thread calls this after its
/// debounce; shutdown paths (and tests that read the file right after a
/// setItem) call it directly. Failed writes automatically re-mark their origin
/// dirty for retry instead of silently dropping data.
pub fn flush_local_storage_now() {
    if flush_local_storage_now_checked() {
        tracing::warn!(
            "storage persist: one or more origins failed synchronous flush and remain dirty for retry"
        );
        schedule_storage_flush();
    }
}

pub(super) fn flush_local_storage_now_checked() -> bool {
    let io_guard = STORAGE_FLUSH_IO
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let res = flush_local_storage_with_io_lock(&io_guard);
    res.has_failures()
}

struct TableFlushOutcome {
    any_wrote: bool,
    failed_origins: HashSet<String>,
    failed_evicted: bool,
}

struct FlushOutcome {
    failed_local: HashSet<String>,
    failed_idb: HashSet<String>,
    failed_evicted_local: bool,
    failed_evicted_idb: bool,
}

impl FlushOutcome {
    fn has_failures(&self) -> bool {
        !self.failed_local.is_empty()
            || !self.failed_idb.is_empty()
            || self.failed_evicted_local
            || self.failed_evicted_idb
    }
}

fn flush_table_with_io_lock(
    label: &str,
    storage_lock: &std::sync::Mutex<OriginStorageCache>,
    dirty_lock: &std::sync::Mutex<HashMap<String, std::path::PathBuf>>,
    pending_lock: &std::sync::Mutex<PendingEvictedMap>,
) -> TableFlushOutcome {
    // Phase 1: atomic in-memory snapshot under strict lock order
    // `STORAGE_FLUSH_IO -> *_STORAGE -> *_DIRTY -> PENDING_EVICTED_*`.
    // Zero disk I/O runs while holding map locks.
    let (pending_writes, dirty_writes) = {
        let map = storage_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut dirty_map = dirty_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pending_map = pending_lock.lock().unwrap_or_else(PoisonError::into_inner);

        let dirty_raw = std::mem::take(&mut *dirty_map);
        let mut dirty_paths: HashSet<std::path::PathBuf> = HashSet::with_capacity(dirty_raw.len());
        let mut dirty_writes = Vec::with_capacity(dirty_raw.len());
        for (origin, path) in dirty_raw {
            let Some(entries) = map.get(&origin) else {
                continue;
            };
            let snap = Arc::new(entries.clone());
            let seq = next_pending_evicted_seq();
            // Keep the in-flight snapshot visible in `PENDING_EVICTED_*` while
            // disk I/O runs so a clean LRU eviction during I/O cannot expose
            // stale on-disk data to a concurrent loader.
            pending_map.insert(path.clone(), (seq, Arc::clone(&snap)));
            dirty_paths.insert(path.clone());
            dirty_writes.push((origin, path, seq, snap));
        }
        let mut pending_writes = Vec::new();
        for (path, (seq, entries)) in pending_map.iter() {
            if !dirty_paths.contains(path) {
                pending_writes.push((path.clone(), *seq, Arc::clone(entries)));
            }
        }
        (pending_writes, dirty_writes)
    };

    // Phase 2: perform disk I/O outside map locks (serialized by `STORAGE_FLUSH_IO`).
    let mut any_wrote = false;
    let mut succeeded_pending: Vec<(std::path::PathBuf, u64)> = Vec::new();
    let mut failed_pending: Vec<(std::path::PathBuf, u64)> = Vec::new();
    for (path, seq, entries) in pending_writes {
        if write_storage_entries(&path, &entries) {
            any_wrote = true;
            succeeded_pending.push((path, seq));
        } else {
            failed_pending.push((path, seq));
        }
    }
    let mut failed_origins = HashSet::new();
    let mut retry_dirty: Vec<(String, std::path::PathBuf, u64)> = Vec::new();
    for (origin, path, seq, entries) in dirty_writes {
        if write_storage_entries(&path, &entries) {
            any_wrote = true;
            succeeded_pending.push((path, seq));
        } else {
            failed_origins.insert(origin.clone());
            retry_dirty.push((origin, path, seq));
        }
    }

    // Phase 3: clear completed pending snapshots and re-arm retries atomically.
    let mut failed_evicted = !failed_pending.is_empty();
    if !succeeded_pending.is_empty() || !retry_dirty.is_empty() || !failed_pending.is_empty() {
        if !retry_dirty.is_empty() {
            tracing::warn!(
                "{label} persist: {} origin(s) failed to flush; keeping dirty for retry",
                retry_dirty.len()
            );
        }
        if !failed_pending.is_empty() {
            tracing::warn!(
                "{label} persist: {} evicted origin(s) failed to flush; keeping pending for retry",
                failed_pending.len()
            );
        }
        let map = storage_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut dirty_map = dirty_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut pending_map = pending_lock.lock().unwrap_or_else(PoisonError::into_inner);

        for (path, seq) in succeeded_pending {
            if pending_map.get(&path).is_some_and(|(cur, _)| *cur == seq) {
                pending_map.remove(&path);
            }
        }
        for (origin, path, seq) in retry_dirty {
            if map.contains_key(&origin) {
                dirty_map.entry(origin).or_insert(path.clone());
                if pending_map.get(&path).is_some_and(|(cur, _)| *cur == seq) {
                    pending_map.remove(&path);
                }
            } else if pending_map.get(&path).is_some_and(|(cur, _)| *cur == seq) {
                // Evicted while our write was failing: keep snapshot pending for retry.
                failed_pending.push((path, seq));
                failed_evicted = true;
            }
        }
        if pending_map.len() > MAX_RETRY_PENDING_EVICTED && !failed_pending.is_empty() {
            failed_pending.sort_by_key(|(_, seq)| *seq);
            for (path, seq) in failed_pending {
                if pending_map.len() <= MAX_RETRY_PENDING_EVICTED {
                    break;
                }
                if pending_map.get(&path).is_some_and(|(cur, _)| *cur == seq) {
                    pending_map.remove(&path);
                }
            }
        }
    }

    TableFlushOutcome {
        any_wrote,
        failed_origins,
        failed_evicted,
    }
}

fn flush_local_storage_with_io_lock(_io: &std::sync::MutexGuard<'_, ()>) -> FlushOutcome {
    let local = flush_table_with_io_lock(
        "localStorage",
        &LOCAL_STORAGE,
        &STORAGE_DIRTY,
        &PENDING_EVICTED_LOCAL,
    );
    let idb = flush_table_with_io_lock("IndexedDB", &IDB_STORAGE, &IDB_DIRTY, &PENDING_EVICTED_IDB);
    if (local.any_wrote || idb.any_wrote)
        && let Some(root) = diting_env::atomic_fs::StorageRoot::resolve().root_dir()
    {
        maybe_prune_storage_dirs(root);
    }
    FlushOutcome {
        failed_local: local.failed_origins,
        failed_idb: idb.failed_origins,
        failed_evicted_local: local.failed_evicted,
        failed_evicted_idb: idb.failed_evicted,
    }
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
    let res = flush_local_storage_with_io_lock(&io_guard);
    // Lock order: STORAGE_FLUSH_IO -> *_STORAGE -> *_LOADED -> *_DIRTY
    // (matches `handoff_evicted_locked` and `storage_load_locked`).
    {
        let mut map = LOCAL_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut loaded = LOCAL_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dirty = STORAGE_DIRTY.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain_keys(|k| {
            k.contains("::") || dirty.contains_key(k) || res.failed_local.contains(k)
        });
        map.compact_repack();
        loaded.retain(|k| dirty.contains_key(k) || res.failed_local.contains(k));
        loaded.shrink_to_fit();
    }
    {
        let mut map = IDB_STORAGE.lock().unwrap_or_else(PoisonError::into_inner);
        let mut loaded = IDB_STORAGE_LOADED
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dirty = IDB_DIRTY.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain_keys(|k| {
            k.contains("::") || dirty.contains_key(k) || res.failed_idb.contains(k)
        });
        map.compact_repack();
        loaded.retain(|k| dirty.contains_key(k) || res.failed_idb.contains(k));
        loaded.shrink_to_fit();
    }
    let should_retry = res.has_failures();
    drop(io_guard);
    if should_retry {
        schedule_storage_flush();
    }
}
