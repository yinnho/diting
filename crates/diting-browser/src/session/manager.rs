//! The session actor: [`SessionManager`] owns the id -> handle map
//! (create/send/close/evict/revive) and schedules per-session actor tasks onto
//! [`pool`], which multiplexes sessions onto bounded isolate worker threads.
//! Split from the session module root (ARCHITECTURE.md P2); behavior
//! unchanged.
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::commands::{SessionCommand, SessionListEntry};
use super::state::{
    BrowserSession, DormantSession, NavFrameShared, SESSION_COUNTER, SESSION_TIMEOUT,
    SNAPSHOT_MAX_AGE_SECS, SessionError, SnapshotStore, advance_session_counter_to,
    parse_session_num,
};

// Session manager
// ---------------------------------------------------------------------------

pub struct SessionManager {
    pub(super) sessions: HashMap<String, BrowserSession>,
    pub(super) snapshots: SnapshotStore,
    /// Boot-time snapshot registrations that did NOT spawn a page
    /// (hosted-incident 10-14) — see [`DormantSession`].
    pub(super) dormant: HashMap<String, DormantSession>,
}

mod actor;
pub(crate) use actor::run_session_actor_task;
pub(crate) use actor::to_cdp_cookie;
mod close;
pub(crate) use close::close_session_and_wait;
pub(crate) mod pause_eval;
mod persist;
mod wait;
use crate::runtime_pool as pool;
pub(crate) use persist::clone_session_unlocked;
pub(crate) use wait::wait_cooperative;

#[cfg(test)]
pub(crate) use persist::RESTORE_SESSIONS_ENV_LOCK;

/// Global session manager, shared between HTTP handlers.
pub static SESSIONS: std::sync::LazyLock<tokio::sync::Mutex<SessionManager>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(SessionManager::new()));

/// How often a pending reply re-checks its session thread's zombie verdict.
const ZOMBIE_POLL: Duration = Duration::from_millis(250);

/// Extra grace window before failing an *innocent* sibling session sharing a
/// worker thread with another realm that just tripped `ZOMBIE_VERDICT_AFTER`.
/// Lets transient slow ops on the culprit finish without dropping innocent tabs.
const SIBLING_ZOMBIE_GRACE: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(5)
};

fn zombie_error(session_id: &str) -> SessionError {
    SessionError::ThreadDied(format!(
        "session {session_id} is a zombie: page JS is spinning in an optimized loop that \
         ignored the watchdog's terminate (rusty_v8 #2088 shape); the session was dropped — \
         create a new one"
    ))
}

fn sibling_wedged_error(session_id: &str) -> SessionError {
    SessionError::ThreadDied(format!(
        "session {session_id} is blocked because a sibling session on its shared worker thread \
         is wedged; retry to revive on a healthy worker"
    ))
}

/// Await a session's reply, giving up once the engine declares its thread a
/// zombie. When `nav_frame` supplies a non-zero `realm_id`, zombie verdicts
/// attributed to a *different* sibling realm on the same shared worker grant a
/// bounded [`SIBLING_ZOMBIE_GRACE`] window before failing with a distinct
/// sibling-blocked error so innocent sessions are not falsely blamed or
/// immediately killed on transient culprit spikes.
pub(super) async fn await_reply_for_realm<R>(
    session_id: &str,
    thread: std::thread::ThreadId,
    nav_frame: Option<&NavFrameShared>,
    rx: &mut oneshot::Receiver<R>,
) -> Result<R, SessionError> {
    let mut sibling_wedged_since: Option<Instant> = None;
    loop {
        tokio::select! {
            r = &mut *rx => {
                return r.map_err(|_| SessionError::ThreadDied("session thread died".to_string()));
            }
            _ = tokio::time::sleep(ZOMBIE_POLL) => {
                let realm_id = nav_frame.map(NavFrameShared::realm_id).unwrap_or(0);
                if diting::diting_js::runtime::is_zombie_realm(thread, realm_id) {
                    return Err(zombie_error(session_id));
                }
                if diting::diting_js::runtime::is_zombie_thread(thread) {
                    let since = *sibling_wedged_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= SIBLING_ZOMBIE_GRACE {
                        return Err(sibling_wedged_error(session_id));
                    }
                } else {
                    sibling_wedged_since = None;
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) async fn await_reply<R>(
    session_id: &str,
    thread: std::thread::ThreadId,
    rx: &mut oneshot::Receiver<R>,
) -> Result<R, SessionError> {
    await_reply_for_realm(session_id, thread, None, rx).await
}

/// Drop a zombie session from the map after a reply gave up on it. Culprit
/// realms are always dropped; persistent innocent siblings stuck behind a
/// permanently wedged sibling also drop their dead handle (keeping their
/// snapshot so the next command revives on a fresh healthy worker).
pub(super) async fn evict_zombie(session_id: &str, err: &SessionError) {
    if matches!(err, SessionError::ThreadDied(_)) {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_after_thread_died(session_id);
    }
}

/// Send one command through the global [`SESSIONS`] manager without holding
/// its lock while the reply is in flight (#193). HTTP handlers and MCP tools
/// used to lock SESSIONS across the whole `mgr.send(...).await`, so one long
/// command — a navigate loading for seconds, a Wait parked for up to 120s —
/// froze every session's calls, not just its own: the mid-load screenshot
/// poll queued 1.8s behind a 2.1s navigate even though the session loop
/// itself answered it in ~20ms. Three phases: validate/revive and clone the
/// command channel under the lock, await the reply lock-free, then
/// re-acquire the lock for the post-success persistence (the same tail
/// [`SessionManager::dispatch`] runs inline). Multi-step orchestrators
/// (create/clone, the account wizard, listings) still hold the lock — they
/// interleave several calls against one consistent map.
fn map_cmd_try_send_err(err: mpsc::error::TrySendError<SessionCommand>) -> SessionError {
    match err {
        mpsc::error::TrySendError::Full(_) => SessionError::Command(format!(
            "session command queue full (max {} pending commands)",
            super::state::SESSION_CMD_CAPACITY
        )),
        mpsc::error::TrySendError::Closed(_) => {
            SessionError::ThreadDied("session thread died".to_string())
        }
    }
}

enum PrepareGlobalStep {
    Ready(
        (
            mpsc::Sender<SessionCommand>,
            std::thread::ThreadId,
            std::sync::Arc<NavFrameShared>,
        ),
    ),
    NeedRevive(SnapshotStore),
    ErrWithDelete(SnapshotStore, SessionError),
    Err(SessionError),
}

pub(crate) use persist::evict_dormant_for_account_best_effort;

async fn prepare_send_global(
    session_id: &str,
    renew: bool,
    skip_start_url: bool,
) -> Result<
    (
        mpsc::Sender<SessionCommand>,
        std::thread::ThreadId,
        std::sync::Arc<NavFrameShared>,
    ),
    SessionError,
> {
    let step = {
        let mut mgr = SESSIONS.lock().await;
        if mgr.evict_if_zombie(session_id) {
            PrepareGlobalStep::Err(zombie_error(session_id))
        } else if let Some(d) = mgr.dormant.get(session_id) {
            if d.is_expired() && !d.persistent {
                let snapshots = mgr.snapshots.clone();
                let _ = mgr.close_inner_with_wait_inner(session_id, true, false);
                PrepareGlobalStep::ErrWithDelete(
                    snapshots,
                    SessionError::Expired(format!("session expired: {}", session_id)),
                )
            } else if !renew {
                PrepareGlobalStep::Err(SessionError::Dormant(format!(
                    "session {} is dormant (registered at boot, page JS not running) — \
                     a working command (navigate/eval/click/...) revives it",
                    session_id
                )))
            } else if d.account.is_some() {
                if mgr.revive_dormant_account(session_id, skip_start_url) {
                    match mgr.sessions.get(session_id) {
                        Some(s) => PrepareGlobalStep::Ready((
                            s.cmd_tx.clone(),
                            s.thread,
                            std::sync::Arc::clone(&s.nav_frame),
                        )),
                        None => PrepareGlobalStep::Err(SessionError::NotFound(format!(
                            "session not found: {}",
                            session_id
                        ))),
                    }
                } else {
                    PrepareGlobalStep::Err(SessionError::NotFound(format!(
                        "session not found: {}",
                        session_id
                    )))
                }
            } else {
                PrepareGlobalStep::NeedRevive(mgr.snapshots.clone())
            }
        } else if let Some(session) = mgr.sessions.get_mut(session_id) {
            if session.cmd_tx.is_closed() || session.is_expired() {
                let was_dead = session.cmd_tx.is_closed();
                let keep_snapshot = session.persistent;
                let revive = keep_snapshot && renew;
                let acct_shell = keep_snapshot
                    .then(|| mgr.build_account_shell_from_live(session_id, false))
                    .flatten();
                let snapshots = mgr.snapshots.clone();
                let _ = mgr.close_inner_with_wait_inner(session_id, !keep_snapshot, false);
                if let Some(shell) = acct_shell {
                    mgr.insert_dormant_bounded(session_id.to_string(), shell);
                    if revive {
                        if mgr.revive_dormant_account(session_id, skip_start_url) {
                            match mgr.sessions.get(session_id) {
                                Some(s) => PrepareGlobalStep::Ready((
                                    s.cmd_tx.clone(),
                                    s.thread,
                                    std::sync::Arc::clone(&s.nav_frame),
                                )),
                                None => PrepareGlobalStep::Err(SessionError::NotFound(format!(
                                    "session not found: {}",
                                    session_id
                                ))),
                            }
                        } else {
                            PrepareGlobalStep::Err(SessionError::NotFound(format!(
                                "session not found: {}",
                                session_id
                            )))
                        }
                    } else {
                        let err = if was_dead {
                            SessionError::ThreadDied("session thread died".to_string())
                        } else {
                            SessionError::Expired(format!("session expired: {}", session_id))
                        };
                        PrepareGlobalStep::Err(err)
                    }
                } else if !revive {
                    let err = if was_dead {
                        SessionError::ThreadDied("session thread died".to_string())
                    } else {
                        SessionError::Expired(format!("session expired: {}", session_id))
                    };
                    if keep_snapshot {
                        PrepareGlobalStep::Err(err)
                    } else {
                        PrepareGlobalStep::ErrWithDelete(snapshots, err)
                    }
                } else {
                    PrepareGlobalStep::NeedRevive(snapshots)
                }
            } else {
                if renew {
                    session.last_active = Instant::now();
                }
                PrepareGlobalStep::Ready((
                    session.cmd_tx.clone(),
                    session.thread,
                    std::sync::Arc::clone(&session.nav_frame),
                ))
            }
        } else if renew {
            PrepareGlobalStep::NeedRevive(mgr.snapshots.clone())
        } else {
            PrepareGlobalStep::Err(SessionError::NotFound(format!(
                "session not found: {}",
                session_id
            )))
        }
    };

    let snapshots = match step {
        PrepareGlobalStep::Ready(ok) => return Ok(ok),
        PrepareGlobalStep::Err(e) => return Err(e),
        PrepareGlobalStep::ErrWithDelete(snapshots, e) => {
            let sid = session_id.to_string();
            let _ = tokio::task::spawn_blocking(move || snapshots.delete(&sid)).await;
            return Err(e);
        }
        PrepareGlobalStep::NeedRevive(snapshots) => snapshots,
    };

    // Load snapshot off the Tokio worker thread and without holding `SESSIONS`.
    let sid_load = session_id.to_string();
    let snaps_load = snapshots.clone();
    let loaded = tokio::task::spawn_blocking(move || snaps_load.load(&sid_load))
        .await
        .ok()
        .flatten();

    let (res, delete_stale) = {
        let mut mgr = SESSIONS.lock().await;
        if let Some(session) = mgr.sessions.get_mut(session_id) {
            if !session.cmd_tx.is_closed() && !session.is_expired() {
                if renew {
                    session.last_active = Instant::now();
                }
                (
                    Ok((
                        session.cmd_tx.clone(),
                        session.thread,
                        std::sync::Arc::clone(&session.nav_frame),
                    )),
                    false,
                )
            } else {
                (
                    Err(SessionError::NotFound(format!(
                        "session not found: {}",
                        session_id
                    ))),
                    false,
                )
            }
        } else {
            mgr.dormant.remove(session_id);
            let (revived, stale) = mgr.revive_session_from_loaded(session_id, loaded);
            if revived {
                if let Some(session) = mgr.sessions.get(session_id) {
                    (
                        Ok((
                            session.cmd_tx.clone(),
                            session.thread,
                            std::sync::Arc::clone(&session.nav_frame),
                        )),
                        false,
                    )
                } else {
                    (
                        Err(SessionError::NotFound(format!(
                            "session not found: {}",
                            session_id
                        ))),
                        stale,
                    )
                }
            } else {
                (
                    Err(SessionError::NotFound(format!(
                        "session not found: {}",
                        session_id
                    ))),
                    stale,
                )
            }
        }
    };
    if delete_stale {
        let sid_del = session_id.to_string();
        let _ = tokio::task::spawn_blocking(move || snapshots.delete(&sid_del)).await;
    }
    res
}

pub(crate) async fn send_command<T, E, F>(session_id: &str, make_cmd: F) -> Result<T, SessionError>
where
    T: Send + 'static,
    E: Into<SessionError> + Send + 'static,
    F: FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
{
    let (reply_tx, mut reply_rx) = oneshot::channel();
    let cmd = make_cmd(reply_tx);
    let skip_start_url = matches!(
        cmd,
        SessionCommand::Navigate { .. } | SessionCommand::SetContent { .. }
    );
    let (cmd_tx, thread, nav_frame) = prepare_send_global(session_id, true, skip_start_url).await?;
    let should_persist = cmd.should_persist_after_success();
    match pause_eval::try_handle_paused(session_id, cmd) {
        None => {
            pause_eval::notify_enqueued();
        }
        Some(cmd) => {
            cmd_tx.try_send(cmd).map_err(map_cmd_try_send_err)?;
            pause_eval::notify_enqueued();
        }
    }
    let reply =
        match await_reply_for_realm(session_id, thread, Some(&nav_frame), &mut reply_rx).await {
            Ok(r) => r,
            Err(e) => {
                evict_zombie(session_id, &e).await;
                return Err(e);
            }
        };
    let result: Result<T, SessionError> = reply.map_err(Into::into);
    if result.is_ok() && should_persist {
        persist::persist_after_success_unlocked(session_id).await;
    }
    result
}

/// Screenshot round trip with the #195 channel-layer fast path: while a
/// navigation holds the session's V8 thread (synchronous page JS can sit
/// there for seconds, beyond the actor's polling reach), a default-shape
/// poll is answered from the published pre-navigation frame on the sender
/// side — the command never enters the channel, so it cannot queue behind
/// the script. Every other shape (and a not-in-flight session) rides
/// [`send_command`] as before.
pub(crate) async fn send_screenshot(
    session_id: &str,
    width: Option<u32>,
    height: Option<u32>,
    full_page: bool,
    selector: Option<&str>,
    selector_all: bool,
    dpr: Option<f32>,
) -> Result<String, SessionError> {
    let default_shape =
        width.is_none() && height.is_none() && !full_page && selector.is_none() && !selector_all;
    if default_shape {
        let early = {
            let mgr = SESSIONS.lock().await;
            mgr.nav_frame_answer(session_id, dpr)
        };
        if let Some(answer) = early {
            return answer;
        }
    }
    send_command_readonly(session_id, |reply| SessionCommand::Screenshot {
        width,
        height,
        full_page,
        selector: selector.map(str::to_string),
        selector_all,
        dpr,
        reply,
    })
    .await
}

/// [`send_command`] for read-only probes (screenshot/state/url): no idle-TTL
/// renewal, no dormant promotion — a preview must not keep a session alive
/// nor wake a boot-registered shell (hosted-incident 10-14, P0).
pub(crate) async fn send_command_readonly<T, E, F>(
    session_id: &str,
    make_cmd: F,
) -> Result<T, SessionError>
where
    T: Send + 'static,
    E: Into<SessionError> + Send + 'static,
    F: FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
{
    let (cmd_tx, thread, nav_frame) = prepare_send_global(session_id, false, false).await?;
    let (reply_tx, mut reply_rx) = oneshot::channel();
    let cmd = make_cmd(reply_tx);
    match pause_eval::try_handle_paused(session_id, cmd) {
        None => {
            pause_eval::notify_enqueued();
        }
        Some(cmd) => {
            cmd_tx.try_send(cmd).map_err(map_cmd_try_send_err)?;
            pause_eval::notify_enqueued();
        }
    }
    let reply =
        match await_reply_for_realm(session_id, thread, Some(&nav_frame), &mut reply_rx).await {
            Ok(r) => r,
            Err(e) => {
                evict_zombie(session_id, &e).await;
                return Err(e);
            }
        };
    let result: Result<T, SessionError> = reply.map_err(Into::into);
    // A read-only probe never refreshes login state either — the snapshot
    // already reflects the last working command.
    result
}

impl SessionManager {
    pub fn new() -> Self {
        let mgr = SessionManager {
            sessions: HashMap::new(),
            snapshots: SnapshotStore::Global,
            dormant: HashMap::new(),
        };
        mgr.sync_counter_from_store();
        mgr
    }

    /// Advance the process-wide `SESSION_COUNTER` past both the persisted
    /// SQLite watermark and every surviving `s_<N>` snapshot so process
    /// restarts/upgrades never recycle or renumber session IDs.
    pub(super) fn sync_counter_from_store(&self) {
        let wm = self.snapshots.load_counter_watermark();
        let max_snap = self
            .snapshots
            .ids()
            .iter()
            .filter_map(|id| parse_session_num(id))
            .max()
            .unwrap_or(0);
        let floor = wm.max(max_snap.saturating_add(1));
        advance_session_counter_to(floor);
        if floor > wm && floor > 1 {
            self.snapshots.bump_counter_watermark(floor);
        }
    }

    fn allocate_session_id(&self) -> String {
        // A snapshot with the same id may survive from a previous process —
        // a fresh session must never squat on a revivable id.
        let (n, id) = loop {
            let n = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
            let id = format!("s_{n}");
            if !self.sessions.contains_key(&id)
                && !self.dormant.contains_key(&id)
                && self.snapshots.load(&id).is_none()
            {
                break (n, id);
            }
        };
        let next_watermark = n.saturating_add(1);
        if let SnapshotStore::Global = self.snapshots {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    crate::store::bump_session_counter_watermark(next_watermark);
                });
            } else {
                self.snapshots.bump_counter_watermark(next_watermark);
            }
        } else {
            self.snapshots.bump_counter_watermark(next_watermark);
        }
        id
    }

    /// Create a new browser session. Returns the session ID. `pin_viewport`
    /// sets the initial device emulation (feedback ⑤: the viewport belongs to
    /// the session's identity, so `session_create {width, height, mobile}`
    /// must produce the same layout a prior session_viewport call would).
    /// Dimensions are forwarded as given — the Viewport command keeps the
    /// live value for any unspecified axis. With `persistent`, the login
    /// state is snapshotted to the local store after every command and the
    /// session revives under the same id after idle eviction or restart.
    /// With `account` (owner, name), the session runs as that named login
    /// identity: private cookie jar, state written back to the account
    /// store instead of a per-session snapshot (account.rs).
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &mut self,
        start_url: Option<&str>,
        use_proxy: bool,
        cookies: Vec<String>,
        storage: Option<Value>,
        ttl_secs: Option<u64>,
        pin_viewport: Option<(Option<u32>, Option<u32>, bool)>,
        keepalive: bool,
        persistent: bool,
        account: Option<(String, String)>,
    ) -> String {
        self.create_with_strict_direct(
            start_url,
            use_proxy,
            false,
            cookies,
            storage,
            ttl_secs,
            pool::SessionOverrides {
                viewport: pin_viewport,
                ..Default::default()
            },
            keepalive,
            persistent,
            account,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_with_strict_direct(
        &mut self,
        start_url: Option<&str>,
        use_proxy: bool,
        strict_direct: bool,
        cookies: Vec<String>,
        storage: Option<Value>,
        ttl_secs: Option<u64>,
        overrides: pool::SessionOverrides,
        keepalive: bool,
        persistent: bool,
        account: Option<(String, String)>,
    ) -> String {
        let session_id = self.allocate_session_id();
        self.spawn_session(
            &session_id,
            start_url,
            use_proxy,
            strict_direct,
            cookies,
            Vec::new(),
            storage,
            ttl_secs,
            overrides,
            keepalive,
            persistent,
            account,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        session_id
    }

    /// Check whether a live session exists under `id`.
    pub fn has_live_session(&self, id: &str) -> bool {
        self.sessions.contains_key(id)
    }

    /// Create a CDP/WebDriver-backed session with isolated cookie jar, HTTP
    /// cache, storage partition, and explicit proxy URL all installed on `Page`
    /// BEFORE `start_url` navigates (preventing initial-load proxy/storage leaks).
    #[allow(clippy::too_many_arguments)]
    pub fn create_with_context(
        &mut self,
        start_url: Option<&str>,
        cookie_jar: Option<std::sync::Arc<diting::diting_net::CookieJar>>,
        http_cache: Option<std::sync::Arc<diting::diting_net::HttpCache>>,
        origin_ctx: Option<diting::SharedOriginContext>,
        storage_partition: Option<String>,
        proxy_url: Option<String>,
        proxy_bypass_list: Option<String>,
    ) -> String {
        let session_id = self.allocate_session_id();
        self.spawn_session(
            &session_id,
            start_url,
            false,
            false,
            Vec::new(),
            Vec::new(),
            None,
            None,
            pool::SessionOverrides::default(),
            true,
            false,
            None,
            cookie_jar,
            http_cache,
            origin_ctx,
            storage_partition,
            proxy_url,
            proxy_bypass_list,
        );
        session_id
    }

    /// Bring a session (fresh or revived) to life under an explicit id:
    /// spawn the session thread, register it, and queue the viewport pin.
    #[allow(clippy::too_many_arguments)]
    fn spawn_session(
        &mut self,
        session_id: &str,
        start_url: Option<&str>,
        use_proxy: bool,
        strict_direct: bool,
        cookies: Vec<String>,
        cookies_v2: Vec<diting::diting_net::cookies::CookieInfo>,
        storage: Option<Value>,
        ttl_secs: Option<u64>,
        overrides: pool::SessionOverrides,
        keepalive: bool,
        persistent: bool,
        account: Option<(String, String)>,
        cookie_jar: Option<std::sync::Arc<diting::diting_net::CookieJar>>,
        http_cache: Option<std::sync::Arc<diting::diting_net::HttpCache>>,
        origin_ctx: Option<diting::SharedOriginContext>,
        storage_partition: Option<String>,
        proxy_url: Option<String>,
        proxy_bypass_list: Option<String>,
    ) -> bool {
        // Bound live 32 MB-stack session threads (DITING_MAX_SESSIONS, default
        // 64): reap expired/dead sessions first, then evict the LRU session so
        // unbounded /session/create floods cannot exhaust OS threads/RAM.
        let max_sessions = std::env::var("DITING_MAX_SESSIONS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(64);
        let rest_count = |sessions: &HashMap<String, BrowserSession>| {
            sessions.values().filter(|s| !s.cdp_context).count()
        };
        if rest_count(&self.sessions) >= max_sessions {
            let _ = self.evict_expired_with_waits();
            while rest_count(&self.sessions) >= max_sessions {
                // Never LRU-evict live CDP/WebDriver-owned tabs behind
                // `cdp::Hub` / `WdHub`'s back; only evict REST sessions here.
                let Some((victim, victim_persistent)) = self
                    .sessions
                    .iter()
                    .filter(|(_, s)| !s.cdp_context)
                    .min_by_key(|(_, s)| {
                        (s.nav_frame.in_flight.load(Ordering::Relaxed), s.last_active)
                    })
                    .map(|(id, s)| (id.clone(), s.persistent))
                else {
                    break;
                };
                let acct_shell = victim_persistent
                    .then(|| self.build_account_shell_from_live(&victim, false))
                    .flatten();
                self.close_inner(&victim, !victim_persistent);
                if let Some(shell) = acct_shell {
                    self.insert_dormant_bounded(victim, shell);
                }
            }
        }
        let timeout = Duration::from_secs(
            ttl_secs
                .unwrap_or(SESSION_TIMEOUT.as_secs())
                .clamp(60, 3600),
        );

        crate::release_mem::ensure_nofile_limit();
        let (cmd_tx, cmd_rx) = mpsc::channel(super::state::SESSION_CMD_CAPACITY);
        let close_requested = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let close_notify = std::sync::Arc::new(tokio::sync::Notify::new());

        // #195: shared nav-state + live URL snapshot for O(1) listing and
        // channel-layer old-frame answers (NavFrameShared). Seeded with
        // `start_url` before spawn so listings already show the target URL
        // during cold initial loads / revives.
        let nav_shared = std::sync::Arc::new(NavFrameShared::with_initial_url(start_url));

        let cdp_context =
            cookie_jar.is_some() || http_cache.is_some() || storage_partition.is_some();
        // Account sessions carry an automatic per-account storage partition so
        // concurrent accounts on the same origin never share or overwrite each
        // other's `localStorage`/`IndexedDB` (computed after `cdp_context` so
        // account sessions keep their normal lifecycle classification).
        let storage_partition = storage_partition.or_else(|| {
            account
                .as_ref()
                .map(|(owner, name)| crate::account::storage_partition_for(owner, name))
        });
        let launch = pool::SessionLaunch {
            session_id: session_id.to_string(),
            start_url: start_url.map(str::to_string),
            use_proxy,
            strict_direct,
            cookies,
            cookies_v2,
            storage,
            account: account.clone(),
            overrides,
            cookie_jar,
            http_cache,
            origin_ctx,
            storage_partition,
            proxy_url,
            proxy_bypass_list,
            nav_shared: std::sync::Arc::clone(&nav_shared),
            close_requested: std::sync::Arc::clone(&close_requested),
            close_notify: std::sync::Arc::clone(&close_notify),
            cmd_rx,
        };
        // Isolate CDP contexts, authenticated account sessions, and persistent
        // interactive sessions onto dedicated 1:1 V8 isolates so a heavy page
        // (layout, screenshot, Wasm, GC, or a watchdog stall) never starves or
        // wedges sibling tabs on a shared worker thread.
        let dedicated = cdp_context
            || account.is_some()
            || persistent
            || pool::is_session_quarantined(session_id);
        let (thread, worker_id) = match pool::spawn_session(launch, dedicated) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::error!(
                    session = session_id,
                    "failed to spawn session worker: {err}"
                );
                return false;
            }
        };
        tracing::info!(
            session = session_id,
            worker = %format!("diting-iso-w{worker_id}"),
            dedicated,
            account = account.as_ref().map(|(_, n)| n.as_str()).unwrap_or(""),
            "session worker bound"
        );

        self.sessions.insert(
            session_id.to_string(),
            BrowserSession {
                cmd_tx: cmd_tx.clone(),
                close_requested,
                close_notify,
                last_active: Instant::now(),
                timeout,
                keepalive,
                use_proxy,
                strict_direct,
                persistent,
                account,
                nav_frame: nav_shared,
                thread,
                worker_id,
                last_snapshot_at: None,
                cdp_context,
                drop_snapshot_on_close: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                    false,
                )),
                persist_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
                zombie_revives: 0,
            },
        );
        true
    }

    /// Seconds left before this session is evicted for idleness; None for
    /// keepalive sessions (no idle expiry). Feedback ③: the agent should see
    /// the remaining lifetime instead of discovering an expired session
    /// mid-workflow.
    pub fn expires_in_secs(&self, session_id: &str) -> Option<u64> {
        if let Some(d) = self.dormant.get(session_id) {
            if d.keepalive {
                return None;
            }
            return Some(d.timeout.saturating_sub(d.last_active.elapsed()).as_secs());
        }
        let s = self.sessions.get(session_id)?;
        if s.keepalive {
            return None;
        }
        Some(s.timeout.saturating_sub(s.last_active.elapsed()).as_secs())
    }

    /// The boot-registered shell's last URL, for listings and the state
    /// route's dormant branch — there is no thread to ask. Outer Option =
    /// the id is dormant; inner = the snapshot had a url.
    pub fn dormant_url(&self, session_id: &str) -> Option<Option<String>> {
        self.dormant.get(session_id).map(|d| d.url.clone())
    }

    /// #195: the sender side of the channel-layer old-frame answer. A
    /// default-shape screenshot poll against a session mid-navigation —
    /// whose V8 thread may be held by synchronous page JS, so the actor
    /// cannot poll the channel — is answered here from the published
    /// pre-navigation frame, without entering the channel. The requested
    /// dpr must match the cached frame's signature scale (the same rule as
    /// the in-actor serve); any mismatch, an idle-expired session, or a
    /// not-in-flight navigation returns None and the caller falls through
    /// to the normal command path.
    #[cfg(feature = "screenshot")]
    pub(super) fn nav_frame_answer(
        &self,
        session_id: &str,
        dpr: Option<f32>,
    ) -> Option<Result<String, SessionError>> {
        let session = self.sessions.get(session_id)?;
        // Expired-but-present: let the normal path run the revive/expire
        // policy instead of answering a stale frame for a dying session.
        if session.is_expired() {
            return None;
        }
        let shared = &session.nav_frame;
        if !shared.in_flight.load(Ordering::Acquire) {
            return None;
        }
        let snap = shared.state.lock().ok()?.clone();
        let frame = snap.frame.as_ref()?;
        let scale = super::screenshot::resolve_dpr(dpr);
        if frame.sig.8 != scale {
            return None;
        }
        Some(Ok(super::screenshot::cached_frame_json(
            &snap.url,
            frame.width,
            frame.height,
            &frame.png,
        )))
    }

    /// The no-feature build of [`Self::nav_frame_answer`]: no band frames
    /// exist without the screenshot feature, so there is nothing to answer
    /// from — every poll rides the channel (and errors with the feature
    /// gate message there, as today).
    #[cfg(not(feature = "screenshot"))]
    pub(super) fn nav_frame_answer(
        &self,
        _session_id: &str,
        _dpr: Option<f32>,
    ) -> Option<Result<String, SessionError>> {
        None
    }

    /// Send a command to a session and await the result. Most commands
    /// reply `Result<T, String>` (→ [`SessionError::Command`]); a few carry
    /// a richer error (e.g. Eval's [`SessionError::Eval`]) — both work via
    /// `E: Into<SessionError>`, inferred from the command's reply channel.
    ///
    /// An unknown id gets one second chance: a persistent session's
    /// snapshot revives it under the same id, so an idle eviction — or a
    /// whole server restart — costs the agent no re-login (feedback ③).
    pub async fn send<T: Send + 'static, E: Into<SessionError> + Send + 'static>(
        &mut self,
        session_id: &str,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
    ) -> Result<T, SessionError> {
        self.prepare_send(session_id, true)?;
        self.dispatch(session_id, make_cmd).await
    }

    /// [`Self::send`] without the idle-TTL renewal and without dormant
    /// promotion — the manager-side face for read-only probes (the /sessions
    /// listing's url identity probe): a listing must not keep sessions
    /// alive, and a dormant shell must not be woken by being looked at.
    #[cfg(test)]
    pub async fn send_readonly<T: Send + 'static, E: Into<SessionError> + Send + 'static>(
        &mut self,
        session_id: &str,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
    ) -> Result<T, SessionError> {
        self.prepare_send(session_id, false)?;
        self.dispatch(session_id, make_cmd).await
    }

    /// Phase 1 of the lock-free round trip ([`send_command`]): the prologue
    /// of [`Self::send`] — dormancy policy, liveness check, idle-expiry
    /// policy, snapshot revival — ending in the session's command channel
    /// instead of a dispatch, so the caller can await the reply without
    /// holding the manager lock.
    ///
    /// `renew` is the idle-TTL face of the command: working commands
    /// (navigate/eval/click/...) refresh `last_active`, read-only probes
    /// (screenshot/state/url) do not — a live.html preview left polling
    /// overnight must not immortalize a session it never drives
    /// (hosted-incident 10-14, P0). A dormant shell answers probes with
    /// [`SessionError::Dormant`] and promotes on working commands only.
    pub(super) fn prepare_send(
        &mut self,
        session_id: &str,
        renew: bool,
    ) -> Result<
        (
            mpsc::Sender<SessionCommand>,
            std::thread::ThreadId,
            std::sync::Arc<NavFrameShared>,
        ),
        SessionError,
    > {
        // A culprit zombie (its isolate swallowed the watchdog's terminate)
        // never reads its channel again: refuse and drop it instead of queueing.
        if self.evict_if_zombie(session_id) {
            return Err(zombie_error(session_id));
        }
        if let Some(d) = self.dormant.get(session_id) {
            // On-access expiry mirrors evict_expired: a persistent shell
            // keeps its snapshot (promote straight to revival), anything
            // else takes its #88 bridge with it — no zombie revival.
            if d.is_expired() && !d.persistent {
                self.close_inner(session_id, true);
                return Err(SessionError::Expired(format!(
                    "session expired: {}",
                    session_id
                )));
            }
            if !renew {
                return Err(SessionError::Dormant(format!(
                    "session {} is dormant (registered at boot, page JS not running) — \
                     a working command (navigate/eval/click/...) revives it",
                    session_id
                )));
            }
            if d.account.is_some() {
                if !self.revive_dormant_account(session_id, false) {
                    return Err(SessionError::NotFound(format!(
                        "session not found: {}",
                        session_id
                    )));
                }
            } else {
                self.dormant.remove(session_id);
                if !self.revive_session(session_id) {
                    return Err(SessionError::NotFound(format!(
                        "session not found: {}",
                        session_id
                    )));
                }
            }
        }
        if let Some(session) = self.sessions.get_mut(session_id) {
            if session.cmd_tx.is_closed() || session.is_expired() {
                let was_dead = session.cmd_tx.is_closed();
                let keep_snapshot = session.persistent;
                let revive = keep_snapshot && renew;
                let acct_shell = keep_snapshot
                    .then(|| self.build_account_shell_from_live(session_id, false))
                    .flatten();
                self.close_inner(session_id, !keep_snapshot);
                if let Some(shell) = acct_shell {
                    self.insert_dormant_bounded(session_id.to_string(), shell);
                    if revive {
                        if self.revive_dormant_account(session_id, false)
                            && let Some(s) = self.sessions.get(session_id)
                        {
                            return Ok((
                                s.cmd_tx.clone(),
                                s.thread,
                                std::sync::Arc::clone(&s.nav_frame),
                            ));
                        }
                        return Err(SessionError::NotFound(format!(
                            "session not found: {}",
                            session_id
                        )));
                    }
                    return Err(if was_dead {
                        SessionError::ThreadDied("session thread died".to_string())
                    } else {
                        SessionError::Expired(format!("session expired: {}", session_id))
                    });
                }
                if !revive {
                    return Err(if was_dead {
                        SessionError::ThreadDied("session thread died".to_string())
                    } else {
                        SessionError::Expired(format!("session expired: {}", session_id))
                    });
                }
            } else {
                if renew {
                    session.last_active = Instant::now();
                }
                return Ok((
                    session.cmd_tx.clone(),
                    session.thread,
                    std::sync::Arc::clone(&session.nav_frame),
                ));
            }
        }
        if renew
            && self.revive_session(session_id)
            && let Some(session) = self.sessions.get(session_id)
        {
            return Ok((
                session.cmd_tx.clone(),
                session.thread,
                std::sync::Arc::clone(&session.nav_frame),
            ));
        }
        Err(SessionError::NotFound(format!(
            "session not found: {}",
            session_id
        )))
    }

    /// Channel round-trip against a live session — no expiry check, no
    /// revival, no snapshot capture (the capture collector itself runs
    /// through here, so it must not recurse).
    async fn raw_send<T: Send + 'static, E: Into<SessionError> + Send + 'static>(
        &self,
        session_id: &str,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
    ) -> Option<Result<T, E>> {
        let session = self.sessions.get(session_id)?;
        let nav_frame = std::sync::Arc::clone(&session.nav_frame);
        let (reply_tx, mut reply_rx) = oneshot::channel();
        session.cmd_tx.try_send(make_cmd(reply_tx)).ok()?;
        await_reply_for_realm(session_id, session.thread, Some(&nav_frame), &mut reply_rx)
            .await
            .ok()
    }

    /// Dispatch one command to a live session and refresh the persisted
    /// login state after every successful command: persistent anonymous
    /// sessions snapshot to their session-id slot; account sessions write
    /// back to the account store (the account IS the persistence — no
    /// per-session snapshot, so nothing to revive from, by design).
    async fn dispatch<T: Send + 'static, E: Into<SessionError> + Send + 'static>(
        &mut self,
        session_id: &str,
        make_cmd: impl FnOnce(oneshot::Sender<Result<T, E>>) -> SessionCommand,
    ) -> Result<T, SessionError> {
        let session = self
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::NotFound(format!("session not found: {}", session_id)))?;
        let thread = session.thread;
        let nav_frame = std::sync::Arc::clone(&session.nav_frame);
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let cmd = make_cmd(reply_tx);
        let should_persist = cmd.should_persist_after_success();
        session.cmd_tx.try_send(cmd).map_err(map_cmd_try_send_err)?;

        let reply = match await_reply_for_realm(session_id, thread, Some(&nav_frame), &mut reply_rx)
            .await
        {
            Ok(r) => r,
            Err(e) => {
                self.evict_after_thread_died(session_id);
                return Err(e);
            }
        };
        let result: Result<T, SessionError> = reply.map_err(Into::into);
        if result.is_ok() && should_persist {
            self.persist_after_success(session_id).await;
        }
        result
    }

    /// Close and remove a session. Fire-and-forget; use [`Self::close_and_wait`]
    /// when the caller needs to know the session thread actually stopped.
    /// An explicit close also drops the persistent snapshot — "done" means
    /// done (idle eviction keeps it; that is the revive path).
    pub fn close(&mut self, session_id: &str) {
        self.close_inner(session_id, true);
    }

    /// Drop `session_id` if the engine has declared THIS session's realm a
    /// zombie culprit (or its standalone isolate is a zombie). Innocent
    /// sibling sessions sharing a worker thread with a wedged culprit are NOT
    /// summarily dropped here. Keeps the persistent snapshot so the next
    /// working command revives cleanly on a fresh worker.
    pub(super) fn evict_if_zombie(&mut self, session_id: &str) -> bool {
        self.evict_zombie_and_preserve_account(session_id)
    }

    fn evict_after_thread_died(&mut self, session_id: &str) -> bool {
        self.evict_after_thread_died_inner(session_id)
    }

    /// Reap expired/dead sessions, returning `(became_idle, close_waits,
    /// snapshots_to_delete)`. When `run_sqlite_inline` is `false` (used by
    /// `evict_expired_global`), snapshot deletes and `snapshots.purge` are
    /// deferred to a `spawn_blocking` task outside the `SESSIONS` mutex.
    fn evict_expired_with_waits_inner(
        &mut self,
        run_sqlite_inline: bool,
    ) -> (bool, Vec<oneshot::Receiver<()>>, Vec<String>) {
        let had_live = !self.sessions.is_empty();
        let expired: Vec<(String, bool)> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.is_expired() || s.cmd_tx.is_closed())
            .map(|(id, s)| (id.clone(), s.persistent))
            .collect();
        let mut waits = Vec::with_capacity(expired.len());
        let mut to_delete = Vec::new();
        for (id, persistent) in expired {
            let drop_snap = !persistent;
            let acct_shell = persistent
                .then(|| self.build_account_shell_from_live(&id, false))
                .flatten();
            if let Some(rx) = self.close_inner_with_wait_inner(&id, drop_snap, run_sqlite_inline) {
                waits.push(rx);
            }
            if let Some(shell) = acct_shell {
                self.insert_dormant_bounded(id.clone(), shell);
            }
            if drop_snap && !run_sqlite_inline {
                to_delete.push(id);
            }
        }
        // Dormant shells idle out with the same policy as live ones — a
        // persistent shell keeps its snapshot (revive-on-touch), a
        // non-persistent one takes its #88 bridge with it. Persistent account
        // shells stay in-memory (bounded by MAX_DORMANT_SESSIONS) because
        // account sessions omit per-session SQLite snapshots.
        let expired_dormant: Vec<(String, bool)> = self
            .dormant
            .iter()
            .filter(|(_, d)| d.is_expired() && !(d.persistent && d.account.is_some()))
            .map(|(id, d)| (id.clone(), d.persistent))
            .collect();
        for (id, persistent) in expired_dormant {
            let drop_snap = !persistent;
            let _ = self.close_inner_with_wait_inner(&id, drop_snap, run_sqlite_inline);
            if drop_snap && !run_sqlite_inline {
                to_delete.push(id);
            }
        }
        if run_sqlite_inline {
            self.snapshots.purge(SNAPSHOT_MAX_AGE_SECS);
        }
        (had_live && self.sessions.is_empty(), waits, to_delete)
    }

    fn evict_expired_with_waits(&mut self) -> (bool, Vec<oneshot::Receiver<()>>) {
        let (became_idle, waits, _) = self.evict_expired_with_waits_inner(true);
        (became_idle, waits)
    }

    /// Evict expired sessions. Persistent sessions keep their snapshot: the
    /// eviction is invisible to the agent, the next command revives the id.
    /// A non-persistent session's snapshot (#88 restart bridge) goes with
    /// it — no zombie revival of an expired session. Opportunistically ages
    /// out snapshots nobody revived. When active sessions transition from
    /// non-empty to zero, flushes idle global caches and releases freed pages.
    pub fn evict_expired(&mut self) {
        if let SnapshotStore::Global = self.snapshots
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let snapshots = self.snapshots.clone();
            let (became_idle, _waits, to_delete) = self.evict_expired_with_waits_inner(false);
            if became_idle {
                diting::flush_idle_global_caches();
                crate::server::clear_idle_caches();
                crate::release_mem::release_to_os();
            }
            if !to_delete.is_empty() || became_idle {
                handle.spawn_blocking(move || {
                    for id in &to_delete {
                        snapshots.delete(id);
                    }
                    snapshots.purge(SNAPSHOT_MAX_AGE_SECS);
                    if became_idle {
                        crate::store::shrink_memory();
                    }
                });
            }
            return;
        }
        let (became_idle, _waits) = self.evict_expired_with_waits();
        if became_idle {
            diting::flush_idle_global_caches();
            crate::server::clear_idle_caches();
            crate::store::shrink_memory();
            crate::release_mem::release_to_os();
        }
    }

    /// Periodic background reaper for the global [`SESSIONS`] manager: evicts
    /// expired/dead sessions under the manager lock and, if active sessions
    /// transitioned from non-empty to zero, waits (bounded, lock-free) for the
    /// evicted workers to finish tearing down their isolates before flushing
    /// idle global caches and releasing pages to the OS.
    pub async fn evict_expired_global() {
        let (became_idle, waits, to_delete, snapshots) = {
            let mut mgr = SESSIONS.lock().await;
            let snapshots = mgr.snapshots.clone();
            let (became_idle, waits, to_delete) = mgr.evict_expired_with_waits_inner(false);
            (became_idle, waits, to_delete, snapshots)
        };
        let _ = tokio::task::spawn_blocking(move || {
            for id in &to_delete {
                snapshots.delete(id);
            }
            snapshots.purge(SNAPSHOT_MAX_AGE_SECS);
        })
        .await;
        if !became_idle {
            return;
        }
        if !waits.is_empty() {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                futures_util::future::join_all(waits),
            )
            .await;
        }
        let still_empty = {
            let mgr = SESSIONS.lock().await;
            mgr.sessions.is_empty()
        };
        if still_empty {
            diting::flush_idle_global_caches();
            crate::server::clear_idle_caches();
            let _ = tokio::task::spawn_blocking(crate::store::shrink_memory).await;
            crate::release_mem::release_to_os();
        }
    }

    /// Live + dormant session listing, most recently active first. Both live
    /// entries (via their shared [`NavFrameShared`] live-URL cache) and dormant
    /// shells (via their snapshot URL) report their URL lock-free without
    /// poking V8 worker threads.
    pub fn list(&self) -> Vec<SessionListEntry> {
        let mut out: Vec<SessionListEntry> = self
            .sessions
            .iter()
            .filter(|(_, s)| !s.cdp_context)
            .map(|(id, s)| SessionListEntry {
                session_id: id.clone(),
                idle_secs: s.last_active.elapsed().as_secs(),
                expires_in_secs: if s.keepalive {
                    None
                } else {
                    Some(s.timeout.saturating_sub(s.last_active.elapsed()).as_secs())
                },
                keepalive: s.keepalive,
                account: s.account.as_ref().map(|(_, name)| name.clone()),
                persistent: s.persistent,
                url: Some(s.nav_frame.live_url()),
                dormant: false,
                worker_thread: Some(format!("diting-iso-w{}", s.worker_id)),
                realm_id: {
                    let rid = s.nav_frame.realm_id();
                    (rid > 0).then_some(rid)
                },
            })
            .collect();
        out.extend(self.dormant.iter().map(|(id, d)| SessionListEntry {
            session_id: id.clone(),
            idle_secs: d.last_active.elapsed().as_secs(),
            expires_in_secs: if d.keepalive {
                None
            } else {
                Some(d.timeout.saturating_sub(d.last_active.elapsed()).as_secs())
            },
            keepalive: d.keepalive,
            account: d.account.as_ref().map(|(_, name)| name.clone()),
            persistent: d.persistent,
            url: d.url.clone(),
            dormant: true,
            worker_thread: None,
            realm_id: None,
        }));
        out.sort_by_key(|e| e.idle_secs);
        out
    }

    /// Live session count (call [`Self::evict_expired`] first if the number
    /// must not include idle-but-not-yet-evicted sessions).
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }
}

#[cfg(test)]
mod evict_idle_tests {
    use super::*;

    fn stub_session(expired: bool) -> (BrowserSession, mpsc::Receiver<SessionCommand>) {
        let (cmd_tx, cmd_rx) = mpsc::channel(crate::session::state::SESSION_CMD_CAPACITY);
        let last_active = if expired {
            Instant::now()
                .checked_sub(Duration::from_secs(60))
                .unwrap_or_else(Instant::now)
        } else {
            Instant::now()
        };
        let session = BrowserSession {
            cmd_tx,
            close_requested: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            close_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            last_active,
            timeout: Duration::from_secs(10),
            keepalive: false,
            use_proxy: false,
            strict_direct: false,
            persistent: false,
            account: None,
            nav_frame: std::sync::Arc::new(NavFrameShared::default()),
            thread: std::thread::current().id(),
            worker_id: 0,
            last_snapshot_at: None,
            cdp_context: false,
            drop_snapshot_on_close: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            persist_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            zombie_revives: 0,
        };
        (session, cmd_rx)
    }

    #[test]
    fn evict_expired_with_waits_reports_idle_transition_only_when_draining_to_zero() {
        let mut mgr = SessionManager::new();

        // Empty -> empty must not trigger an idle transition.
        let (became_idle, waits) = mgr.evict_expired_with_waits();
        assert!(!became_idle);
        assert!(waits.is_empty());

        // 2 -> 1 (one expired, one fresh): not idle yet.
        let (s1, mut rx1) = stub_session(true);
        let (s2, mut rx2) = stub_session(false);
        mgr.sessions.insert("s_exp".to_string(), s1);
        mgr.sessions.insert("s_live".to_string(), s2);

        let (became_idle, waits) = mgr.evict_expired_with_waits();
        assert!(!became_idle);
        assert_eq!(waits.len(), 1);
        assert_eq!(mgr.session_count(), 1);
        assert!(matches!(rx1.try_recv(), Ok(SessionCommand::Close { .. })));

        // Expire the remaining live session -> 1 -> 0 triggers became_idle.
        mgr.sessions.get_mut("s_live").unwrap().last_active = Instant::now()
            .checked_sub(Duration::from_secs(60))
            .unwrap_or_else(Instant::now);
        let (became_idle, waits) = mgr.evict_expired_with_waits();
        assert!(became_idle);
        assert_eq!(waits.len(), 1);
        assert_eq!(mgr.session_count(), 0);
        assert!(matches!(rx2.try_recv(), Ok(SessionCommand::Close { .. })));

        // Already empty -> false again.
        let (became_idle, waits) = mgr.evict_expired_with_waits();
        assert!(!became_idle);
        assert!(waits.is_empty());
    }

    #[test]
    fn wave_a8_cdp_context_sessions_hidden_from_rest_list() {
        let mut mgr = SessionManager::new();
        let (s_rest, _rx1) = stub_session(false);
        let (mut s_cdp, _rx2) = stub_session(false);
        s_cdp.cdp_context = true;
        mgr.sessions.insert("s_rest".to_string(), s_rest);
        mgr.sessions.insert("cdp_tab_1".to_string(), s_cdp);
        let listed: Vec<String> = mgr.list().into_iter().map(|e| e.session_id).collect();
        assert_eq!(listed, vec!["s_rest".to_string()]);
    }

    #[tokio::test]
    async fn p1_10_readonly_probe_does_not_revive_expired_persistent_session() {
        // 1. Isolated SessionManager::prepare_send: expired live persistent
        //    non-account session + snapshot in store.
        let mut mgr = SessionManager {
            sessions: HashMap::new(),
            snapshots: SnapshotStore::Memory(std::sync::Arc::new(std::sync::Mutex::new(
                HashMap::new(),
            ))),
            dormant: HashMap::new(),
        };
        let sid = "s_p1_10_local".to_string();
        let snap = serde_json::json!({
            "version": 1,
            "url": "about:blank",
            "cookies": [],
            "persistent": true,
            "use_proxy": false,
            "timeout_secs": 120,
            "saved_at_secs": crate::now_secs(),
        })
        .to_string();
        mgr.snapshots.save(&sid, &snap);

        let (mut s_exp, _rx) = stub_session(true);
        s_exp.persistent = true;
        mgr.sessions.insert(sid.clone(), s_exp);

        // Read-only probe (`renew = false`) on expired live persistent session
        // must reap the expired live actor without reviving and preserve its snapshot.
        let err1 = mgr
            .prepare_send(&sid, false)
            .err()
            .expect("expected Expired error");
        assert!(
            matches!(err1, SessionError::Expired(_)),
            "expected Expired on expired live persistent session, got {err1:?}"
        );
        assert!(
            !mgr.sessions.contains_key(&sid),
            "read-only probe must NOT revive expired live persistent session"
        );
        assert!(
            mgr.snapshots.load(&sid).is_some(),
            "persistent snapshot must remain preserved for a later working command"
        );

        // Second read-only probe when session only exists in snapshot store must
        // return NotFound without reviving.
        let err2 = mgr
            .prepare_send(&sid, false)
            .err()
            .expect("expected NotFound error");
        assert!(
            matches!(err2, SessionError::NotFound(_)),
            "expected NotFound on snapshot-only persistent session with renew=false, got {err2:?}"
        );
        assert!(
            !mgr.sessions.contains_key(&sid),
            "read-only probe must NOT revive snapshot-only persistent session"
        );

        // Working command (`renew = true`) revives cleanly from the preserved snapshot.
        assert!(
            mgr.prepare_send(&sid, true).is_ok(),
            "working command (renew=true) must still revive persistent session"
        );
        assert!(mgr.sessions.contains_key(&sid));
        assert!(mgr.close_and_wait(&sid).await);

        // 2. Expired live persistent account session: read-only probe parks a
        //    dormant account shell without reviving it.
        let acct_sid = "s_p1_10_acct".to_string();
        let (mut s_acct, _rx_acct) = stub_session(true);
        s_acct.persistent = true;
        s_acct.account = Some(("owner_p1_10".to_string(), "acct_p1_10".to_string()));
        mgr.sessions.insert(acct_sid.clone(), s_acct);

        let err_acct = mgr
            .prepare_send(&acct_sid, false)
            .err()
            .expect("expected Expired account error");
        assert!(
            matches!(err_acct, SessionError::Expired(_)),
            "expected Expired on expired live persistent account session, got {err_acct:?}"
        );
        assert!(
            !mgr.sessions.contains_key(&acct_sid),
            "read-only probe must NOT revive expired persistent account session"
        );
        assert!(
            mgr.dormant.contains_key(&acct_sid),
            "expired persistent account session should park as dormant shell"
        );
        let err_dormant = mgr
            .prepare_send(&acct_sid, false)
            .err()
            .expect("expected Dormant account error");
        assert!(
            matches!(err_dormant, SessionError::Dormant(_)),
            "subsequent read-only probe on parked account shell must return Dormant, got {err_dormant:?}"
        );

        // 3. Global `prepare_send_global` / `send_command_readonly` path backed
        //    by SQLite: read-only probe must NOT revive either an expired live
        //    persistent session or a persisted-in-SQLite session, while working
        //    `send_command` (`renew = true`) still revives cleanly.
        let gsid = {
            let mut gmgr = SESSIONS.lock().await;
            gmgr.create(
                None,
                false,
                Vec::new(),
                None,
                Some(120),
                None,
                false,
                true,
                None,
            )
        };
        send_command(&gsid, |reply| SessionCommand::SetContent {
            html: "<html><body>p1-10-persistent</body></html>".to_string(),
            reply,
        })
        .await
        .expect("seed persistent session snapshot");

        // Backdate `last_active` so the live persistent session is expired.
        {
            let mut gmgr = SESSIONS.lock().await;
            let s = gmgr.sessions.get_mut(&gsid).expect("live global session");
            s.last_active = Instant::now()
                .checked_sub(Duration::from_secs(600))
                .unwrap_or_else(Instant::now);
        }

        let ro_live = send_command_readonly(&gsid, |reply| SessionCommand::Url { reply }).await;
        assert!(
            matches!(ro_live, Err(SessionError::Expired(_))),
            "global readonly probe on expired live persistent session must return Expired, got {ro_live:?}"
        );
        assert!(
            !SESSIONS.lock().await.sessions.contains_key(&gsid),
            "global readonly probe must NOT revive expired live persistent session"
        );

        let ro_sqlite = send_command_readonly(&gsid, |reply| SessionCommand::Url { reply }).await;
        assert!(
            matches!(ro_sqlite, Err(SessionError::NotFound(_))),
            "global readonly probe on SQLite-persisted session must return NotFound, got {ro_sqlite:?}"
        );
        assert!(
            !SESSIONS.lock().await.sessions.contains_key(&gsid),
            "global readonly probe must NOT revive SQLite-persisted session"
        );

        let revived = send_command(&gsid, |reply| SessionCommand::Url { reply }).await;
        assert!(
            revived.is_ok(),
            "global working command (renew=true) must revive persistent session from SQLite: {revived:?}"
        );
        assert!(super::close_session_and_wait(&gsid).await);
    }
}
