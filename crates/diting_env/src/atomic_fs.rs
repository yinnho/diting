//! Single-source-of-truth atomic private file I/O, persistent storage root
//! resolution ([`StorageRoot`]), and process-wide debounced background disk
//! flusher (`"diting-disk-flush"`).
//!
//! Replaces the three hand-rolled atomic writers (`cookies.rs`, `route_table.rs`,
//! `storage_disk.rs`) and two independent flusher threads (`route-table-flush`,
//! `localstorage-flush`) with one zero-TOCTOU, symlink-safe primitive.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ensure `dir` exists as a directory with owner-only (`0o700`) permissions on
/// Unix. When `tighten_existing` is `true`, an already-existing directory is
/// explicitly re-tightened to `0o700`; when `false`, existing directories keep
/// their permissions (avoiding `EPERM` when callers write into shared parent
/// directories like `/tmp`).
pub fn ensure_dir_private(dir: &Path, tighten_existing: bool) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    if dir.exists() {
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("parent path is not a directory: {}", dir.display()),
            ));
        }
        #[cfg(unix)]
        if tighten_existing {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(not(unix))]
        let _ = tighten_existing;
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = tighten_existing;
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

/// Reject symlink targets and pre-create a non-existent file with `0o600` +
/// `O_NOFOLLOW` on Unix (used for SQLite main DB + `-wal`/`-shm` sidecars so
/// plaintext credentials never touch disk world-readable).
pub fn ensure_private_file_no_symlink(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("refusing symlink store path: {}", path.display()),
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)
                {
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidInput,
                                format!("refusing symlink store path: {}", path.display()),
                            ));
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(e) => return Err(e),
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Atomically write `bytes` to `path` with owner-only (`0o600`) permissions
/// from inode creation:
/// 1. Refuses an existing symlink at `path`.
/// 2. Creates parent directories if absent (`0o700` on Unix).
/// 3. Allocates a unique sibling `.tmp` file via `create_new(true)` +
///    `O_NOFOLLOW` + `mode(0o600)` (never colliding across concurrent writers
///    or exposing plaintext under a loose umask).
/// 4. Writes all bytes, enforces `0o600` via `fchmod`, closes, and atomically
///    renames onto `path` (cleaning up the temp file on any error).
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to write through symlink: {}", path.display()),
            ));
        }
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_dir_private(parent, false)?;

    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("state");
    let pid = std::process::id();

    let (mut file, tmp_path) = {
        let mut created = None;
        for _ in 0..16 {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".{fname}.{pid}.{seq}.tmp"));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            match opts.open(&candidate) {
                Ok(f) => {
                    created = Some((f, candidate));
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        created.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("failed to allocate unique temp file for {}", path.display()),
            )
        })?
    };

    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unified persistent storage root
// ---------------------------------------------------------------------------

/// Single-source-of-truth persistent storage root shared across SQLite,
/// cookies, `route-table.json`, `proxy-rules.json`, `localStorage/`, and
/// `indexedDB/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageRoot {
    /// `DITING_EPHEMERAL=1`: all state stays strictly in memory.
    Ephemeral,
    /// Persistent on-disk data directory (`DITING_STORAGE_DIR` >
    /// `DITING_COOKIE_STORE_DIR` > platform `app_data_dir()` > `.`).
    Disk(PathBuf),
}

impl StorageRoot {
    /// Resolve the active storage root from the current environment.
    pub fn resolve() -> Self {
        if crate::env_knobs::ephemeral() {
            Self::Ephemeral
        } else {
            Self::Disk(crate::env_knobs::storage_data_dir().unwrap_or_else(|| PathBuf::from(".")))
        }
    }

    pub fn is_ephemeral(&self) -> bool {
        matches!(self, Self::Ephemeral)
    }

    pub fn root_dir(&self) -> Option<&Path> {
        match self {
            Self::Ephemeral => None,
            Self::Disk(dir) => Some(dir.as_path()),
        }
    }

    /// Persistent path for `route-table.json` (`None` under ephemeral mode or
    /// unpinned unit tests inside `diting_env`).
    pub fn route_table_path(&self) -> Option<PathBuf> {
        if self.is_ephemeral() {
            return None;
        }
        if let Some(dir) = crate::env_knobs::data_dir_override() {
            return Some(dir.join("route-table.json"));
        }
        #[cfg(test)]
        {
            None
        }
        #[cfg(not(test))]
        {
            crate::env_knobs::app_data_dir().map(|d| d.join("route-table.json"))
        }
    }

    /// Persistent path for `proxy-rules.json` (explicit `DITING_PROXY_RULES`
    /// file path takes precedence; otherwise under the active data directory).
    pub fn proxy_rules_path(&self) -> Option<PathBuf> {
        if let Ok(val) = std::env::var("DITING_PROXY_RULES") {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('[') {
                return Some(PathBuf::from(trimmed));
            }
        }
        if self.is_ephemeral() {
            return None;
        }
        crate::env_knobs::storage_data_dir().map(|d| d.join("proxy-rules.json"))
    }

    /// Canonical shared cookie store path (`None` under ephemeral mode).
    pub fn cookie_store_path(&self) -> Option<PathBuf> {
        if self.is_ephemeral() {
            return None;
        }
        Some(crate::env_knobs::cookie_store_path())
    }

    /// Origin-scoped storage directory (`localStorage` / `indexedDB`).
    pub fn origin_storage_dir(&self, subdir: &str) -> Option<PathBuf> {
        self.root_dir().map(|d| d.join(subdir))
    }

    /// Canonical SQLite cache DB path (`":memory:"` under ephemeral mode).
    pub fn sqlite_db_path(&self, store_path_override: Option<PathBuf>) -> PathBuf {
        if self.is_ephemeral() {
            return PathBuf::from(":memory:");
        }
        if let Some(p) = store_path_override {
            return p;
        }
        if let Some(dir) = crate::env_knobs::data_dir_override() {
            return dir.join("cache.db");
        }
        crate::env_knobs::app_data_dir()
            .map(|d| d.join("cache.db"))
            .unwrap_or_else(|| PathBuf::from("cache.db"))
    }
}

// ---------------------------------------------------------------------------
// Single shared debounced background disk flusher
// ---------------------------------------------------------------------------

/// Callback invoked by the shared `"diting-disk-flush"` thread. Return `true`
/// when one or more writes failed and should be retried with exponential
/// backoff; return `false` when clean.
pub type FlushCallback = fn() -> bool;

struct FlushTask {
    debounce: Duration,
    max_backoff: Duration,
    current_backoff: Duration,
    callback: FlushCallback,
    next_run: Option<Instant>,
}

struct FlusherHub {
    tasks: Mutex<HashMap<&'static str, FlushTask>>,
    cvar: Condvar,
}

static FLUSHER_HUB: OnceLock<FlusherHub> = OnceLock::new();

fn flusher_hub() -> &'static FlusherHub {
    FLUSHER_HUB.get_or_init(|| FlusherHub {
        tasks: Mutex::new(HashMap::new()),
        cvar: Condvar::new(),
    })
}

fn ensure_flusher_thread() {
    static SPAWN: Once = Once::new();
    SPAWN.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("diting-disk-flush".to_string())
            .spawn(flusher_loop);
    });
}

fn flusher_loop() {
    let hub = flusher_hub();
    loop {
        let due: Vec<(&'static str, FlushCallback)> = {
            let mut tasks = hub.tasks.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let now = Instant::now();
                let mut earliest: Option<Instant> = None;
                let mut ready = Vec::new();
                for (&key, task) in tasks.iter_mut() {
                    if let Some(at) = task.next_run {
                        if at <= now {
                            task.next_run = None;
                            ready.push((key, task.callback));
                        } else {
                            earliest = Some(earliest.map_or(at, |e| e.min(at)));
                        }
                    }
                }
                if !ready.is_empty() {
                    break ready;
                }
                tasks = match earliest {
                    Some(at) => {
                        let wait = at.saturating_duration_since(now);
                        hub.cvar
                            .wait_timeout(tasks, wait)
                            .unwrap_or_else(|e| e.into_inner())
                            .0
                    }
                    None => hub.cvar.wait(tasks).unwrap_or_else(|e| e.into_inner()),
                };
            }
        };

        for (key, cb) in due {
            let had_failure = cb();
            let mut tasks = hub.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(task) = tasks.get_mut(key) {
                if had_failure {
                    let retry_in = task.current_backoff;
                    task.current_backoff = (task.current_backoff * 2).min(task.max_backoff);
                    let target = Instant::now() + retry_in;
                    task.next_run = Some(task.next_run.map_or(target, |cur| cur.min(target)));
                } else {
                    task.current_backoff = task.debounce;
                }
            }
        }
    }
}

/// Schedule (or coalesce) a named debounced disk flush on the single
/// process-wide `"diting-disk-flush"` background thread.
pub fn schedule_debounced_flush(
    key: &'static str,
    debounce: Duration,
    max_backoff: Duration,
    callback: FlushCallback,
) {
    ensure_flusher_thread();
    let hub = flusher_hub();
    let mut tasks = hub.tasks.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let max_b = max_backoff.max(debounce);
    let entry = tasks.entry(key).or_insert_with(|| FlushTask {
        debounce,
        max_backoff: max_b,
        current_backoff: debounce,
        callback,
        next_run: None,
    });
    entry.debounce = debounce;
    entry.max_backoff = max_b;
    entry.callback = callback;
    if entry.next_run.is_none() {
        entry.next_run = Some(now + debounce);
    }
    hub.cvar.notify_one();
}

/// Synchronously run every registered debounced flush task immediately (used
/// by graceful shutdown hooks).
pub fn flush_all_debounced_now() {
    let Some(hub) = FLUSHER_HUB.get() else {
        return;
    };
    let callbacks: Vec<FlushCallback> = {
        let mut tasks = hub.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks
            .values_mut()
            .map(|t| {
                t.next_run = None;
                t.callback
            })
            .collect()
    };
    for cb in callbacks {
        let _ = cb();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn unique_test_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "diting-atomic-fs-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    #[test]
    fn write_atomic_private_enforces_perms_cleans_tmp_and_handles_concurrency() {
        let dir = unique_test_dir("perms");
        let path = dir.join("nested").join("state.json");

        write_atomic_private(&path, br#"{"v":1}"#).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"v":1}"#);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let dir_mode = fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);

            // Re-writing over a loose existing file lands 0600.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            write_atomic_private(&path, br#"{"v":2}"#).unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);

            // Symlink target is refused.
            let link = dir.join("nested").join("link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(write_atomic_private(&link, b"nope").is_err());
        }

        // Concurrent writes to the same file never collide on temp names.
        let mut handles = Vec::new();
        for i in 0..8usize {
            let p = path.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..10usize {
                    let body = format!("{{\"t\":{i},\"j\":{j}}}");
                    write_atomic_private(&p, body.as_bytes()).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let final_body = fs::read_to_string(&path).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&final_body).unwrap();
        assert!(parsed.get("t").is_some());

        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_debounced_flusher_coalesces_and_retries_on_failure() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn cb() -> bool {
            let n = CALLS.fetch_add(1, Ordering::SeqCst);
            // Fail on the first invocation to verify backoff retry, then succeed.
            n == 0
        }

        CALLS.store(0, Ordering::SeqCst);
        let d = Duration::from_millis(25);
        // Rapid burst coalesces into one scheduled run.
        for _ in 0..5 {
            schedule_debounced_flush("test-coalesce-retry", d, Duration::from_millis(80), cb);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while CALLS.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            CALLS.load(Ordering::SeqCst) >= 2,
            "expected initial run + retry after failure, got {}",
            CALLS.load(Ordering::SeqCst)
        );
    }
}
