//! Session state primitives: the id counter and idle/TTL constants, the
//! [`SessionError`] contract, the console ring drain, the console read
//! filter, and the session handle + snapshot persistence backends.
//! Split from the session module root (ARCHITECTURE.md P2); behavior
//! unchanged.
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::page::Page;

use super::commands::{SessionCommand, SessionEvent};

/// Monotonic counter for unique session IDs within a process.
pub(super) static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Parse the numeric suffix of a standard `s_<N>` session ID.
pub(super) fn parse_session_num(id: &str) -> Option<u64> {
    id.strip_prefix("s_")?.parse::<u64>().ok()
}

/// Monotonically advance `SESSION_COUNTER` to at least `min_next` so fresh IDs
/// stay strictly above previously allocated / restored IDs across restarts.
pub(super) fn advance_session_counter_to(min_next: u64) {
    if min_next > 1 {
        SESSION_COUNTER.fetch_max(min_next, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Default maximum idle time before a session is evicted. Overridable per
/// session at create time (ttl_secs, clamped 60..3600) — a long workflow
/// shouldn't lose its login state to the idle reaper mid-run.
pub(crate) const SESSION_TIMEOUT: Duration = Duration::from_secs(480); // 8 minutes

/// Ring buffer size for a session's console log (see the Console command).
const CONSOLE_RING_CAP: usize = 500;

/// Bounded per-session command channel capacity so flooding a slow/busy session
/// cannot grow RAM unboundedly. Explicit `Close` also raises `close_requested`
/// out-of-band so close preemption works even at full queue capacity.
pub(super) const SESSION_CMD_CAPACITY: usize = 512;

/// Snapshots older than this are dropped instead of revived — a login
/// re-injected days later is more surprise than service. Purged lazily on
/// revival attempts and in the eviction sweep.
pub(crate) const SNAPSHOT_MAX_AGE_SECS: i64 = 24 * 3600;

/// #88: budgets for the shutdown flush. Every live session is persisted
/// before the process exits, but a session stuck mid-command (navigation
/// deadline) must not hold the process past the supervisor's kill timeout —
/// it keeps whatever its last per-command snapshot held.
pub(crate) const SHUTDOWN_FLUSH_BUDGET: Duration = Duration::from_secs(60);
pub(crate) const PER_SESSION_FLUSH_BUDGET: Duration = Duration::from_secs(10);

/// Why a session command failed. An agent must be able to tell "the session
/// is gone — recreate it" from "this step failed — retry it" without parsing
/// prose, so every variant carries a machine-readable code when serialized.
#[derive(Debug, Clone)]
pub enum SessionError {
    /// Unknown id — never existed or already closed.
    NotFound(String),
    /// Idle past its TTL; the session was closed on this access.
    Expired(String),
    /// The session thread is gone (crashed or panicked).
    ThreadDied(String),
    /// The command itself failed inside a live session (selector miss,
    /// navigation failure, stance gate, ...). The session is still usable.
    Command(String),
    /// The evaluated script threw or a returned promise rejected. Distinct
    /// from [`SessionError::Command`] so agents can tell "my script is
    /// wrong" from "the tool refused"; the message carries the error name,
    /// message, throw position and first stack frame.
    Eval(String),
    /// The id exists but is a dormant shell — a snapshot the process
    /// registered at boot without running its page JS (hosted-incident
    /// 10-14: eager revive re-ran every leftover SPA on every restart).
    /// A read-only probe (screenshot/state) reports this instead of waking
    /// the page; any working command (navigate/eval/click/...) revives it.
    Dormant(String),
}

impl SessionError {
    pub fn code(&self) -> &'static str {
        match self {
            SessionError::NotFound(_) => "SESSION_NOT_FOUND",
            SessionError::Expired(_) => "SESSION_EXPIRED",
            SessionError::ThreadDied(_) => "SESSION_CRASHED",
            SessionError::Command(_) => "COMMAND_FAILED",
            SessionError::Eval(_) => "EVAL_ERROR",
            SessionError::Dormant(_) => "SESSION_DORMANT",
        }
    }

    pub fn to_value(&self) -> Value {
        let mut v = serde_json::json!({
            "code": self.code(),
            "message": self.to_string(),
        });
        if matches!(self, SessionError::NotFound(_) | SessionError::Expired(_)) {
            v["hint"] = Value::String("call session_create to recreate".to_string());
        }
        v
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::NotFound(m)
            | SessionError::Expired(m)
            | SessionError::ThreadDied(m)
            | SessionError::Command(m)
            | SessionError::Eval(m)
            | SessionError::Dormant(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<String> for SessionError {
    fn from(m: String) -> Self {
        SessionError::Command(m)
    }
}

/// A channel whose command never fails as a session error says so with
/// `Infallible` — its own failure rides inside the reply.
impl From<std::convert::Infallible> for SessionError {
    fn from(never: std::convert::Infallible) -> Self {
        match never {}
    }
}

// Serialized into tool responses via `json!({"error": e})` — the whole
// object, not a bare string.
impl Serialize for SessionError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

/// Move the engine's pending console calls into the session's ring buffer.
/// Called after every command so the queue drains regularly (a long
/// non-CDP session would otherwise grow it unboundedly) and by the Console
/// command itself.
pub(crate) fn drain_console(
    page: &mut Page,
    ring: &mut std::collections::VecDeque<Value>,
) -> Vec<(String, String, String)> {
    let calls = page.inner.take_pending_console_calls();
    if calls.is_empty() {
        return calls;
    }
    const MAX_CONSOLE_RING_TEXT_BYTES: usize = 16 * 1024;
    let ts_ms = crate::now_millis();
    let start = calls.len().saturating_sub(CONSOLE_RING_CAP);
    for (level, msg, log_url) in &calls[start..] {
        let bounded = if msg.len() > MAX_CONSOLE_RING_TEXT_BYTES {
            let mut cut = MAX_CONSOLE_RING_TEXT_BYTES;
            while cut > 0 && !msg.is_char_boundary(cut) {
                cut -= 1;
            }
            &msg[..cut]
        } else {
            msg.as_str()
        };
        ring.push_back(serde_json::json!({
            "ts_ms": ts_ms, "level": level, "text": bounded, "url": log_url,
        }));
    }
    while ring.len() > CONSOLE_RING_CAP {
        ring.pop_front();
    }
    calls
}

/// [`drain_console`], and the new entries go out to every subscriber —
/// the drain for everything that is not a command reply. A reply carries
/// its own console calls (the face needs them before its answer), so it
/// drains quietly; here nothing waits on the entries, they are pushed.
/// A subscriber whose receiver is gone is dropped.
/// Try to push one `SessionEvent` to a bounded subscriber channel. Returns
/// `false` ONLY when the receiver is closed so slow subscribers drop overflow
/// events rather than being permanently detached.
pub(crate) fn try_publish_event(sub: &mpsc::Sender<SessionEvent>, ev: SessionEvent) -> bool {
    match sub.try_send(ev) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => true,
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

pub(crate) fn drain_console_publish(
    page: &mut Page,
    ring: &mut std::collections::VecDeque<Value>,
    subs: &mut Vec<mpsc::Sender<SessionEvent>>,
) {
    let calls = drain_console(page, ring);
    if calls.is_empty() || subs.is_empty() {
        return;
    }
    subs.retain(|sub| {
        calls.iter().all(|(level, text, url)| {
            try_publish_event(
                sub,
                SessionEvent::Console {
                    level: level.clone(),
                    text: text.clone(),
                    url: url.clone(),
                },
            )
        })
    });
}

/// Passive per-session ring fed by `Page::on_response` to recover true HTTP
/// cache-hit flags (`from_cache`) and lossless non-ASCII wire bytes for
/// WebDriver BiDi `network.*` events and `network.getData`.
#[derive(Clone, Default)]
pub(crate) struct ResponseMetaRing {
    inner: std::sync::Arc<std::sync::Mutex<ResponseMetaRingState>>,
}

#[derive(Default)]
struct ResponseMetaRingState {
    entries: std::collections::VecDeque<CapturedRespMeta>,
    raw_by_req_id: std::collections::VecDeque<(String, Vec<u8>)>,
}

struct CapturedRespMeta {
    url: String,
    status: u16,
    from_cache: bool,
    consumed: bool,
    raw_body: Option<Vec<u8>>,
}

const MAX_RESP_META_ENTRIES: usize = 128;
const MAX_RAW_BODY_BY_REQ: usize = 64;

impl ResponseMetaRing {
    pub(crate) fn push(&self, url: &str, status: u16, from_cache: bool, raw_body: Option<Vec<u8>>) {
        if let Ok(mut st) = self.inner.lock() {
            if st.entries.len() >= MAX_RESP_META_ENTRIES {
                st.entries.pop_front();
            }
            st.entries.push_back(CapturedRespMeta {
                url: url.to_string(),
                status,
                from_cache,
                consumed: false,
                raw_body,
            });
        }
    }

    /// Reconcile drained `NetworkEvent` rows against observed wire/cache
    /// responses, setting `row.from_cache` and indexing any non-ASCII raw body
    /// under `row.request_id`.
    pub(crate) fn enrich_rows(&self, rows: &mut [diting::diting_browser::page::NetworkEvent]) {
        if rows.is_empty() {
            return;
        }
        let Ok(mut st) = self.inner.lock() else {
            return;
        };
        for row in rows.iter_mut() {
            let final_url = if !row.final_url.is_empty() {
                row.final_url.as_str()
            } else if let Some(last) = row.redirects.last() {
                last.url.as_str()
            } else {
                row.url.as_str()
            };
            let matched = st.entries.iter_mut().find(|e| {
                !e.consumed && e.status == row.status && (e.url == final_url || e.url == row.url)
            });
            if let Some(entry) = matched {
                entry.consumed = true;
                if entry.from_cache {
                    row.from_cache = true;
                }
                if let Some(raw) = entry.raw_body.take()
                    && !row.request_id.is_empty()
                {
                    let req_id = row.request_id.clone();
                    st.raw_by_req_id.retain(|(id, _)| id != &req_id);
                    if st.raw_by_req_id.len() >= MAX_RAW_BODY_BY_REQ {
                        st.raw_by_req_id.pop_front();
                    }
                    st.raw_by_req_id.push_back((req_id, raw));
                }
            }
        }
        while st.entries.front().is_some_and(|e| e.consumed) {
            st.entries.pop_front();
        }
    }

    pub(crate) fn get_raw_body(&self, request_id: &str) -> Option<Vec<u8>> {
        let st = self.inner.lock().ok()?;
        st.raw_by_req_id
            .iter()
            .rev()
            .find(|(id, _)| id == request_id)
            .map(|(_, b)| b.clone())
    }
}

/// Push the request rows nobody has claimed since `seen` to every
/// subscriber, and move `seen` past them. Only the idle pump calls this:
/// a face that must tell the rows in order (`NavigateCdp`) claims them
/// inside its own command instead.
pub(crate) fn publish_network(
    page: &mut Page,
    seen: &mut u64,
    subs: &mut Vec<mpsc::Sender<SessionEvent>>,
    capture: Option<&ResponseMetaRing>,
) {
    if subs.is_empty() {
        return;
    }
    let mut rows = page.inner.network_events_since(*seen);
    let Some(last) = rows.last().map(|row| row.seq) else {
        return;
    };
    *seen = last;
    if let Some(cap) = capture {
        cap.enrich_rows(&mut rows);
    }
    for row in &mut rows {
        if row.resource_type == "Fetch"
            && let Some((_, dest)) = row
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-dest"))
        {
            if dest.eq_ignore_ascii_case("image") {
                row.resource_type = "Image".to_string();
            } else if dest.eq_ignore_ascii_case("audio") || dest.eq_ignore_ascii_case("video") {
                row.resource_type = "Media".to_string();
            } else if dest.eq_ignore_ascii_case("track") {
                row.resource_type = "TextTrack".to_string();
            } else if dest.eq_ignore_ascii_case("font") {
                row.resource_type = "Font".to_string();
            }
        }
    }
    subs.retain(|sub| {
        rows.iter()
            .all(|row| try_publish_event(sub, SessionEvent::Network(Box::new(row.clone()))))
    });
}

/// Optional narrowing for a Console read (session tool + HTTP query share
/// this). All fields absent → the full ring comes back, newest last. `limit`
/// keeps the most recent N matches — with a rolling buffer that is the
/// useful end of the log.
#[derive(Clone, Debug, Default)]
pub struct ConsoleFilter {
    pub level: Option<String>,
    pub since_ts: Option<u64>,
    pub url_contains: Option<String>,
    pub limit: Option<usize>,
}

impl ConsoleFilter {
    pub(super) fn matches(&self, entry: &Value) -> bool {
        if let Some(level) = &self.level {
            let hit = entry
                .get("level")
                .and_then(|v| v.as_str())
                .map(|s| s.eq_ignore_ascii_case(level))
                .unwrap_or(false);
            if !hit {
                return false;
            }
        }
        if let Some(since) = self.since_ts {
            let hit = entry
                .get("ts_ms")
                .and_then(|v| v.as_u64())
                .map(|t| t >= since)
                .unwrap_or(false);
            if !hit {
                return false;
            }
        }
        if let Some(needle) = &self.url_contains {
            let hit = entry
                .get("url")
                .and_then(|v| v.as_str())
                .map(|u| u.contains(needle.as_str()))
                .unwrap_or(false);
            if !hit {
                return false;
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Session handle
// ---------------------------------------------------------------------------

/// #195: sender-side shared state between [`BrowserSession`] and its actor.
///
/// Holds two lock-free / short-lock fast paths so callers never block behind a
/// busy V8 turn or an in-flight navigation:
/// 1. `live_url`: always-current page URL published by the session actor after
///    initial load, navigations, redirects, and same-document `pushState` moves.
///    `GET /sessions` and `GET /session/list` read this directly in O(1) without
///    entering the actor channel (no 250ms timeouts, no `url: null` under load,
///    and no background-tab wakeups).
/// 2. Pre-navigation `in_flight` + `state` (with `screenshot` feature): parse-time
///    synchronous JS can hold the session's V8 thread for seconds — the sender
///    side (`SessionManager::nav_frame_answer`) answers default-shape screenshot
///    polls from this snapshot without ever entering the channel. Chrome's frame
///    contract is unchanged: the old frame is what the browser shows until the
///    new document commits.
pub(crate) struct NavFrameShared {
    /// Latest known URL of this session, readable lock-free by listing routes
    /// even while V8 or a sibling context on the same shared worker is busy.
    live_url: std::sync::RwLock<String>,
    /// Current #70 background timer level (`0` foreground, `1` 1Hz, `2` 1/min),
    /// published by the actor for lock-free observability and regression tests.
    timer_background: std::sync::atomic::AtomicU8,
    /// Current `SharedIsolate` realm id (`0` before JS runtime init or standalone),
    /// published by `SessionActor::sync_isolate_handle` so zombie attribution
    /// targets the offending realm rather than innocent siblings on the worker.
    realm_id: std::sync::atomic::AtomicU64,
    /// True while a navigation owns the page (raised before the load
    /// starts, lowered after it lands or fails).
    pub(super) in_flight: std::sync::atomic::AtomicBool,
    /// The pre-navigation URL + band frame, replaced on every navigation.
    /// Senders clone the Arc out under a short lock — no PNG copy per poll.
    #[cfg(feature = "screenshot")]
    pub(super) state: std::sync::Mutex<std::sync::Arc<NavFrameSnapshot>>,
}

impl Default for NavFrameShared {
    fn default() -> Self {
        Self::with_initial_url(None)
    }
}

/// One published pre-navigation frame: the page's URL at the moment the
/// navigation started plus the last band-frame cache entry (#189) — the
/// same pair the #193 in-arm serve reads from the page directly.
#[cfg(feature = "screenshot")]
#[derive(Default)]
pub(super) struct NavFrameSnapshot {
    pub(super) url: String,
    pub(super) frame: Option<crate::page::BandFrameCache>,
}

impl NavFrameShared {
    pub(super) fn with_initial_url(url: Option<&str>) -> Self {
        let initial = url
            .filter(|u| !u.is_empty())
            .unwrap_or("about:blank")
            .to_string();
        Self {
            live_url: std::sync::RwLock::new(initial),
            timer_background: std::sync::atomic::AtomicU8::new(0),
            realm_id: std::sync::atomic::AtomicU64::new(0),
            in_flight: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "screenshot")]
            state: std::sync::Mutex::new(std::sync::Arc::new(NavFrameSnapshot::default())),
        }
    }

    pub(super) fn set_timer_background(&self, level: u8) {
        self.timer_background
            .store(level, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn set_realm_id(&self, id: u64) {
        self.realm_id
            .store(id, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn realm_id(&self) -> u64 {
        self.realm_id.load(std::sync::atomic::Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn timer_background(&self) -> u8 {
        self.timer_background
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn set_live_url(&self, url: &str) {
        let next = if url.is_empty() { "about:blank" } else { url };
        {
            let guard = self.live_url.read().unwrap_or_else(|e| e.into_inner());
            if guard.as_str() == next {
                return;
            }
        }
        let mut guard = self.live_url.write().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.push_str(next);
    }

    pub(super) fn live_url(&self) -> String {
        self.live_url
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Publish the pre-navigation state and mark the navigation in flight.
    /// Must run before the load starts — from that point the V8 thread may
    /// sit inside synchronous page JS, beyond the actor's reach.
    #[cfg(feature = "screenshot")]
    pub(super) fn begin(&self, url: String, frame: Option<crate::page::BandFrameCache>) {
        *self.state.lock().expect("nav frame lock") =
            std::sync::Arc::new(NavFrameSnapshot { url, frame });
        self.in_flight
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The load is over (landed or failed) — sender-side old-frame answers
    /// stand down, polls go through the channel again, and the pre-navigation
    /// PNG buffer is released immediately instead of staying pinned until the
    /// next navigation.
    pub(super) fn end(&self) {
        self.in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        #[cfg(feature = "screenshot")]
        if let Ok(mut guard) = self.state.lock() {
            *guard = std::sync::Arc::new(NavFrameSnapshot::default());
        }
    }
}

pub(super) struct BrowserSession {
    pub(super) cmd_tx: mpsc::Sender<SessionCommand>,
    pub(super) close_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) close_notify: std::sync::Arc<tokio::sync::Notify>,
    pub(super) last_active: Instant,
    pub(super) timeout: Duration,
    /// keepalive sessions are exempt from the idle reaper — a long workflow
    /// with SSH/DB queries between browser steps must not lose its login
    /// state (real-device feedback ③). Lives until session_close or exit.
    pub(super) keepalive: bool,
    /// Remembered so session_clone can reproduce the egress path (a login
    /// behind a proxy breaks when the clone egresses directly).
    pub(super) use_proxy: bool,
    /// True when caller explicitly passed `use_proxy: false`: disables
    /// `diting_net::hedge` failover to env proxy so domestic single-session
    /// cookies never mix direct CN and proxy egress IPs.
    pub(super) strict_direct: bool,
    /// Login state (cookies + web storage + viewport + dialog policy) is
    /// snapshotted to the local store after every command, and the session
    /// revives under the same id from that snapshot after an idle eviction
    /// or a process restart (feedback ③). `session_close` drops the snapshot.
    pub(super) persistent: bool,
    /// Named login identity this session runs as (account.rs): `(owner,
    /// name)`. An account session builds its browser on the account's
    /// private jar and writes its state back to the account store after
    /// every command — the per-session snapshot/revive path is for
    /// anonymous sessions; for account sessions the account IS the
    /// persistence (a new session_create {account} picks up the warm jar).
    pub(super) account: Option<(String, String)>,
    /// #195: shared with this session's thread — see [`NavFrameShared`].
    /// Holds the always-current live URL for O(1) session listings and the
    /// pre-navigation screenshot snapshot while a navigation holds V8.
    pub(super) nav_frame: std::sync::Arc<NavFrameShared>,
    /// The session thread's id — the key of the engine's zombie verdict
    /// (`diting::diting_js::runtime::is_zombie_thread`).
    pub(super) thread: std::thread::ThreadId,
    /// Numeric worker pool slot ID (`diting-iso-w{worker_id}`), exposed in
    /// logs and `/session/list` so native thread samples map 1:1 to sessions.
    pub(super) worker_id: u64,
    /// Last time a snapshot was captured for this session (drives debounced
    /// incremental crash-recovery snapshots for non-persistent sessions).
    pub(super) last_snapshot_at: Option<Instant>,
    /// True for CDP browser-context sessions using custom isolated jars/caches
    /// (ephemeral tabs that must not leak into `session_snapshots`).
    pub(super) cdp_context: bool,
    /// Set to `true` only when this session is closed with `drop_snapshot = true`
    /// (explicit close or non-persistent eviction), never on persistent idle/LRU/
    /// zombie eviction — prevents in-flight unlocked writes from deleting
    /// persistent snapshots on eviction while still honoring explicit close.
    pub(super) drop_snapshot_on_close: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Per-session async mutex serializing unlocked snapshot captures and writes
    /// so concurrent commands cannot overwrite newer state with older snapshots.
    pub(super) persist_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// Number of consecutive zombie-worker evictions/revivals this account
    /// session has experienced (caps infinite thread-leak loops on poisoned URLs).
    pub(super) zombie_revives: u8,
}

impl BrowserSession {
    pub(super) fn is_expired(&self) -> bool {
        !self.keepalive && self.last_active.elapsed() > self.timeout
    }
}

/// A snapshot registered at boot WITHOUT running its page JS
/// (hosted-incident 10-14): the old eager revive re-navigated every
/// leftover keepalive/persistent SPA on every restart, and one heavy page
/// per boot was enough to wedge the fresh process (8129 / #224 class). A
/// dormant shell lists the session under its old id and keeps the idle
/// clock honest, but holds no thread — the first working command
/// (navigate/eval/click/...) promotes it via the normal snapshot revive;
/// read-only probes (screenshot/state) get [`SessionError::Dormant`].
pub(crate) struct DormantSession {
    pub(super) url: Option<String>,
    pub(super) keepalive: bool,
    pub(super) persistent: bool,
    pub(super) timeout: Duration,
    pub(super) last_active: Instant,
    /// Present when this shell preserves an authenticated account window (e.g.
    /// after a zombie-worker eviction) so the next working command revives it
    /// on a fresh dedicated worker directly from the account store.
    pub(super) account: Option<(String, String)>,
    pub(super) use_proxy: bool,
    pub(super) strict_direct: bool,
    pub(super) zombie_revives: u8,
}

impl DormantSession {
    pub(super) fn is_expired(&self) -> bool {
        !self.keepalive && self.last_active.elapsed() > self.timeout
    }
}

/// Where persistent-session snapshots live. Production delegates to the
/// local SQLite store (store.rs); tests inject a shared in-memory map — two
/// managers holding one Arc simulate a process restart.
#[derive(Clone)]
#[cfg_attr(not(test), allow(dead_code))] // Memory is only constructed in tests
pub(super) enum SnapshotStore {
    Global,
    Memory(std::sync::Arc<std::sync::Mutex<HashMap<String, (String, i64)>>>),
}

impl SnapshotStore {
    pub(super) fn save(&self, id: &str, snapshot: &str) {
        match self {
            SnapshotStore::Global => {
                if let Err(e) = crate::store::save_session_snapshot(id, snapshot) {
                    tracing::debug!("session snapshot save failed: {e}");
                }
            }
            SnapshotStore::Memory(m) => {
                let now = crate::now_secs() as i64;
                m.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(id.to_string(), (snapshot.to_string(), now));
            }
        }
    }

    pub(super) fn load(&self, id: &str) -> Option<(String, i64)> {
        match self {
            SnapshotStore::Global => crate::store::load_session_snapshot(id),
            SnapshotStore::Memory(m) => m
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(id)
                .cloned(),
        }
    }

    pub(super) fn delete(&self, id: &str) {
        match self {
            SnapshotStore::Global => {
                crate::store::delete_session_snapshot(id);
            }
            SnapshotStore::Memory(m) => {
                m.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(id);
            }
        }
    }

    pub(super) fn purge(&self, max_age_secs: i64) {
        match self {
            SnapshotStore::Global => crate::store::purge_session_snapshots(max_age_secs),
            SnapshotStore::Memory(m) => {
                let now = crate::now_secs() as i64;
                m.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|_, (_, at)| now - *at <= max_age_secs);
            }
        }
    }

    /// Every snapshot id in the store, most recently saved first — startup
    /// restore (#88) enumerates the fleet the previous process flushed.
    pub(super) fn ids(&self) -> Vec<String> {
        match self {
            SnapshotStore::Global => crate::store::list_session_snapshot_ids(),
            SnapshotStore::Memory(m) => {
                let mut ids: Vec<String> = m
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .keys()
                    .cloned()
                    .collect();
                ids.sort();
                ids
            }
        }
    }

    pub(super) fn load_counter_watermark(&self) -> u64 {
        match self {
            SnapshotStore::Global => crate::store::load_session_counter_watermark(),
            SnapshotStore::Memory(m) => m
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .keys()
                .filter_map(|id| parse_session_num(id))
                .max()
                .map_or(1, |n| n.saturating_add(1)),
        }
    }

    pub(super) fn bump_counter_watermark(&self, next: u64) {
        if let SnapshotStore::Global = self {
            crate::store::bump_session_counter_watermark(next);
        }
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use std::sync::atomic::Ordering;

    use super::NavFrameShared;
    use crate::page::BandFrameCache;

    #[test]
    fn nav_frame_end_clears_cached_png_and_url() {
        let shared = NavFrameShared::default();
        shared.begin(
            "https://example.com/before".to_string(),
            Some(BandFrameCache {
                sig: (1, 2, 3, 4, 0.0, 0.0, 1280.0, 800.0, 1.0),
                width: 1280,
                height: 800,
                png: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
            }),
        );
        assert!(shared.in_flight.load(Ordering::Acquire));
        {
            let snap = shared.state.lock().unwrap().clone();
            assert_eq!(snap.url, "https://example.com/before");
            assert!(snap.frame.is_some());
        }

        shared.end();

        assert!(!shared.in_flight.load(Ordering::Acquire));
        let snap = shared.state.lock().unwrap().clone();
        assert!(snap.url.is_empty());
        assert!(snap.frame.is_none());
    }

    #[test]
    fn nav_frame_shared_tracks_live_url_lock_free() {
        let shared = NavFrameShared::with_initial_url(Some("https://fxg.jinritemai.com/products"));
        assert_eq!(shared.live_url(), "https://fxg.jinritemai.com/products");

        shared.set_live_url("https://fxg.jinritemai.com/products?page=2");
        assert_eq!(
            shared.live_url(),
            "https://fxg.jinritemai.com/products?page=2"
        );

        // Empty strings normalize to about:blank; default starts on about:blank.
        shared.set_live_url("");
        assert_eq!(shared.live_url(), "about:blank");
        assert_eq!(NavFrameShared::default().live_url(), "about:blank");
    }

    #[test]
    fn response_meta_ring_enriches_from_cache_and_raw_non_ascii_body() {
        let ring = super::ResponseMetaRing::default();
        let raw = vec![0xc3, 0x28, 0xff];
        ring.push("https://example.com/cached", 200, true, Some(raw.clone()));
        ring.push("https://example.com/cached", 200, false, None);

        let mut rows = vec![
            diting::diting_browser::page::NetworkEvent {
                seq: 1,
                nav: 0,
                request_id: "req-1".to_string(),
                url: "https://example.com/cached".to_string(),
                method: "GET".to_string(),
                resource_type: "Fetch".to_string(),
                status: 200,
                headers: Default::default(),
                response_headers: Default::default(),
                body_size: 3,
                timestamp: 0.0,
                error: None,
                failure: None,
                final_url: "https://example.com/cached".to_string(),
                redirects: Vec::new(),
                started: None,
                from_cache: false,
                post_data: None,
            },
            diting::diting_browser::page::NetworkEvent {
                seq: 2,
                nav: 0,
                request_id: "req-2".to_string(),
                url: "https://example.com/cached".to_string(),
                method: "GET".to_string(),
                resource_type: "Fetch".to_string(),
                status: 200,
                headers: Default::default(),
                response_headers: Default::default(),
                body_size: 0,
                timestamp: 0.0,
                error: None,
                failure: None,
                final_url: "https://example.com/cached".to_string(),
                redirects: Vec::new(),
                started: None,
                from_cache: false,
                post_data: None,
            },
        ];

        ring.enrich_rows(&mut rows);
        assert!(rows[0].from_cache);
        assert!(!rows[1].from_cache);
        assert_eq!(ring.get_raw_body("req-1").as_deref(), Some(raw.as_slice()));
        assert!(ring.get_raw_body("req-2").is_none());
    }
}
