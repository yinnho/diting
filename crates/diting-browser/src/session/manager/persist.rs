//! Login-state persistence — the capture/revive half of `SessionManager`,
//! split from manager.rs (batch 220) to keep the command-loop file under
//! the layering audit's god-file cap. Capture writes a live session's
//! cookies + storage back to the session-snapshot store or the account
//! record after every successful command; revive brings a persistent
//! session back from its snapshot after idle eviction or a restart.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::oneshot;

use super::super::commands::{LoginSnapshotData, SessionCommand};
use super::super::state::{
    DormantSession, PER_SESSION_FLUSH_BUDGET, SESSION_TIMEOUT, SHUTDOWN_FLUSH_BUDGET,
    SNAPSHOT_MAX_AGE_SECS, SessionError,
};
use super::SessionManager;

const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;
const MAX_DORMANT_SESSIONS: usize = 256;
/// Minimum interval between crash-recovery snapshots for non-persistent live
/// sessions. First working command snapshots immediately so a `kill -9` or
/// upgrade crash never drops a fresh login, while tight eval loops pay zero
/// extra snapshot RPCs inside the debounce window.
const NON_PERSISTENT_SNAPSHOT_DEBOUNCE: Duration = Duration::from_secs(5);

fn snapshot_age_valid(saved_at: i64) -> bool {
    let age = (crate::now_secs() as i64).saturating_sub(saved_at);
    (-300..=SNAPSHOT_MAX_AGE_SECS).contains(&age)
}

/// Build the persisted JSON envelope from an atomic [`LoginSnapshotData`].
/// Includes both `cookies` (legacy Set-Cookie lines for backwards compatibility
/// and account domain summaries) and `cookies_v2` (lossless `CookieInfo`
/// preserving `host_only`, `__Host-*`, `expires_f64`, and all flags).
fn build_login_state_value(
    data: &LoginSnapshotData,
    use_proxy: bool,
    strict_direct: bool,
    keepalive: bool,
    ttl: u64,
    persistent: Option<bool>,
) -> Value {
    let mut state = serde_json::json!({
        "version": 1,
        "url": if data.url.is_empty() { "about:blank" } else { data.url.as_str() },
        "cookies": data.cookies,
        "cookies_v2": data.cookies_v2,
        "local_storage": data.local_storage,
        "session_storage": data.session_storage,
        "viewport": data.viewport.map(|(w, h, mobile)| serde_json::json!(
            {"width": w as u32, "height": h as u32, "mobile": mobile}
        )).unwrap_or(Value::Null),
        "dialog": {
            "policy": data.dialog_policy,
            "prompt_text": data.dialog_prompt_text,
        },
        "use_proxy": use_proxy,
        "strict_direct": strict_direct,
        "keepalive": keepalive,
        "ttl_secs": ttl,
    });
    if let Some(p) = persistent {
        state["persistent"] = serde_json::json!(p);
    }
    state
}

/// Prune the largest entries across BOTH `local_storage` and `session_storage`
/// jointly (largest value first, preferring `local_storage` on ties) until
/// `state` fits within `max_bytes`. Ranking both stores together guarantees a
/// multi-MB blob in `session_storage` is dropped before tiny auth keys in
/// `local_storage` are ever evicted.
/// Returns `(ls_pruned, ls_kept, ss_pruned, ss_kept, final_serialized)`.
fn prune_web_storage_largest_first(
    state: &mut Value,
    mut serialized: String,
    max_bytes: usize,
) -> (usize, usize, usize, usize, String) {
    let mut ranked: Vec<(usize, bool, String)> = Vec::new();
    for (field, is_local) in [("local_storage", true), ("session_storage", false)] {
        if let Some(map) = state.get(field).and_then(Value::as_object) {
            for (k, v) in map {
                let v_len = v.as_str().map_or_else(|| v.to_string().len(), str::len);
                // Conservative JSON entry footprint (`"k":"v",`) so multi-key
                // pruning finishes in 1-2 re-serializations.
                ranked.push((
                    k.len().saturating_add(v_len).saturating_add(6),
                    is_local,
                    k.clone(),
                ));
            }
        }
    }
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut ls_pruned = 0usize;
    let mut ss_pruned = 0usize;
    let mut idx = 0usize;
    while serialized.len() > max_bytes && idx < ranked.len() {
        let mut excess = serialized.len() - max_bytes;
        while idx < ranked.len() && excess > 0 {
            let (approx, is_local, ref key) = ranked[idx];
            let field = if is_local {
                "local_storage"
            } else {
                "session_storage"
            };
            if let Some(map) = state.get_mut(field).and_then(Value::as_object_mut)
                && map.remove(key).is_some()
            {
                if is_local {
                    ls_pruned += 1;
                } else {
                    ss_pruned += 1;
                }
            }
            idx += 1;
            excess = excess.saturating_sub(approx);
        }
        serialized = state.to_string();
    }
    let ls_kept = state
        .get("local_storage")
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len);
    let ss_kept = state
        .get("session_storage")
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len);
    (ls_pruned, ls_kept, ss_pruned, ss_kept, serialized)
}

/// Enforce [`MAX_SNAPSHOT_BYTES`] without silently losing freshly rotated login
/// cookies or small auth tokens in web storage: when a merchant SPA's oversized
/// cache blobs (e.g. multi-MB TCC/schema payloads in `localStorage` or
/// `sessionStorage`) push the record past 4 MiB, prune the largest storage keys
/// first across both stores so cookies and small auth/session keys survive.
fn bound_login_state_value(session_id: &str, mut state: Value) -> Option<(Value, String)> {
    let serialized = state.to_string();
    if serialized.len() <= MAX_SNAPSHOT_BYTES {
        return Some((state, serialized));
    }
    let orig_len = serialized.len();
    let (ls_pruned, ls_kept, ss_pruned, ss_kept, trimmed) =
        prune_web_storage_largest_first(&mut state, serialized, MAX_SNAPSHOT_BYTES);
    if trimmed.len() <= MAX_SNAPSHOT_BYTES {
        tracing::warn!(
            session = session_id,
            orig_bytes = orig_len,
            trimmed_bytes = trimmed.len(),
            ls_pruned,
            ls_kept,
            ss_pruned,
            ss_kept,
            "login-state snapshot exceeded {MAX_SNAPSHOT_BYTES}B; pruned oversized web storage entries while preserving cookies and small keys"
        );
        return Some((state, trimmed));
    }
    tracing::warn!(
        session = session_id,
        bytes = trimmed.len(),
        "skipping oversized login-state snapshot (> {MAX_SNAPSHOT_BYTES} bytes even after pruning web storage)"
    );
    None
}

impl SessionManager {
    /// Read the full login state back from the live session and hand it to
    /// the snapshot store. Best-effort: any read failure just skips the
    /// save (the next successful command retries).
    pub(super) async fn capture_snapshot(&mut self, session_id: &str) {
        let Some(state) = self.read_login_state(session_id).await else {
            return;
        };
        let persistent = self.sessions.get(session_id).map(|s| s.persistent);
        let mut state = state;
        if let Some(p) = persistent {
            state["persistent"] = serde_json::json!(p);
        }
        let Some((_, serialized)) = bound_login_state_value(session_id, state) else {
            return;
        };
        if let Some(s) = self.sessions.get_mut(session_id) {
            s.last_snapshot_at = Some(std::time::Instant::now());
        }
        let snapshots = self.snapshots.clone();
        let sid = session_id.to_string();
        if let Err(e) = tokio::task::spawn_blocking(move || {
            snapshots.save(&sid, &serialized);
        })
        .await
        {
            tracing::warn!(session = session_id, "snapshot save task failed: {e}");
        }
    }

    /// Same read, but into the account store — the write-back target for
    /// account sessions. The learned verify spec and drawn persona from the
    /// previous record survive the refresh (a state write-back must not
    /// erase what account_verify taught or re-draw the identity's device).
    /// The preserve-merge runs inside the store's lock (mutate_account), so
    /// a persona draw or verify teach landing mid-read cannot be clobbered
    /// by this save — the plain load→merge→save it replaced had that gap.
    pub(super) async fn capture_account(&mut self, owner: &str, name: &str, session_id: &str) {
        let Some(record) = self.read_login_state(session_id).await else {
            return;
        };
        let Some((mut record, _)) = bound_login_state_value(session_id, record) else {
            return;
        };
        let owner_s = owner.to_string();
        let name_s = name.to_string();
        let res = tokio::task::spawn_blocking(move || {
            crate::store::mutate_account_if_exists(&owner_s, &name_s, |rec| {
                if rec.get("verify").is_some_and(|v| v.is_object()) {
                    record["verify"] = rec["verify"].clone();
                }
                if rec.get("persona").is_some_and(|v| v.is_object()) {
                    record["persona"] = rec["persona"].clone();
                }
                *rec = record;
            })
        })
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!("account save failed for {name}: {e}"),
            Err(e) => tracing::debug!("account save task failed for {name}: {e}"),
        }
    }

    /// The login-state read shared by both persistence paths: cookies (legacy +
    /// lossless `cookies_v2`), web storage, dialog policy and viewport pin,
    /// plus the session's proxy/keepalive/ttl flags — captured atomically in
    /// one native actor round-trip. None when the read failed.
    async fn read_login_state(&self, session_id: &str) -> Option<Value> {
        let (use_proxy, strict_direct, keepalive, ttl) = match self.sessions.get(session_id) {
            Some(s) => (
                s.use_proxy,
                s.strict_direct,
                s.keepalive,
                s.timeout.as_secs(),
            ),
            None => return None,
        };
        let data = self
            .raw_send(session_id, |reply| SessionCommand::LoginSnapshot { reply })
            .await
            .and_then(Result::ok)?;
        Some(build_login_state_value(
            &data,
            use_proxy,
            strict_direct,
            keepalive,
            ttl,
            None,
        ))
    }

    /// Bring a snapshotted session back under the same id: false when there
    /// is no live snapshot (stale ones are dropped on sight).
    pub(super) fn revive_session(&mut self, session_id: &str) -> bool {
        let loaded = self.snapshots.load(session_id);
        let (revived, stale) = self.revive_session_from_loaded(session_id, loaded);
        if stale {
            self.snapshots.delete(session_id);
        }
        revived
    }

    /// Parse a pre-loaded snapshot and spawn the revived session without
    /// performing any synchronous SQLite I/O. Returns `(revived, should_delete_stale)`.
    pub(super) fn revive_session_from_loaded(
        &mut self,
        session_id: &str,
        loaded: Option<(String, i64)>,
    ) -> (bool, bool) {
        let Some((text, saved_at)) = loaded else {
            return (false, false);
        };
        if text.len() > MAX_SNAPSHOT_BYTES || !snapshot_age_valid(saved_at) {
            return (false, true);
        }
        let Ok(snap) = serde_json::from_str::<Value>(&text) else {
            return (false, true);
        };
        if snap["version"].as_u64() != Some(1) {
            return (false, true);
        }
        let cookies: Vec<String> = snap["cookies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let cookies_v2: Vec<diting::diting_net::cookies::CookieInfo> = snap
            .get("cookies_v2")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let ls = snap["local_storage"].clone();
        let ss = snap["session_storage"].clone();
        let injected = if ls.as_object().is_none_or(|m| m.is_empty())
            && ss.as_object().is_none_or(|m| m.is_empty())
        {
            None
        } else {
            // Same origin gate as the clone path (issue #141): replay only
            // onto the site the snapshot was taken from.
            let mut blob = serde_json::json!({ "local_storage": ls, "session_storage": ss });
            if let Some(o) =
                crate::account::url_origin(snap["url"].as_str().unwrap_or("about:blank"))
            {
                blob["origin"] = Value::String(o);
            }
            Some(blob)
        };
        let pin = snap["viewport"].as_object().map(|v| {
            (
                v.get("width").and_then(Value::as_u64).map(|w| w as u32),
                v.get("height").and_then(Value::as_u64).map(|h| h as u32),
                v.get("mobile").and_then(Value::as_bool).unwrap_or(false),
            )
        });
        let dialog = snap["dialog"].as_object();
        let accept = dialog.and_then(|d| d.get("policy")).and_then(Value::as_str) == Some("accept");
        let prompt_text = dialog
            .and_then(|d| d.get("prompt_text"))
            .and_then(Value::as_str)
            .map(str::to_string);

        if !self.spawn_session(
            session_id,
            snap["url"].as_str(),
            snap["use_proxy"].as_bool().unwrap_or(false),
            snap["strict_direct"].as_bool().unwrap_or(false),
            cookies,
            cookies_v2,
            injected,
            snap["ttl_secs"].as_u64(),
            crate::runtime_pool::SessionOverrides {
                viewport: pin,
                ..Default::default()
            },
            snap["keepalive"].as_bool().unwrap_or(false),
            // #88: a shutdown flush may snapshot a non-persistent session —
            // revive it as what it was, not immortal. Absent key = a
            // per-command snapshot (all persistent, the pre-#88 writers).
            snap["persistent"].as_bool().unwrap_or(true),
            // Snapshots are never from account sessions (they write to the
            // account store instead), so a revived session is anonymous.
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ) {
            return (false, false);
        }

        // Non-default dialog policy rides along (enqueue-ahead, same as the
        // viewport pin inside spawn_session).
        if (accept || prompt_text.is_some())
            && let Some(s) = self.sessions.get(session_id)
        {
            let (tx, _rx) = oneshot::channel();
            let _ = s.cmd_tx.try_send(SessionCommand::Dialog {
                action: if accept { "accept" } else { "dismiss" }.to_string(),
                prompt_text,
                reply: tx,
            });
        }
        tracing::info!(session = session_id, "session revived from snapshot");
        (true, false)
    }

    /// #88, shutdown half: an upgrade must not cost live sessions. Every
    /// live session — persistent or not — is persisted CONCURRENTLY before the
    /// process exits so healthy sessions flush within milliseconds even if one
    /// sibling session is stuck mid-navigation and a supervisor kills the
    /// process after 5–10s. Account sessions get one final account-store
    /// write-back; anonymous ones a snapshot under their id. Bounded per
    /// session and overall. Returns how many sessions were persisted.
    pub(crate) async fn flush_for_shutdown(&mut self) -> usize {
        use futures_util::stream::{FuturesUnordered, StreamExt as _};

        // #65: with the store off or ephemeral (`:memory:` discarded at exit),
        // every capture is a no-op write — skip spending per-session shutdown
        // budgets flushing into memory that vanishes on process exit.
        if !crate::store::is_enabled() || diting::env_knobs::ephemeral() {
            return 0;
        }
        self.evict_expired();
        let snapshots = self.snapshots.clone();
        let tasks: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, s)| !s.cdp_context)
            .map(|(id, s)| {
                (
                    id.clone(),
                    s.account.clone(),
                    s.persistent,
                    s.cmd_tx.clone(),
                    s.thread,
                    s.use_proxy,
                    s.strict_direct,
                    s.keepalive,
                    s.timeout.as_secs(),
                    Arc::clone(&s.nav_frame),
                )
            })
            .collect();
        let total = tasks.len();
        let mut futs = FuturesUnordered::new();
        for (
            id,
            account,
            persistent,
            cmd_tx,
            thread,
            use_proxy,
            strict_direct,
            keepalive,
            ttl,
            nav_frame,
        ) in tasks
        {
            let snapshots = snapshots.clone();
            futs.push(async move {
                let res = tokio::time::timeout(
                    PER_SESSION_FLUSH_BUDGET,
                    raw_send_detached(&id, &cmd_tx, thread, Some(&nav_frame), |reply| {
                        SessionCommand::LoginSnapshot { reply }
                    }),
                )
                .await;
                let data = match res {
                    Ok(Some(Ok(d))) => d,
                    Ok(_) => return (id, false),
                    Err(_elapsed) => {
                        tracing::warn!(
                            session = %id,
                            "shutdown flush timed out — keeping the last per-command snapshot"
                        );
                        return (id, false);
                    }
                };
                let state = build_login_state_value(
                    &data,
                    use_proxy,
                    strict_direct,
                    keepalive,
                    ttl,
                    account.is_none().then_some(persistent),
                );
                let Some((mut state, serialized)) = bound_login_state_value(&id, state) else {
                    return (id, false);
                };
                match account {
                    Some((owner, name)) => {
                        let _ = tokio::task::spawn_blocking(move || {
                            if let Err(e) =
                                crate::store::mutate_account_if_exists(&owner, &name, |rec| {
                                    if rec.get("verify").is_some_and(|v| v.is_object()) {
                                        state["verify"] = rec["verify"].clone();
                                    }
                                    if rec.get("persona").is_some_and(|v| v.is_object()) {
                                        state["persona"] = rec["persona"].clone();
                                    }
                                    *rec = state;
                                })
                            {
                                tracing::debug!("account shutdown save failed for {name}: {e}");
                            }
                        })
                        .await;
                    }
                    None => {
                        let sid = id.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            snapshots.save(&sid, &serialized);
                        })
                        .await;
                    }
                }
                (id, true)
            });
        }

        let deadline = tokio::time::Instant::now() + SHUTDOWN_FLUSH_BUDGET;
        let mut flushed = 0usize;
        loop {
            match tokio::time::timeout_at(deadline, futs.next()).await {
                Ok(Some((id, ok))) => {
                    if ok {
                        flushed += 1;
                        if let Some(s) = self.sessions.get_mut(&id) {
                            s.last_snapshot_at = Some(std::time::Instant::now());
                        }
                    }
                }
                Ok(None) => break,
                Err(_elapsed) => {
                    tracing::warn!(
                        flushed,
                        total,
                        "shutdown flush budget spent — remaining sessions keep their last snapshot"
                    );
                    break;
                }
            }
        }
        flushed
    }

    /// #88, startup half: the fleet the previous process flushed at shutdown
    /// comes back under its own ids — the first session_list after a binary
    /// swap shows the sessions the operator left running, login state
    /// intact. Stale snapshots age out inside revival instead of coming
    /// back. Returns how many sessions were registered.
    ///
    /// Since hosted-incident 10-14 the registration is a DORMANT SHELL, not
    /// a live revive: the old eager restore re-navigated every leftover
    /// keepalive/persistent SPA on every boot, and one heavy page per boot
    /// was enough to wedge the fresh process (8129 / #224 class — a public
    /// host OOM-looped on it). The shell lists the id with its snapshot URL
    /// and keeps the idle clock; no thread, no page JS. The first working
    /// command (navigate/eval/click/...) promotes it through the normal
    /// [`Self::revive_session`] path — which is exactly what the old boot
    /// path did, just deferred from "always at boot" to "when asked".
    ///
    /// Gated by [`eager_restore_mode`] (`DITING_RESTORE_SESSIONS`):
    /// parallel dogfood ports sharing `~/.diting/cache.db` otherwise
    /// register every leftover shell in the fresh process. Prefer
    /// per-instance `DITING_STORE_PATH` or
    /// `DITING_COOKIE_STORE_DIR` isolation; use the env when the store
    /// must stay shared. Lazy revive-on-first-touch is unchanged.
    pub(crate) fn restore_all(&mut self) -> usize {
        // Always sync the monotonic ID counter past surviving snapshots +
        // persisted watermark, even when eager restore is disabled.
        self.sync_counter_from_store();
        match eager_restore_mode() {
            EagerRestoreMode::Off => {
                tracing::info!(
                    "eager session restore disabled (DITING_RESTORE_SESSIONS=0) —                      snapshots stay on disk for lazy revive-on-touch;                      isolate with DITING_STORE_PATH / DITING_COOKIE_STORE_DIR                      when running parallel serves"
                );
                0
            }
            mode => {
                let ids = self.snapshots.ids();
                let mut restored = 0usize;
                let mut skipped_keepalive = 0usize;
                for id in ids {
                    if self.dormant.len() >= MAX_DORMANT_SESSIONS {
                        break;
                    }
                    if mode == EagerRestoreMode::SkipKeepalive {
                        let is_keepalive = self
                            .snapshots
                            .load(&id)
                            .and_then(|(text, _)| serde_json::from_str::<Value>(&text).ok())
                            .and_then(|v| v.get("keepalive").and_then(Value::as_bool))
                            .unwrap_or(false);
                        if is_keepalive {
                            skipped_keepalive += 1;
                            tracing::info!(
                                session = %id,
                                "skipping eager restore of keepalive snapshot                                  (DITING_RESTORE_SESSIONS=skip-keepalive) —                                  still revivable on first touch"
                            );
                            continue;
                        }
                    }
                    if self.register_dormant(&id) {
                        restored += 1;
                    }
                }
                if skipped_keepalive > 0 {
                    tracing::info!(
                        restored,
                        skipped_keepalive,
                        "eager restore finished (keepalive snapshots deferred)"
                    );
                }
                restored
            }
        }
    }

    /// Register one snapshot as a dormant shell (no thread, no page JS).
    /// False — with the snapshot dropped — for stale or unreadable entries,
    /// same hygiene as [`Self::revive_session`].
    fn register_dormant(&mut self, session_id: &str) -> bool {
        let Some((text, saved_at)) = self.snapshots.load(session_id) else {
            return false;
        };
        if text.len() > MAX_SNAPSHOT_BYTES || !snapshot_age_valid(saved_at) {
            self.snapshots.delete(session_id);
            return false;
        }
        let Ok(snap) = serde_json::from_str::<Value>(&text) else {
            self.snapshots.delete(session_id);
            return false;
        };
        if snap["version"].as_u64() != Some(1) {
            self.snapshots.delete(session_id);
            return false;
        }
        let ttl = snap["ttl_secs"].as_u64();
        self.dormant.insert(
            session_id.to_string(),
            DormantSession {
                url: snap["url"].as_str().map(str::to_string),
                keepalive: snap["keepalive"].as_bool().unwrap_or(false),
                persistent: snap["persistent"].as_bool().unwrap_or(true),
                timeout: Duration::from_secs(
                    ttl.unwrap_or(SESSION_TIMEOUT.as_secs()).clamp(60, 3600),
                ),
                last_active: std::time::Instant::now(),
                account: None,
                use_proxy: snap["use_proxy"].as_bool().unwrap_or(false),
                strict_direct: snap["strict_direct"].as_bool().unwrap_or(false),
                zombie_revives: 0,
            },
        );
        tracing::info!(
            session = session_id,
            "dormant shell registered from snapshot (no page JS until a working command)"
        );
        true
    }

    /// Evict a zombie session while keeping an in-memory dormant recovery shell
    /// for authenticated account sessions (which intentionally do not write
    /// per-session SQLite snapshots) so the next working command revives the
    /// same `session_id` on a fresh dedicated worker instead of silently
    /// disappearing with 404.
    ///
    /// Lands the recovery shell on `about:blank` (`url: None`) and caps
    /// consecutive zombie revivals at `MAX_ZOMBIE_ACCOUNT_REVIVES` so a
    /// poisoned URL cannot trigger an unbounded 32 MiB OS-thread / V8-isolate
    /// leak loop.
    /// Snapshot a live account-backed session's metadata into a dormant recovery
    /// shell so persistent/zombie evictions never 404 even though account
    /// sessions omit per-session SQLite snapshots.
    ///
    /// When `bump_zombie` is true:
    /// - Caps consecutive zombie revivals at `MAX_ZOMBIE_ACCOUNT_REVIVES` (3).
    /// - On the 1st zombie (`zombie_revives == 0`), preserves `live_url` for
    ///   non-navigation revives while `Navigate`/`SetContent` (`skip_start_url`)
    ///   still bypasses it completely.
    /// - On repeated consecutive zombies (`zombie_revives >= 1`), drops `url`
    ///   to `None` (`about:blank`, keeping cookie jar + storage partition) so a
    ///   poisoned URL can never trigger an unbounded thread/isolate leak loop.
    pub(super) fn build_account_shell_from_live(
        &self,
        session_id: &str,
        bump_zombie: bool,
    ) -> Option<DormantSession> {
        const MAX_ZOMBIE_ACCOUNT_REVIVES: u8 = 3;
        let s = self.sessions.get(session_id)?;
        let (owner, name) = s.account.as_ref()?;
        if bump_zombie && s.zombie_revives >= MAX_ZOMBIE_ACCOUNT_REVIVES {
            return None;
        }
        let url = if bump_zombie && s.zombie_revives >= 1 {
            None
        } else {
            let live = s.nav_frame.live_url();
            (!live.is_empty() && live != "about:blank").then_some(live)
        };
        Some(DormantSession {
            url,
            keepalive: s.keepalive,
            persistent: s.persistent,
            timeout: s.timeout,
            last_active: std::time::Instant::now(),
            account: Some((owner.clone(), name.clone())),
            use_proxy: s.use_proxy,
            strict_direct: s.strict_direct,
            zombie_revives: if bump_zombie {
                s.zombie_revives.saturating_add(1)
            } else {
                s.zombie_revives
            },
        })
    }

    pub(super) fn evict_zombie_and_preserve_account(&mut self, session_id: &str) -> bool {
        let Some(s) = self.sessions.get(session_id) else {
            return false;
        };
        if !diting::diting_js::runtime::is_zombie_realm(s.thread, s.nav_frame.realm_id()) {
            return false;
        }
        let worker_id = s.worker_id;
        let account_shell = self.build_account_shell_from_live(session_id, true);
        crate::runtime_pool::quarantine_session_for_dedicated_worker(session_id);
        if account_shell.is_some() {
            tracing::warn!(
                worker = %format!("diting-iso-w{worker_id}"),
                "session {session_id}: zombie realm (terminate swallowed) — dropped (account recovery shell kept)"
            );
        } else {
            tracing::warn!(
                worker = %format!("diting-iso-w{worker_id}"),
                "session {session_id}: zombie realm (terminate swallowed) — dropped"
            );
        }
        self.close_inner(session_id, false);
        if let Some(shell) = account_shell {
            self.insert_dormant_bounded(session_id.to_string(), shell);
        }
        true
    }

    pub(super) fn insert_dormant_bounded(&mut self, session_id: String, shell: DormantSession) {
        if !self.dormant.contains_key(&session_id)
            && self.dormant.len() >= MAX_DORMANT_SESSIONS
            && let Some(oldest_id) = self
                .dormant
                .iter()
                .min_by_key(|(_, d)| d.last_active)
                .map(|(id, _)| id.clone())
        {
            self.dormant.remove(&oldest_id);
        }
        self.dormant.insert(session_id, shell);
    }

    /// Post-`ThreadDied` cleanup after `await_reply_for_realm` gave up: drops
    /// culprit realms immediately (keeping an account recovery shell when
    /// authenticated), and for persistent innocent siblings stuck behind a
    /// wedged sibling past `SIBLING_ZOMBIE_GRACE` drops their stale handle
    /// (preserving the snapshot or account shell) so the next request
    /// auto-revives on a healthy worker.
    pub(super) fn evict_after_thread_died_inner(&mut self, session_id: &str) -> bool {
        if self.evict_zombie_and_preserve_account(session_id) {
            return true;
        }
        let persistent_collateral = self.sessions.get(session_id).is_some_and(|s| {
            s.persistent && diting::diting_js::runtime::is_zombie_thread(s.thread)
        });
        if persistent_collateral {
            tracing::warn!(
                "session {session_id}: sibling wedged shared worker past grace — detaching persistent handle for clean revive"
            );
            let account_shell = self.build_account_shell_from_live(session_id, false);
            self.close_inner(session_id, false);
            if let Some(shell) = account_shell {
                self.insert_dormant_bounded(session_id.to_string(), shell);
            }
            return true;
        }
        false
    }

    /// Promote an account-backed dormant recovery shell onto a fresh dedicated
    /// worker using the account store's live cookie jar and storage partition.
    pub(super) fn revive_dormant_account(
        &mut self,
        session_id: &str,
        skip_start_url: bool,
    ) -> bool {
        let Some((owner, name)) = self.dormant.get(session_id).and_then(|d| d.account.clone())
        else {
            return false;
        };
        // Never revive a recovery shell after the underlying account was deleted.
        if crate::store::load_account(&owner, &name).is_none() {
            self.dormant.remove(session_id);
            return false;
        }
        let Some(d) = self.dormant.remove(session_id) else {
            return false;
        };
        let start_url = if skip_start_url {
            None
        } else {
            d.url.as_deref()
        };
        let ok = self.spawn_session(
            session_id,
            start_url,
            d.use_proxy,
            d.strict_direct,
            Vec::new(),
            Vec::new(),
            None,
            Some(d.timeout.as_secs()),
            crate::runtime_pool::SessionOverrides::default(),
            d.keepalive,
            d.persistent,
            d.account.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
        );
        if ok {
            if let Some(s) = self.sessions.get_mut(session_id) {
                s.zombie_revives = if skip_start_url { 0 } else { d.zombie_revives };
            }
            true
        } else {
            // Preserve the dormant shell on transient worker-spawn failure.
            self.insert_dormant_bounded(session_id.to_string(), d);
            false
        }
    }
}

/// Best-effort synchronous cleanup invoked from `account::delete` to drop any
/// in-memory dormant recovery shells referencing the deleted account.
pub(crate) fn evict_dormant_for_account_best_effort(owner: &str, name: &str) {
    let norm = crate::store::norm_owner(owner);
    if let Ok(mut mgr) = super::SESSIONS.try_lock() {
        mgr.dormant.retain(|_, d| {
            !d.account
                .as_ref()
                .is_some_and(|(o, n)| crate::store::norm_owner(o) == norm && n == name)
        });
    }
}

pub(crate) use crate::config::{EagerRestoreMode, eager_restore_mode};

/// Test lock — parallel tests that flip `DITING_RESTORE_SESSIONS`
/// hold this so they do not observe each other's env writes.
#[cfg(test)]
pub(crate) static RESTORE_SESSIONS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct CloneMeta {
    use_proxy: bool,
    strict_direct: bool,
    keepalive: bool,
    persistent: bool,
    timeout: Duration,
    account: Option<(String, String)>,
}

/// Per-account async lock (weakly cached so deleted/idle accounts never leak)
/// serializing unlocked SQLite RMW writes across concurrent tabs sharing one
/// named account identity.
fn account_persist_lock(owner: &str, name: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let key = crate::account::storage_partition_for(owner, name);
    let mut map = LOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() > 64 {
        map.retain(|_, w| w.strong_count() > 0);
    }
    if let Some(lock) = map.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(key, Arc::downgrade(&lock));
    lock
}

impl SessionManager {
    /// Derive a new session carrying the source's login state: cookies,
    /// localStorage/sessionStorage, viewport pin, dialog policy, proxy and
    /// keepalive flags, remaining timeout. The source is untouched — this
    /// replaces the manual cookies→create round-trip where a hand-edited
    /// cookie string could clobber a working login (real-device feedback ⑩).
    #[cfg(test)]
    pub async fn clone_session(&mut self, session_id: &str) -> Result<Value, SessionError> {
        let data = self
            .send(session_id, |reply| SessionCommand::LoginSnapshot { reply })
            .await?;

        let meta = {
            let s = self.sessions.get(session_id).ok_or_else(|| {
                SessionError::NotFound(format!("session not found: {}", session_id))
            })?;
            CloneMeta {
                use_proxy: s.use_proxy,
                strict_direct: s.strict_direct,
                keepalive: s.keepalive,
                persistent: s.persistent,
                timeout: s.timeout,
                account: s.account.clone(),
            }
        };

        Ok(self.finish_clone_session(session_id, data, meta))
    }

    fn finish_clone_session(
        &mut self,
        session_id: &str,
        data: LoginSnapshotData,
        meta: CloneMeta,
    ) -> Value {
        let CloneMeta {
            use_proxy,
            strict_direct,
            keepalive,
            persistent,
            timeout,
            account,
        } = meta;

        let url = if data.url.is_empty() {
            "about:blank".to_string()
        } else {
            data.url
        };
        let injected = if data.local_storage.is_empty() && data.session_storage.is_empty() {
            None
        } else {
            // Gate the clone on where the storage was actually read: the
            // same pending-injection contract as record replay (issue #141).
            // An about:blank capture keeps today's unconditional behavior.
            let mut blob = serde_json::json!({
                "local_storage": data.local_storage,
                "session_storage": data.session_storage,
            });
            if let Some(o) = crate::account::url_origin(&url) {
                blob["origin"] = Value::String(o);
            }
            Some(blob)
        };
        let pin = data
            .viewport
            .map(|(w, h, mobile)| (Some(w as u32), Some(h as u32), mobile));

        let new_id = self.allocate_session_id();
        self.spawn_session(
            &new_id,
            Some(&url),
            use_proxy,
            strict_direct,
            data.cookies,
            data.cookies_v2,
            injected,
            Some(timeout.as_secs()),
            crate::runtime_pool::SessionOverrides {
                viewport: pin,
                ..Default::default()
            },
            keepalive,
            persistent,
            // The clone runs as the same identity: same account, same live
            // jar (two tabs, one profile). An anonymous source stays None.
            // Cloned: the name is echoed into the response below.
            account.clone(),
            None,
            None,
            None,
            None,
            None,
            None,
        );

        // Copy a non-default dialog policy over (fire-and-forget, same
        // enqueue-ahead pattern as the viewport pin inside create).
        let accept = data.dialog_policy == "accept";
        let prompt_text = data.dialog_prompt_text;
        if (accept || prompt_text.is_some())
            && let Some(s) = self.sessions.get(&new_id)
        {
            let (tx, _rx) = oneshot::channel();
            let _ = s.cmd_tx.try_send(SessionCommand::Dialog {
                action: if accept { "accept" } else { "dismiss" }.to_string(),
                prompt_text,
                reply: tx,
            });
        }

        let mut resp = serde_json::json!({
            "session_id": new_id,
            "cloned_from": session_id,
            "url": url,
            "viewport": data.viewport
                .map(|(w, h, mobile)| serde_json::json!({"width": w as u32, "height": h as u32, "mobile": mobile}))
                .unwrap_or(Value::Null),
        });
        if let Some((_, name)) = &account {
            resp["account"] = serde_json::json!(name);
        }
        if let Some(s) = self.expires_in_secs(resp["session_id"].as_str().unwrap_or("")) {
            resp["expires_in_secs"] = serde_json::json!(s);
        }
        resp
    }

    /// Phase 3 of the lock-free round trip ([`send_command`]): the
    /// post-success tail of [`Self::dispatch`] — an account session's login
    /// state writes back to the account store, a persistent anonymous one
    /// snapshots to its session-id slot.
    pub(super) async fn persist_after_success(&mut self, session_id: &str) {
        let plan = self.sessions.get_mut(session_id).and_then(|s| {
            if let Some(acct) = s.account.clone() {
                return Some(Ok(acct));
            }
            if s.cdp_context {
                return None;
            }
            if s.persistent
                || s.last_snapshot_at
                    .is_none_or(|t| t.elapsed() >= NON_PERSISTENT_SNAPSHOT_DEBOUNCE)
            {
                s.last_snapshot_at = Some(std::time::Instant::now());
                return Some(Err(()));
            }
            None
        });
        match plan {
            Some(Ok((owner, name))) => {
                self.capture_account(&owner, &name, session_id).await;
            }
            Some(Err(())) => {
                self.capture_snapshot(session_id).await;
            }
            None => {}
        }
    }
}

async fn raw_send_detached<T>(
    session_id: &str,
    cmd_tx: &tokio::sync::mpsc::Sender<SessionCommand>,
    thread: std::thread::ThreadId,
    nav_frame: Option<&super::super::state::NavFrameShared>,
    make_cmd: impl FnOnce(oneshot::Sender<T>) -> SessionCommand,
) -> Option<T> {
    let (reply_tx, mut reply_rx) = oneshot::channel();
    cmd_tx.try_send(make_cmd(reply_tx)).ok()?;
    super::await_reply_for_realm(session_id, thread, nav_frame, &mut reply_rx)
        .await
        .ok()
}

/// Lock-free `POST /session/:id/clone`: drops the global `SESSIONS` mutex
/// before awaiting the source session's `LoginSnapshot`, so cloning a busy
/// session never blocks unrelated `/session/*`, `/cdp`, `/webdriver`, or
/// `/status` requests.
pub(crate) async fn clone_session_unlocked(session_id: &str) -> Result<Value, SessionError> {
    let (cmd_tx, thread, nav_frame, meta) = {
        let mut mgr = super::SESSIONS.lock().await;
        let (cmd_tx, thread, nav_frame) = mgr.prepare_send(session_id, true)?;
        let s = mgr
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::NotFound(format!("session not found: {}", session_id)))?;
        let meta = CloneMeta {
            use_proxy: s.use_proxy,
            strict_direct: s.strict_direct,
            keepalive: s.keepalive,
            persistent: s.persistent,
            timeout: s.timeout,
            account: s.account.clone(),
        };
        (cmd_tx, thread, nav_frame, meta)
    };
    let (reply_tx, mut reply_rx) = oneshot::channel();
    cmd_tx
        .try_send(SessionCommand::LoginSnapshot { reply: reply_tx })
        .map_err(super::map_cmd_try_send_err)?;
    let data =
        match super::await_reply_for_realm(session_id, thread, Some(&nav_frame), &mut reply_rx)
            .await
        {
            Ok(Ok(d)) => d,
            Ok(Err(e)) => return Err(e.into()),
            Err(e) => {
                super::evict_zombie(session_id, &e).await;
                return Err(e);
            }
        };
    let mut mgr = super::SESSIONS.lock().await;
    Ok(mgr.finish_clone_session(session_id, data, meta))
}

/// Lock-free variant of [`SessionManager::persist_after_success`]: reads
/// cookies/storage/dialog/viewport from the session actor *without* holding
/// the global `SESSIONS` mutex across the RPC round-trip or SQLite write,
/// serializes captures/writes per-session (or per-account) to prevent
/// out-of-order stale overwrites, and only deletes a snapshot after an
/// explicit close (`drop_snapshot_on_close`), never after persistent idle/LRU/
/// zombie eviction.
pub(super) async fn persist_after_success_unlocked(session_id: &str) {
    let meta = {
        let mut mgr = super::SESSIONS.lock().await;
        let snapshots = mgr.snapshots.clone();
        mgr.sessions.get_mut(session_id).and_then(|s| {
            if s.account.is_none() {
                if s.cdp_context || !crate::store::is_enabled() {
                    return None;
                }
                if !s.persistent
                    && !s
                        .last_snapshot_at
                        .is_none_or(|t| t.elapsed() >= NON_PERSISTENT_SNAPSHOT_DEBOUNCE)
                {
                    return None;
                }
                s.last_snapshot_at = Some(std::time::Instant::now());
            }
            Some((
                s.account.clone(),
                s.persistent,
                s.cmd_tx.clone(),
                s.thread,
                s.use_proxy,
                s.strict_direct,
                s.keepalive,
                s.timeout.as_secs(),
                s.drop_snapshot_on_close.clone(),
                s.persist_lock.clone(),
                Arc::clone(&s.nav_frame),
                snapshots,
            ))
        })
    };
    let Some((
        account,
        persistent,
        cmd_tx,
        thread,
        use_proxy,
        strict_direct,
        keepalive,
        ttl,
        drop_snapshot_on_close,
        persist_lock,
        nav_frame,
        snapshots,
    )) = meta
    else {
        return;
    };

    // Serialize capture -> SQLite save per-session (or per-account across
    // sibling tabs) without touching the global `SESSIONS` mutex so newer
    // commands never get overwritten by an older slower snapshot.
    let ser_lock = match &account {
        Some((owner, name)) => account_persist_lock(owner, name),
        None => persist_lock,
    };
    let _ser_guard = ser_lock.lock().await;
    if drop_snapshot_on_close.load(Ordering::Acquire) {
        return;
    }

    let Some(data) = raw_send_detached(session_id, &cmd_tx, thread, Some(&nav_frame), |reply| {
        SessionCommand::LoginSnapshot { reply }
    })
    .await
    .and_then(Result::ok) else {
        return;
    };
    let state = build_login_state_value(
        &data,
        use_proxy,
        strict_direct,
        keepalive,
        ttl,
        account.is_none().then_some(persistent),
    );
    let Some((mut state, serialized)) = bound_login_state_value(session_id, state) else {
        return;
    };

    match account {
        Some((owner, name)) => {
            if drop_snapshot_on_close.load(Ordering::Acquire) {
                return;
            }
            // Run synchronous SQLite RMW off the Tokio async worker thread so
            // multi-MB account writes never stall unrelated HTTP handlers.
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(e) = crate::store::mutate_account_if_exists(&owner, &name, |rec| {
                    if rec.get("verify").is_some_and(|v| v.is_object()) {
                        state["verify"] = rec["verify"].clone();
                    }
                    if rec.get("persona").is_some_and(|v| v.is_object()) {
                        state["persona"] = rec["persona"].clone();
                    }
                    *rec = state;
                }) {
                    tracing::debug!("account save failed for {name}: {e}");
                }
            })
            .await;
        }
        None => {
            if drop_snapshot_on_close.load(Ordering::Acquire) {
                return;
            }
            let sid = session_id.to_string();
            let snapshots_save = snapshots.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || {
                snapshots_save.save(&sid, &serialized);
            })
            .await
            {
                tracing::warn!(
                    session = session_id,
                    "unlocked snapshot save task failed: {e}"
                );
            }
            // Only erase if the session was explicitly closed (or evicted
            // non-persistently) while the write was in flight — persistent
            // idle/LRU/zombie evictions leave `drop_snapshot_on_close == false`
            // so the snapshot survives for revival.
            if drop_snapshot_on_close.load(Ordering::Acquire) {
                let sid = session_id.to_string();
                if let Err(e) = tokio::task::spawn_blocking(move || {
                    snapshots.delete(&sid);
                })
                .await
                {
                    tracing::warn!(session = session_id, "snapshot delete task failed: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod restore_mode_tests {
    use super::*;

    #[test]
    fn eager_restore_mode_parses_env() {
        let _lock = RESTORE_SESSIONS_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::test_support::remove_env("DITING_RESTORE_SESSIONS");
        assert_eq!(eager_restore_mode(), EagerRestoreMode::All);
        for v in ["1", "true", "ON", "all", ""] {
            crate::test_support::set_env("DITING_RESTORE_SESSIONS", v);
            assert_eq!(eager_restore_mode(), EagerRestoreMode::All, "{v:?}");
        }
        for v in ["0", "false", "OFF", "no"] {
            crate::test_support::set_env("DITING_RESTORE_SESSIONS", v);
            assert_eq!(eager_restore_mode(), EagerRestoreMode::Off, "{v:?}");
        }
        for v in ["skip-keepalive", "non-keepalive", "NO-KEEPALIVE"] {
            crate::test_support::set_env("DITING_RESTORE_SESSIONS", v);
            assert_eq!(
                eager_restore_mode(),
                EagerRestoreMode::SkipKeepalive,
                "{v:?}"
            );
        }
        crate::test_support::remove_env("DITING_RESTORE_SESSIONS");
    }

    #[test]
    fn bound_login_state_trims_oversized_storage_and_preserves_cookies() {
        let mut ls = std::collections::HashMap::new();
        ls.insert(
            "sku_cache".to_string(),
            "x".repeat(MAX_SNAPSHOT_BYTES + 1024),
        );
        ls.insert("auth_token".to_string(), "tok-ls-keep".to_string());
        let mut ss = std::collections::HashMap::new();
        ss.insert("draft".to_string(), "y".repeat(4096));
        ss.insert("shop_id".to_string(), "doudian-88".to_string());
        let cookie = diting::diting_net::cookies::CookieInfo {
            name: "__Host-auth".to_string(),
            value: "tok-live".to_string(),
            domain: "myseller.taobao.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: "Lax".to_string(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        };
        let data = LoginSnapshotData {
            url: "https://myseller.taobao.com/home".to_string(),
            cookies: vec![cookie.to_set_cookie_line()],
            cookies_v2: vec![cookie],
            local_storage: ls,
            session_storage: ss,
            viewport: None,
            dialog_policy: "dismiss".to_string(),
            dialog_prompt_text: None,
        };
        let state = build_login_state_value(&data, false, false, true, 480, Some(true));
        let (bounded, serialized) = bound_login_state_value("s_big", state)
            .expect("oversized storage must still save cookies and small keys");
        assert!(serialized.len() <= MAX_SNAPSHOT_BYTES);
        assert!(
            bounded["local_storage"].get("sku_cache").is_none(),
            "multi-MB cache key must be pruned first"
        );
        assert_eq!(
            bounded["local_storage"]["auth_token"],
            serde_json::json!("tok-ls-keep"),
            "small localStorage auth key must survive oversized cache pruning"
        );
        assert_eq!(
            bounded["session_storage"]["shop_id"],
            serde_json::json!("doudian-88"),
            "sessionStorage must stay intact once pruning localStorage fits under cap"
        );
        assert_eq!(
            bounded["session_storage"]["draft"],
            serde_json::json!("y".repeat(4096))
        );
        assert_eq!(bounded["cookies_v2"][0]["name"], "__Host-auth");
        assert_eq!(bounded["cookies_v2"][0]["hostOnly"], true);
    }

    #[test]
    fn bound_login_state_prunes_both_stores_largest_first_and_rejects_oversized_cookies() {
        let mut ls = std::collections::HashMap::new();
        ls.insert("tcc_blob".to_string(), "a".repeat(MAX_SNAPSHOT_BYTES));
        ls.insert("uid".to_string(), "u-42".to_string());
        let mut ss = std::collections::HashMap::new();
        ss.insert("form_blob".to_string(), "b".repeat(MAX_SNAPSHOT_BYTES));
        ss.insert("csrf".to_string(), "c-99".to_string());
        let data = LoginSnapshotData {
            url: "https://fxg.jinritemai.com/ffa/g/list".to_string(),
            cookies: vec!["sid=ok; Domain=jinritemai.com; Path=/".to_string()],
            cookies_v2: Vec::new(),
            local_storage: ls,
            session_storage: ss,
            viewport: None,
            dialog_policy: "dismiss".to_string(),
            dialog_prompt_text: None,
        };
        let state = build_login_state_value(&data, false, false, true, 480, Some(true));
        let (bounded, serialized) = bound_login_state_value("s_both", state)
            .expect("pruning oversized blobs from both stores must fit under cap");
        assert!(serialized.len() <= MAX_SNAPSHOT_BYTES);
        assert!(bounded["local_storage"].get("tcc_blob").is_none());
        assert!(bounded["session_storage"].get("form_blob").is_none());
        assert_eq!(bounded["local_storage"]["uid"], serde_json::json!("u-42"));
        assert_eq!(
            bounded["session_storage"]["csrf"],
            serde_json::json!("c-99")
        );

        // If cookies alone exceed MAX_SNAPSHOT_BYTES, return None safely.
        let huge_cookies = LoginSnapshotData {
            url: "https://fxg.jinritemai.com/".to_string(),
            cookies: vec!["big=".to_string() + &"z".repeat(MAX_SNAPSHOT_BYTES + 1024)],
            cookies_v2: Vec::new(),
            local_storage: std::collections::HashMap::new(),
            session_storage: std::collections::HashMap::new(),
            viewport: None,
            dialog_policy: "dismiss".to_string(),
            dialog_prompt_text: None,
        };
        let huge_state =
            build_login_state_value(&huge_cookies, false, false, true, 480, Some(true));
        assert!(bound_login_state_value("s_huge_cookie", huge_state).is_none());
    }

    #[test]
    fn wave_r_p1_9_10_dormant_account_shell_bounded_and_visible_in_list() {
        let mut mgr = SessionManager {
            sessions: HashMap::new(),
            snapshots: super::super::super::state::SnapshotStore::Memory(std::sync::Arc::new(
                std::sync::Mutex::new(HashMap::new()),
            )),
            dormant: HashMap::new(),
        };
        for i in 0..(MAX_DORMANT_SESSIONS + 5) {
            mgr.insert_dormant_bounded(
                format!("s_d_{i}"),
                DormantSession {
                    url: None,
                    keepalive: false,
                    persistent: false,
                    timeout: Duration::from_secs(300),
                    last_active: std::time::Instant::now(),
                    account: Some(("owner1".to_string(), format!("acct_{i}"))),
                    use_proxy: false,
                    strict_direct: false,
                    zombie_revives: 1,
                },
            );
        }
        assert_eq!(
            mgr.dormant.len(),
            MAX_DORMANT_SESSIONS,
            "insert_dormant_bounded must enforce MAX_DORMANT_SESSIONS"
        );
        let listed = mgr.list();
        assert!(
            listed.iter().any(|e| e.dormant && e.account.is_some()),
            "SessionManager::list must report dormant account name instead of hardcoding None"
        );
    }
}
