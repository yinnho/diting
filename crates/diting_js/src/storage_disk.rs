//! On-disk JSON persistence for origin-scoped `localStorage` and `IndexedDB`
//! buckets (`~/.diting/storage/{localStorage,indexedDB}/*.json`).
//!
//! Kept outside `ops/` so the V8 op bridge stays 100% zero-JSON while disk
//! files retain the stable on-disk JSON key-value format.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;

const MAX_STORAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn read_storage_entries(path: &Path) -> Option<HashMap<String, String>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STORAGE_FILE_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<HashMap<String, String>>(&raw).ok()
}

pub(crate) fn write_storage_entries(path: &Path, entries: &HashMap<String, String>) -> bool {
    let payload = serde_json::to_string(entries).unwrap_or_else(|_| "{}".to_string());
    write_storage_file(path, &payload)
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
