//! Durable local store: everything fetched or searched through this process
//! is persisted to a SQLite database (default: the app data dir's cache.db) so
//! an agent can query what it has already seen instead of re-fetching.
//!
//! Layout: `pages` (one row per fetched URL, FTS5-indexed) + `searches`
//! (whole result sets, lookup by substring — small table, no FTS needed).
//! The FTS index is contentless (`content=''`, `contentless_delete=1`) and
//! synced manually from `record_fetch`, which lets us index CJK-split text
//! (one token per character) while keeping the original text in `pages` —
//! unicode61 can't segment CJK, so a plain index would make every Chinese
//! query a single unmatchable token.
//!
//! Multi-tenant note: rows carry an `owner`. `DITING_STORE_SCOPE`
//! defaults to `global` (single-user instances share one pool); set to
//! `session` on multi-client deployments so each session only sees its
//! own rows.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

pub const REST_OWNER: &str = "rest";

const DEFAULT_PAGE_TTL_HOURS: i64 = 24 * 30;
const DEFAULT_SEARCH_TTL_HOURS: i64 = 24 * 7;
const PURGE_INTERVAL_SECS: i64 = 600;
const DEFAULT_MAX_CACHED_PAGES: usize = 2_000;
const DEFAULT_MAX_CACHED_PAGE_BYTES: i64 = 64 * 1024 * 1024;
const DEFAULT_MAX_CACHED_SEARCHES: usize = 1_000;

fn max_cached_pages() -> usize {
    std::env::var("DITING_STORE_MAX_PAGES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_CACHED_PAGES)
}

fn max_cached_page_bytes() -> i64 {
    std::env::var("DITING_STORE_MAX_MB")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&mb| mb > 0)
        .map(|mb| mb.saturating_mul(1024 * 1024))
        .unwrap_or(DEFAULT_MAX_CACHED_PAGE_BYTES)
}

fn max_cached_searches() -> usize {
    std::env::var("DITING_STORE_MAX_SEARCHES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_CACHED_SEARCHES)
}

static STORE: OnceLock<Mutex<Option<Store>>> = OnceLock::new();
static LAST_PURGE: AtomicI64 = AtomicI64::new(0);

struct Store {
    conn: Connection,
}

// ---------------------------------------------------------------------------
// Configuration (env, read per call so operators can flip without init order)
// ---------------------------------------------------------------------------

fn enabled() -> bool {
    match std::env::var("DITING_STORE") {
        Ok(v) => !matches!(v.trim(), "0" | "false" | "off"),
        Err(_) => true,
    }
}

/// #65: whether `DITING_STORE` leaves the local store on — for the startup
/// warning and `diting doctor`, which must say what each persistent face does.
pub(crate) fn is_enabled() -> bool {
    enabled()
}

/// Where the local store lives (":memory:" under DITING_EPHEMERAL).
pub(crate) fn location() -> String {
    db_path().display().to_string()
}

fn db_path() -> PathBuf {
    // Ephemeral is the no-disk-state contract — it outranks every path
    // knob. :memory: works because with_store holds one connection for the
    // process lifetime.
    if crate::config::ephemeral() {
        return PathBuf::from(":memory:");
    }
    if let Ok(p) = std::env::var("DITING_STORE_PATH") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    // An isolated instance (STORAGE_DIR / COOKIE_STORE_DIR pinned by e.g.
    // the "isolated private database" repro in #203) must not reach into
    // the shared store: session snapshots live here, and restore_all()
    // would otherwise revive foreign sessions — stale localStorage ghosts
    // included — straight into the "fresh" instance.
    if let Some(dir) = diting::env_knobs::data_dir_override() {
        return dir.join("cache.db");
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default();
    if home.is_empty() {
        return PathBuf::from("cache.db");
    }
    // One data dir per machine (2026-11-22): the store lives in app_data_dir
    // beside cookie-store.json and localStorage/. Carry the pre-move default
    // (~/.diting/cache.db) over once — rename, so WAL/SHM stay coherent with
    // the main file. A live process holding the old path keeps its handle;
    // its next start picks up the new one.
    let Some(dir) = crate::config::app_data_dir() else {
        return PathBuf::from(home).join(".diting").join("cache.db");
    };
    let new = dir.join("cache.db");
    let legacy = PathBuf::from(home).join(".diting");
    if !new.exists() && legacy.join("cache.db").exists() {
        for f in ["cache.db", "cache.db-wal", "cache.db-shm"] {
            let from = legacy.join(f);
            if from.exists() {
                let _ = std::fs::rename(&from, dir.join(f));
            }
        }
    }
    new
}

fn scope_global() -> bool {
    std::env::var("DITING_STORE_SCOPE")
        .map(|v| v.trim() != "session")
        .unwrap_or(true)
}

fn page_ttl_hours() -> i64 {
    env_hours("DITING_STORE_TTL_HOURS", DEFAULT_PAGE_TTL_HOURS)
}

fn search_ttl_hours() -> i64 {
    env_hours("DITING_STORE_SEARCH_TTL_HOURS", DEFAULT_SEARCH_TTL_HOURS)
}

fn env_hours(name: &str, default: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&h| h > 0)
        .unwrap_or(default)
}

/// Canonical owner under the active scope. Pub for the account layer: its
/// live-jar registry keys must agree with the store rows, so every face
/// (e.g. the REST owner "rest") converges on one account under the
/// default global scope.
pub fn norm_owner(owner: &str) -> String {
    if scope_global() {
        "global".to_string()
    } else {
        owner.to_string()
    }
}

// ---------------------------------------------------------------------------
// URL normalization + CJK text prep
// ---------------------------------------------------------------------------

/// Canonical form used for dedup: lowercase scheme/host, drop default port
/// and fragment, strip trailing empty query. Path/query kept verbatim.
fn normalize_url(raw: &str) -> String {
    let parsed = match url::Url::parse(raw) {
        Ok(u) => u,
        Err(_) => return raw.trim().to_string(),
    };
    let mut out = format!("{}://", parsed.scheme());
    match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => {
            let default =
                (parsed.scheme() == "https" && p == 443) || (parsed.scheme() == "http" && p == 80);
            if default {
                out.push_str(&h.to_lowercase());
            } else {
                out.push_str(&format!("{}:{}", h.to_lowercase(), p));
            }
        }
        (Some(h), None) => out.push_str(&h.to_lowercase()),
        _ => {}
    }
    out.push_str(parsed.path());
    if let Some(q) = parsed.query() {
        if !q.is_empty() {
            out.push('?');
            out.push_str(q);
        }
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // kana
        | 0x3400..=0x4DBF // CJK ext A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xAC00..=0xD7AF // hangul
        | 0xF900..=0xFAFF // CJK compat
    )
}

/// One token per CJK character (spaces inserted) so the unicode61 tokenizer
/// can match Chinese substrings as FTS phrases.
fn split_cjk(text: &str) -> String {
    let mut out = String::with_capacity(text.len().saturating_add(text.len() / 2));
    let mut prev_cjk = false;
    for (i, c) in text.chars().enumerate() {
        let cjk = is_cjk(c);
        if i > 0 && (cjk || prev_cjk) {
            out.push(' ');
        }
        out.push(c);
        prev_cjk = cjk;
    }
    out
}

fn now() -> i64 {
    crate::now_secs() as i64
}

// ---------------------------------------------------------------------------
// Store core (unit-testable without touching process-global state)
// ---------------------------------------------------------------------------

impl Store {
    fn open(path: &std::path::Path) -> Result<Store, String> {
        // Ephemeral mode uses `:memory:` — never touch the filesystem or create
        // a literal `./:memory:` file in CWD.
        let is_memory = path == std::path::Path::new(":memory:");
        let conn = if is_memory {
            Connection::open_in_memory().map_err(|e| e.to_string())?
        } else {
            if let Some(dir) = path.parent() {
                if !dir.as_os_str().is_empty() {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt as _;
                        if !dir.exists() {
                            std::fs::DirBuilder::new()
                                .recursive(true)
                                .mode(0o700)
                                .create(dir)
                                .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
                        }
                    }
                    #[cfg(not(unix))]
                    std::fs::create_dir_all(dir)
                        .map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                let check_or_precreate = |p: &std::path::Path| -> Result<(), String> {
                    if let Ok(meta) = std::fs::symlink_metadata(p) {
                        if meta.file_type().is_symlink() {
                            return Err(format!("refusing symlink store path: {}", p.display()));
                        }
                    } else {
                        // Pre-create with 0600 + O_NOFOLLOW so plaintext session cookies/tokens
                        // in the main DB or WAL/SHM sidecars are never created world-readable.
                        let _ = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .mode(0o600)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(p);
                    }
                    Ok(())
                };
                check_or_precreate(path)?;
                for suffix in ["-wal", "-shm"] {
                    let mut p = path.as_os_str().to_os_string();
                    p.push(suffix);
                    check_or_precreate(&std::path::PathBuf::from(p))?;
                }
            }
            let conn = Connection::open(path).map_err(|e| e.to_string())?;
            let _ = conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;");
            let _: String = conn
                .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            conn
        };
        conn.execute_batch(
            "PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-2048;
             CREATE TABLE IF NOT EXISTS pages (
                 id INTEGER PRIMARY KEY,
                 owner TEXT NOT NULL,
                 url TEXT NOT NULL,
                 norm_url TEXT NOT NULL,
                 title TEXT NOT NULL DEFAULT '',
                 content TEXT NOT NULL DEFAULT '',
                 tier TEXT NOT NULL DEFAULT '',
                 truncated INTEGER NOT NULL DEFAULT 0,
                 content_hash TEXT NOT NULL DEFAULT '',
                 fetched_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 UNIQUE(owner, norm_url)
             );
             CREATE INDEX IF NOT EXISTS idx_pages_expires ON pages(expires_at);
             CREATE INDEX IF NOT EXISTS idx_pages_owner_time ON pages(owner, fetched_at);
             CREATE TABLE IF NOT EXISTS searches (
                 id INTEGER PRIMARY KEY,
                 owner TEXT NOT NULL,
                 query TEXT NOT NULL,
                 categories TEXT NOT NULL DEFAULT '',
                 n_results INTEGER NOT NULL DEFAULT 0,
                 results_json TEXT NOT NULL DEFAULT '[]',
                 searched_at INTEGER NOT NULL,
                 expires_at INTEGER NOT NULL,
                 UNIQUE(owner, query, categories)
             );
             CREATE INDEX IF NOT EXISTS idx_searches_expires ON searches(expires_at);
             CREATE VIRTUAL TABLE IF NOT EXISTS pages_fts USING fts5(
                 title, content, url, content='', contentless_delete=1
             );
             CREATE TABLE IF NOT EXISTS session_snapshots (
                 id TEXT PRIMARY KEY,
                 snapshot TEXT NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_session_snapshots_updated
                 ON session_snapshots(updated_at DESC);
             CREATE TABLE IF NOT EXISTS accounts (
                 owner TEXT NOT NULL,
                 name TEXT NOT NULL,
                 record TEXT NOT NULL,
                 updated_at INTEGER NOT NULL,
                 PRIMARY KEY (owner, name)
             );
             CREATE TABLE IF NOT EXISTS kv_meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|e| e.to_string())?;
        // Migration for stores created before drift tracking: consecutive-sample
        // hashes (prev_hash/prev_fetched_at) power changed_since_prev.
        for (col, ddl) in [
            (
                "prev_hash",
                "ALTER TABLE pages ADD COLUMN prev_hash TEXT NOT NULL DEFAULT ''",
            ),
            (
                "prev_fetched_at",
                "ALTER TABLE pages ADD COLUMN prev_fetched_at INTEGER NOT NULL DEFAULT 0",
            ),
        ] {
            let known: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('pages') WHERE name=?1",
                    params![col],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)
                .unwrap_or(true);
            if !known {
                let _ = conn.execute(ddl, []);
            }
        }
        #[cfg(unix)]
        if !is_memory {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                tracing::warn!(
                    path = %path.display(),
                    "store: failed to restrict sqlite permissions to 0o600: {e}"
                );
            }
            for suffix in ["-wal", "-shm"] {
                let mut p = path.as_os_str().to_os_string();
                p.push(suffix);
                let sidecar = std::path::PathBuf::from(p);
                if let Err(e) =
                    std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o600))
                {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(
                            path = %sidecar.display(),
                            "store: failed to restrict sqlite sidecar permissions to 0o600: {e}"
                        );
                    }
                }
            }
        }
        Ok(Store { conn })
    }

    /// Upsert one page sample; returns `(content_hash, changed_since_prev)`
    /// so the fetch response can carry the drift receipt. `("", None)` when
    /// there is nothing to record.
    fn record_fetch(
        &self,
        owner: &str,
        url: &str,
        title: &str,
        content: &str,
        tier: &str,
        truncated: bool,
    ) -> (String, Option<bool>) {
        if content.is_empty() {
            return (String::new(), None);
        }
        const MAX_STORED_PAGE_BYTES: usize = 1024 * 1024;
        let (stored_content, stored_truncated) = if content.len() > MAX_STORED_PAGE_BYTES {
            let mut cut = MAX_STORED_PAGE_BYTES;
            while cut > 0 && !content.is_char_boundary(cut) {
                cut -= 1;
            }
            (&content[..cut], true)
        } else {
            (content, truncated)
        };
        let norm = normalize_url(url);
        let hash = hex(&Sha256::digest(content.as_bytes()));
        let ts = now();
        let expires = ts.saturating_add(page_ttl_hours().saturating_mul(3600));
        // Keep the previous sample's hash so repeated fetches of the same
        // source expose drift (a rate-limited origin serving frozen 200s
        // shows up as changed_since_prev=false across samples).
        let prev: (String, i64) = self
            .conn
            .query_row(
                "SELECT content_hash, fetched_at FROM pages WHERE owner=?1 AND norm_url=?2",
                params![owner, norm],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_default();
        let changed = (!prev.0.is_empty()).then(|| prev.0 != hash);
        // Combine page UPSERT + contentless FTS5 delete/insert into ONE
        // transaction to avoid 3x WAL amplification and keep pages/FTS atomic.
        let started_tx = self.conn.execute_batch("BEGIN IMMEDIATE").is_ok();
        let res = self.conn.query_row(
            "INSERT INTO pages (owner, url, norm_url, title, content, tier, truncated,
                                content_hash, prev_hash, prev_fetched_at, fetched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(owner, norm_url) DO UPDATE SET
                 url=excluded.url, title=excluded.title, content=excluded.content,
                 tier=excluded.tier, truncated=excluded.truncated,
                 content_hash=excluded.content_hash,
                 prev_hash=excluded.prev_hash, prev_fetched_at=excluded.prev_fetched_at,
                 fetched_at=excluded.fetched_at, expires_at=excluded.expires_at
             RETURNING id",
            params![
                owner,
                url,
                norm,
                title,
                stored_content,
                tier,
                stored_truncated as i64,
                hash,
                prev.0,
                prev.1,
                ts,
                expires
            ],
            |r| r.get::<_, i64>(0),
        );
        match res {
            Ok(id) => {
                let fts_ok = self
                    .conn
                    .execute("DELETE FROM pages_fts WHERE rowid = ?1", params![id])
                    .and_then(|_| {
                        self.conn.execute(
                            "INSERT INTO pages_fts (rowid, title, content, url) VALUES (?1, ?2, ?3, ?4)",
                            params![id, split_cjk(title), split_cjk(stored_content), norm],
                        )
                    })
                    .is_ok();
                if started_tx {
                    if fts_ok {
                        if let Err(e) = self.conn.execute_batch("COMMIT") {
                            tracing::warn!("store: COMMIT failed on page upsert: {e}");
                        }
                    } else if let Err(e) = self.conn.execute_batch("ROLLBACK") {
                        tracing::warn!("store: ROLLBACK failed after FTS error: {e}");
                    }
                }
                (hash, changed)
            }
            Err(e) => {
                if started_tx {
                    if let Err(rb_err) = self.conn.execute_batch("ROLLBACK") {
                        tracing::warn!("store: ROLLBACK failed after page upsert error: {rb_err}");
                    }
                }
                tracing::debug!("store: page upsert failed: {e}");
                (String::new(), None)
            }
        }
    }

    fn record_search(
        &self,
        owner: &str,
        query: &str,
        categories: &str,
        results_json: &str,
        n_results: usize,
    ) {
        let ts = now();
        let expires = ts.saturating_add(search_ttl_hours().saturating_mul(3600));
        if let Err(e) = self.conn.execute(
            "INSERT INTO searches (owner, query, categories, n_results, results_json,
                                   searched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(owner, query, categories) DO UPDATE SET
                 n_results=excluded.n_results, results_json=excluded.results_json,
                 searched_at=excluded.searched_at, expires_at=excluded.expires_at",
            params![
                owner,
                query,
                categories,
                n_results as i64,
                results_json,
                ts,
                expires
            ],
        ) {
            tracing::debug!("store: search upsert failed: {e}");
        }
    }

    /// Locate the nearest ATX heading above the first occurrence of any
    /// query term in a stored page's markdown — the `[§ heading]` a search
    /// hit can prefix its snippet with so an agent knows where on the page
    /// the match landed. `None` when the page isn't cached or no heading
    /// precedes the match.
    fn section_for_hit(&self, owner: &str, url: &str, terms: &[&str]) -> Option<String> {
        let content: String = self
            .conn
            .query_row(
                "SELECT content FROM pages WHERE owner = ?1 AND norm_url = ?2 AND expires_at > ?3",
                params![owner, normalize_url(url), now()],
                |r| r.get(0),
            )
            .ok()?;
        let mut best_off: Option<usize> = None;
        for t in terms {
            if t.chars().count() < 2 {
                continue;
            } // skip CJK single chars / noise
            if let Some(i) = content.find(t) {
                best_off = Some(match best_off {
                    Some(b) => b.min(i),
                    None => i,
                });
            }
        }
        let off = best_off?;
        let before = &content[..off];
        before.lines().rev().find_map(|l| {
            let t = l.trim_start();
            let hashes = t.chars().take_while(|c| *c == '#').count();
            if (1..=4).contains(&hashes) {
                t[hashes..].strip_prefix(' ').map(|h| h.trim().to_string())
            } else {
                None
            }
        })
    }

    /// Read a stored search back: `(results_json, searched_at)` when a
    /// fresh (TTL-valid) row exists for this owner/query/category triple.
    /// The write side has been landing rows since v0.3; this read makes
    /// them a persistence layer instead of write-only telemetry.
    fn lookup_search(&self, owner: &str, query: &str, categories: &str) -> Option<(String, i64)> {
        self.conn
            .query_row(
                "SELECT results_json, searched_at FROM searches
                 WHERE owner=?1 AND query=?2 AND categories=?3 AND expires_at > ?4",
                params![owner, query, categories, now()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .ok()
    }

    /// Drop expired rows and enforce row/byte retention caps (FTS first —
    /// contentless index has no row of its own to cascade), then optimize FTS5,
    /// incrementally vacuum freed pages, and truncate the WAL. Throttled so
    /// the write path pays this at most every 10 min.
    fn purge_expired(&self) {
        let ts = now();
        let last = LAST_PURGE.load(Ordering::Relaxed);
        if ts - last < PURGE_INTERVAL_SECS {
            return;
        }
        LAST_PURGE.store(ts, Ordering::Relaxed);
        self.enforce_retention_bounds(
            ts,
            max_cached_pages(),
            max_cached_page_bytes(),
            max_cached_searches(),
        );
    }

    /// Unthrottled retention pass used by [`purge_expired`] and unit tests.
    /// Returns total rows removed across `pages` and `searches`.
    fn enforce_retention_bounds(
        &self,
        ts: i64,
        max_pages: usize,
        max_page_bytes: i64,
        max_searches: usize,
    ) -> usize {
        let mut removed_pages = 0usize;
        let mut removed_searches = 0usize;
        let started_tx = self.conn.execute_batch("BEGIN IMMEDIATE").is_ok();

        // 1. Delete TTL-expired rows.
        if let Err(e) = self.conn.execute(
            "DELETE FROM pages_fts WHERE rowid IN
                 (SELECT id FROM pages WHERE expires_at < ?1)",
            params![ts],
        ) {
            tracing::debug!("store: fts purge failed: {e}");
        }
        if let Ok(n) = self
            .conn
            .execute("DELETE FROM pages WHERE expires_at < ?1", params![ts])
        {
            removed_pages += n;
        }
        if let Ok(n) = self
            .conn
            .execute("DELETE FROM searches WHERE expires_at < ?1", params![ts])
        {
            removed_searches += n;
        }

        // 2. Enforce row-count cap on `pages` (evict oldest fetched_at first).
        let page_count: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM pages", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize;
        if page_count > max_pages {
            let excess = (page_count - max_pages) as i64;
            let _ = self.conn.execute(
                "DELETE FROM pages_fts WHERE rowid IN (
                     SELECT id FROM pages ORDER BY fetched_at ASC, id ASC LIMIT ?1
                 )",
                params![excess],
            );
            if let Ok(n) = self.conn.execute(
                "DELETE FROM pages WHERE id IN (
                     SELECT id FROM pages ORDER BY fetched_at ASC, id ASC LIMIT ?1
                 )",
                params![excess],
            ) {
                removed_pages += n;
            }
        }

        // 3. Enforce total content-byte cap on `pages` (evict oldest first).
        let total_bytes: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(CAST(content AS BLOB))), 0) FROM pages",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if total_bytes > max_page_bytes {
            let mut over = total_bytes - max_page_bytes;
            let mut victims = Vec::new();
            if let Ok(mut stmt) = self.conn.prepare(
                "SELECT id, LENGTH(CAST(content AS BLOB)) FROM pages ORDER BY fetched_at ASC, id ASC",
            ) {
                if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))) {
                    for row in rows.flatten() {
                        victims.push(row.0);
                        over -= row.1;
                        if over <= 0 {
                            break;
                        }
                    }
                }
            }
            for id in victims {
                let _ = self
                    .conn
                    .execute("DELETE FROM pages_fts WHERE rowid = ?1", params![id]);
                if let Ok(n) = self
                    .conn
                    .execute("DELETE FROM pages WHERE id = ?1", params![id])
                {
                    removed_pages += n;
                }
            }
        }

        // 4. Enforce row-count cap on `searches` (evict oldest searched_at first).
        let search_count: usize = self
            .conn
            .query_row("SELECT COUNT(*) FROM searches", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as usize;
        if search_count > max_searches {
            let excess = (search_count - max_searches) as i64;
            if let Ok(n) = self.conn.execute(
                "DELETE FROM searches WHERE id IN (
                     SELECT id FROM searches ORDER BY searched_at ASC, id ASC LIMIT ?1
                 )",
                params![excess],
            ) {
                removed_searches += n;
            }
        }

        if started_tx {
            let _ = self.conn.execute_batch("COMMIT");
        }

        if removed_pages > 0 {
            let _ = self
                .conn
                .execute("INSERT INTO pages_fts(pages_fts) VALUES('optimize')", []);
        }
        if removed_pages > 0 || removed_searches > 0 {
            let _ = self
                .conn
                .execute_batch("PRAGMA incremental_vacuum(512); PRAGMA wal_checkpoint(TRUNCATE);");
        }
        removed_pages + removed_searches
    }

    // Persistent-session snapshots (feedback ③). Keyed by bare session id —
    // session ids are process-global, so an
    // owner column would add nothing. Snapshots hold login cookies and live
    // next to fetched page content under the same 0600 db.

    fn save_session_snapshot(&self, id: &str, snapshot: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO session_snapshots (id, snapshot, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET snapshot=excluded.snapshot, updated_at=excluded.updated_at",
                params![id, snapshot, now()],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn load_session_snapshot(&self, id: &str) -> Result<Option<(String, i64)>, String> {
        self.conn
            .query_row(
                "SELECT snapshot, updated_at FROM session_snapshots WHERE id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e.to_string()),
            })
    }

    fn delete_session_snapshot(&self, id: &str) -> Result<bool, String> {
        self.conn
            .execute("DELETE FROM session_snapshots WHERE id=?1", params![id])
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }

    fn purge_session_snapshots(&self, max_age_secs: i64) -> Result<usize, String> {
        self.conn
            .execute(
                "DELETE FROM session_snapshots WHERE updated_at < ?1",
                params![now().saturating_sub(max_age_secs)],
            )
            .map_err(|e| e.to_string())
    }

    /// Every snapshot id, most recently saved first — startup restore (#88)
    /// walks this list to bring the flushed fleet back under its own ids.
    fn list_session_snapshot_ids(&self) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM session_snapshots ORDER BY updated_at DESC LIMIT 1000")
            .map_err(|e| e.to_string())?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(ids)
    }

    fn load_session_counter_watermark(&self) -> Result<u64, String> {
        self.conn
            .query_row(
                "SELECT value FROM kv_meta WHERE key='session_counter'",
                [],
                |r| r.get::<_, String>(0),
            )
            .map(|v| v.parse::<u64>().unwrap_or(1).max(1))
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(1),
                e => Err(e.to_string()),
            })
    }

    fn bump_session_counter_watermark(&self, next: u64) -> Result<(), String> {
        let next = next.max(1) as i64;
        self.conn
            .execute(
                "INSERT INTO kv_meta (key, value) VALUES ('session_counter', CAST(?1 AS TEXT))
                 ON CONFLICT(key) DO UPDATE SET value = CAST(MAX(CAST(value AS INTEGER), ?1) AS TEXT)",
                params![next],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    // Named login identities (account.rs). Keyed (owner, name) from day one —
    // hosted multi-caller deployments keep callers' accounts separate the
    // same way the cache rows are scoped. Records hold login cookies and live
    // under the same 0600 db as the session snapshots.

    fn save_account(&self, owner: &str, name: &str, record: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO accounts (owner, name, record, updated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(owner, name) DO UPDATE SET record=excluded.record, updated_at=excluded.updated_at",
                params![owner, name, record, now()],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn load_account(&self, owner: &str, name: &str) -> Result<Option<(String, i64)>, String> {
        self.conn
            .query_row(
                "SELECT record, updated_at FROM accounts WHERE owner=?1 AND name=?2",
                params![owner, name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e.to_string()),
            })
    }

    fn delete_account(&self, owner: &str, name: &str) -> Result<bool, String> {
        self.conn
            .execute(
                "DELETE FROM accounts WHERE owner=?1 AND name=?2",
                params![owner, name],
            )
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }

    /// Atomic read-modify-write on one account record. The closure sees the
    /// stored record (a fresh `{"version":1}` skeleton when absent or
    /// unparsable) and whatever it leaves behind is saved in the same lock
    /// hold. This is the only sanctioned way to write a *field* of a record
    /// that other writers also touch: a plain load→mutate→save across three
    /// lock holds rolls back whatever a concurrent writer (the per-command
    /// cookie write-back, a persona draw, a verify teach) persisted in
    /// between. Must not call back into the store (non-reentrant lock).
    fn mutate_account_if_exists<T>(
        &self,
        owner: &str,
        name: &str,
        f: impl FnOnce(&mut serde_json::Value) -> T,
    ) -> Result<Option<T>, String> {
        let Some((text, _)) = self.load_account(owner, name)? else {
            return Ok(None);
        };
        let mut record = serde_json::from_str::<serde_json::Value>(&text)
            .unwrap_or_else(|_| serde_json::json!({"version": 1}));
        let out = f(&mut record);
        self.save_account(owner, name, &record.to_string())?;
        Ok(Some(out))
    }

    fn mutate_account<T>(
        &self,
        owner: &str,
        name: &str,
        f: impl FnOnce(&mut serde_json::Value) -> T,
    ) -> Result<T, String> {
        let stored = self
            .load_account(owner, name)?
            .map(|(text, _)| text)
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        let mut record = stored.unwrap_or_else(|| serde_json::json!({"version": 1}));
        let out = f(&mut record);
        self.save_account(owner, name, &record.to_string())?;
        Ok(out)
    }

    /// Metadata-only rows for the account listing — cookie values are
    /// credentials and never leave the store; name, domains and counts are
    /// enough to tell identities apart.
    fn list_accounts(&self, owner: &str) -> Result<Vec<crate::account::AccountSummary>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT name, record, updated_at FROM accounts WHERE owner=?1 ORDER BY name LIMIT 1000",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![owner], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (name, record, updated_at) = row.map_err(|e| e.to_string())?;
            let v: serde_json::Value =
                serde_json::from_str(&record).unwrap_or(serde_json::Value::Null);
            let cookies: Vec<String> = v["cookies"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            // Distinct registrable-looking domains from the Domain= attributes.
            let mut domains: Vec<String> = cookies
                .iter()
                .filter_map(|c| {
                    c.split(';')
                        .skip(1)
                        .filter_map(|a| a.trim().split_once('='))
                        .find(|(k, _)| k.trim().eq_ignore_ascii_case("domain"))
                })
                .map(|(_, d)| d.trim().trim_start_matches('.').to_string())
                .collect();
            domains.sort();
            domains.dedup();
            out.push(crate::account::AccountSummary {
                name,
                domains,
                cookie_count: cookies.len(),
                updated_at,
                verify_url: v["verify"]["url"].as_str().map(str::to_string),
                verify_predicate: v["verify"]["predicate"].as_str().map(str::to_string),
                verify_last: v["verify"]["last_result"]
                    .as_object()
                    .cloned()
                    .map(serde_json::Value::Object),
                persona_ua: v["persona"]["user_agent"].as_str().map(str::to_string),
            });
        }
        Ok(out)
    }

    fn shrink_memory(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "PRAGMA incremental_vacuum(256); PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory;",
            )
            .map_err(|e| e.to_string())
    }
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Public API over the process-global store
// ---------------------------------------------------------------------------

fn with_store<T>(f: impl FnOnce(&Store) -> Result<T, String>) -> Result<T, String> {
    let cell = STORE.get_or_init(|| {
        Mutex::new(if enabled() {
            match Store::open(&db_path()) {
                Ok(s) => {
                    tracing::info!("local store open at {}", db_path().display());
                    Some(s)
                }
                Err(e) => {
                    tracing::warn!("local store disabled, open failed: {e}");
                    None
                }
            }
        } else {
            None
        })
    });
    let guard = cell.lock().map_err(|_| "store mutex poisoned")?;
    match guard.as_ref() {
        Some(s) => f(s),
        None => Err("local store disabled".into()),
    }
}

/// Record a successful page fetch and return the drift receipt
/// `(content_hash, changed_since_prev)` for stamping onto the response.
/// Best-effort: failures are logged, never propagated — caching must not
/// break the fetch that produced the data.
pub fn record_fetch(owner: &str, resp: &crate::FetchResponse) -> Option<(String, Option<bool>)> {
    with_store(|st| {
        let receipt = st.record_fetch(
            &norm_owner(owner),
            &resp.url,
            resp.title.as_deref().unwrap_or(""),
            &resp.content,
            resp.tier.unwrap_or(""),
            resp.truncated,
        );
        st.purge_expired();
        Ok(receipt)
    })
    .ok()
}

/// Record a successful search (whole result set). Best-effort, same policy.
pub fn record_search(owner: &str, query: &str, categories: &str, resp: &crate::SearchResponse) {
    let results = serde_json::to_string(&resp.results).unwrap_or_else(|_| "[]".into());
    let _ = with_store(|st| {
        st.record_search(
            &norm_owner(owner),
            query,
            categories,
            &results,
            resp.results.len(),
        );
        st.purge_expired();
        Ok(())
    });
}

/// Section locator for search hits (see the store method). `None` when the
/// store is off or the page isn't cached.
pub fn section_for_hit(url: &str, terms: &[&str]) -> Option<String> {
    with_store(|st| Ok(st.section_for_hit(&norm_owner(REST_OWNER), url, terms)))
        .ok()
        .flatten()
}

/// Read a stored search back (TTL-valid rows only). `None` when the store
/// is disabled or nothing fresh exists. Raw JSON rides along; the caller
/// re-truncates to its own max_results.
pub fn lookup_search(owner: &str, query: &str, categories: &str) -> Option<(String, i64)> {
    with_store(|st| Ok(st.lookup_search(&norm_owner(owner), query, categories)))
        .ok()
        .flatten()
}

/// Best-effort snapshot persistence — a failed write degrades the session to
/// in-memory-only, never breaks the command that produced the state.
pub fn save_session_snapshot(id: &str, snapshot: &str) -> Result<(), String> {
    with_store(|st| st.save_session_snapshot(id, snapshot))
}

/// `None` when the store is disabled, the id has no snapshot, or the read
/// failed (a revive then behaves as if the session never existed).
pub fn load_session_snapshot(id: &str) -> Option<(String, i64)> {
    with_store(|st| st.load_session_snapshot(id)).ok().flatten()
}

pub fn delete_session_snapshot(id: &str) -> bool {
    with_store(|st| st.delete_session_snapshot(id)).unwrap_or(false)
}

pub fn purge_session_snapshots(max_age_secs: i64) {
    if let Err(e) = with_store(|st| st.purge_session_snapshots(max_age_secs)) {
        tracing::debug!("store: purge_session_snapshots failed: {e}");
    }
}

/// Snapshot ids, most recently saved first; empty when the store is
/// disabled (startup restore then revives nothing, the pre-#88 behavior).
pub fn list_session_snapshot_ids() -> Vec<String> {
    with_store(|st| st.list_session_snapshot_ids()).unwrap_or_default()
}

/// Highest next-session-number watermark persisted across restarts (defaults to 1).
pub fn load_session_counter_watermark() -> u64 {
    with_store(|st| st.load_session_counter_watermark()).unwrap_or(1)
}

/// Monotonically raise the persisted next-session-number watermark so restarts
/// never recycle or renumber `s_<N>` IDs.
pub fn bump_session_counter_watermark(next: u64) {
    if let Err(e) = with_store(|st| st.bump_session_counter_watermark(next)) {
        tracing::warn!("store: bump_session_counter_watermark({next}) failed: {e}");
    }
}

// ---------------------------------------------------------------------------
// Accounts (named login identities — see account.rs)
// ---------------------------------------------------------------------------

/// Whole-record account loads for readers. Writers go through
/// [`mutate_account`] — there is deliberately no public whole-record save:
/// three writers doing load→mutate→save across separate lock holds was the
/// lost-update race (verify stomping cookie write-backs) this API closed.
pub fn load_account(owner: &str, name: &str) -> Option<(String, i64)> {
    with_store(|st| st.load_account(&norm_owner(owner), name))
        .ok()
        .flatten()
}

pub fn delete_account(owner: &str, name: &str) -> bool {
    with_store(|st| st.delete_account(&norm_owner(owner), name)).unwrap_or(false)
}

/// Atomic account-record mutation — see [`Store::mutate_account`]. Field
/// writers (persona draw, verify teach) go through this so they cannot roll
/// back cookies persisted by the per-command account write-back.
pub fn mutate_account<T>(
    owner: &str,
    name: &str,
    f: impl FnOnce(&mut serde_json::Value) -> T,
) -> Result<T, String> {
    with_store(|st| st.mutate_account(&norm_owner(owner), name, f))
}

/// Like [`mutate_account`], but never resurrects an account row that was
/// deleted while background session write-back RPCs were in flight.
pub fn mutate_account_if_exists<T>(
    owner: &str,
    name: &str,
    f: impl FnOnce(&mut serde_json::Value) -> T,
) -> Result<Option<T>, String> {
    with_store(|st| st.mutate_account_if_exists(&norm_owner(owner), name, f))
}

pub fn list_accounts(owner: &str) -> Vec<crate::account::AccountSummary> {
    with_store(|st| st.list_accounts(&norm_owner(owner))).unwrap_or_default()
}

/// Ask SQLite to release non-essential page-cache memory back to the C
/// allocator. No-op when the global store has not been initialized or is
/// disabled (`DITING_STORE=0`).
pub fn shrink_memory() {
    let Some(cell) = STORE.get() else {
        return;
    };
    if let Ok(guard) = cell.lock() {
        if let Some(store) = guard.as_ref() {
            let _ = store.shrink_memory();
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cache_shrink_tests {
    use super::*;

    #[test]
    fn store_sets_2m_cache_size_and_shrink_memory_succeeds() {
        let store = Store::open(std::path::Path::new(":memory:")).expect("open in-memory store");
        let cache_size: i64 = store
            .conn
            .query_row("PRAGMA cache_size", [], |r| r.get(0))
            .expect("query PRAGMA cache_size");
        assert_eq!(cache_size, -2048);

        store.record_fetch(
            "t",
            "https://example.test/a",
            "t",
            "hello world",
            "http",
            false,
        );
        store
            .shrink_memory()
            .expect("PRAGMA shrink_memory succeeds on open store");
        shrink_memory();
    }
}
