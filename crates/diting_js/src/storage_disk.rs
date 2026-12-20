//! On-disk JSON persistence for origin-scoped `localStorage` and `IndexedDB`
//! buckets (`~/.diting/storage/{localStorage,indexedDB}/*.json`).
//!
//! Kept outside `ops/` so the V8 op bridge stays 100% zero-JSON while disk
//! files retain the stable on-disk JSON key-value format.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_STORAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const DEFAULT_MAX_DISK_STORAGE_FILES: usize = 512;
const DEFAULT_MAX_DISK_STORAGE_BYTES: u64 = 128 * 1024 * 1024;
const DISK_PRUNE_INTERVAL_SECS: i64 = 60;
const STALE_TMP_AGE: Duration = Duration::from_secs(300);

static LAST_DISK_PRUNE_SECS: AtomicI64 = AtomicI64::new(0);

fn max_disk_storage_files() -> usize {
    std::env::var("DITING_STORAGE_MAX_FILES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_DISK_STORAGE_FILES)
}

fn max_disk_storage_bytes() -> u64 {
    std::env::var("DITING_STORAGE_MAX_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_DISK_STORAGE_BYTES)
}

pub(crate) fn read_storage_entries(path: &Path) -> Option<HashMap<String, String>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STORAGE_FILE_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<HashMap<String, String>>(&raw).ok()
}

pub(crate) fn write_storage_entries(path: &Path, entries: &HashMap<String, String>) -> bool {
    // Clearing an origin's storage deletes the file instead of leaving empty
    // `{}` tombstones accumulating indefinitely across thousands of origins.
    if entries.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => {
                tracing::warn!(
                    "localStorage persist: remove empty {} failed: {}",
                    path.display(),
                    e
                );
                false
            }
        };
    }
    let payload = serde_json::to_string(entries).unwrap_or_else(|_| "{}".to_string());
    write_storage_file(path, &payload)
}

/// Throttled disk retention sweep for `localStorage/` and `indexedDB/` under
/// `root` (runs on the background flusher thread, never on a V8 thread).
pub(crate) fn maybe_prune_storage_dirs(root: &Path) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let prev = LAST_DISK_PRUNE_SECS.load(Ordering::Relaxed);
    if now.saturating_sub(prev) < DISK_PRUNE_INTERVAL_SECS {
        return;
    }
    if LAST_DISK_PRUNE_SECS
        .compare_exchange(prev, now, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let max_files = max_disk_storage_files();
    let max_bytes = max_disk_storage_bytes();
    for subdir in ["localStorage", "indexedDB"] {
        prune_storage_subdir(&root.join(subdir), max_files, max_bytes);
    }
}

/// Enforce file-count and total-byte bounds in one storage directory, removing
/// oldest-modified `.json` files first and cleaning stale `.tmp` leftovers.
pub(crate) fn prune_storage_subdir(dir: &Path, max_files: usize, max_bytes: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "tmp" {
            if now.duration_since(mtime).unwrap_or_default() >= STALE_TMP_AGE {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if ext != "json" {
            continue;
        }
        let len = meta.len();
        // Clean legacy `{}` empty files left behind by older releases.
        if len <= 2
            && std::fs::read_to_string(&path)
                .map(|s| s.trim() == "{}")
                .unwrap_or(false)
        {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        total_bytes = total_bytes.saturating_add(len);
        files.push((mtime, len, path));
    }

    if files.len() <= max_files && total_bytes <= max_bytes {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    let mut remaining = files.len();
    for (_, len, path) in files {
        if remaining <= max_files && total_bytes <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            remaining = remaining.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn write_storage_file(path: &Path, payload: &str) -> bool {
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            tracing::warn!(
                "localStorage persist: create_dir_all({}) failed: {}",
                parent.display(),
                e
            );
            return false;
        }
    }
    // tmp + rename so a mid-write kill never leaves a truncated store;
    // 0600 to match the cookie store — this file carries login tokens too.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_empty_deletes_file_and_prune_enforces_file_and_byte_caps() {
        let dir = std::env::temp_dir().join(format!(
            "diting-storage-disk-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Writing non-empty entries creates file; writing empty map removes it.
        let p = dir.join("origin_clear.json");
        let mut entries = HashMap::new();
        entries.insert("k".to_string(), "v".to_string());
        assert!(write_storage_entries(&p, &entries));
        assert!(p.exists());
        assert!(write_storage_entries(&p, &HashMap::new()));
        assert!(
            !p.exists(),
            "clearing all keys must delete the storage file instead of leaving {{}}"
        );

        // 2. Legacy `{}` file is removed by prune; oldest-mtime files are evicted
        // first until both `max_files` and `max_bytes` hold.
        let legacy_empty = dir.join("legacy_empty.json");
        std::fs::write(&legacy_empty, "{}").unwrap();
        for i in 0..6u8 {
            let fp = dir.join(format!("f{i}.json"));
            std::fs::write(&fp, format!("{{\"d\":\"{}\"}}", "x".repeat(40))).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        // Cap at max_files=3 and max_bytes=120 (~2 files of ~50 bytes each).
        prune_storage_subdir(&dir, 3, 120);
        assert!(!legacy_empty.exists(), "legacy {{}} file must be pruned");
        let remaining: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let total_bytes: u64 = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(
            remaining.len() <= 3,
            "file count cap breached: {remaining:?}"
        );
        assert!(total_bytes <= 120, "byte cap breached: {total_bytes}");
        assert!(
            remaining.iter().any(|n| n == "f5.json"),
            "newest file must survive oldest-first pruning: {remaining:?}"
        );
        assert!(
            !remaining.iter().any(|n| n == "f0.json"),
            "oldest file must be evicted first: {remaining:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
