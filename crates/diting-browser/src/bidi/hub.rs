//! Core W3C WebDriver BiDi hub state, session/context lifecycle, event fanout,
//! and Classic WebDriver <-> BiDi bridge hooks.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await` (`send_command`,
//! `SESSIONS.lock`, `close_session_and_wait`). Rule R4: document-start preload
//! scripts are owned by `diting_page::Page`; this hub keeps only BiDi metadata
//! (`bidi_init_scripts`) and delegates execution via `PageOp::AddInitScript` /
//! `PageOp::RemoveInitScript`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::HeaderMap;
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, mpsc, watch};

use crate::context_registry::BrowserContextRegistry;
use crate::session::close_session_and_wait;

pub(crate) use super::classic_bridge::{
    attach_classic_session, attach_classic_window, detach_classic_session, detach_classic_window,
    emit_classic_console_calls, emit_classic_nav_event, parse_accept_insecure_certs,
    parse_unhandled_prompt_behavior, parse_web_socket_url_requested,
};
use super::envelope::{BidiError, event_frame};
pub(crate) use super::lifecycle::{
    build_armed_context_slot, close_bidi_context, close_bidi_session, create_bidi_context,
    emit_console_calls, install_bidi_init_script_on_context, resolve_context, resolve_target,
    resolve_user_context_jar, teardown_context_slot,
};

pub(crate) const MAX_BIDI_SESSIONS: usize = 64;
pub(crate) const MAX_BIDI_TOTAL_CONTEXTS: usize = 48;
pub(crate) const BIDI_OUTBOX_CAPACITY: usize = 4096;
pub(crate) const DEFAULT_USER_CONTEXT: &str = "default";

/// Non-blocking bounded delivery for one BiDi event frame. Drops overflow
/// frames cleanly with a warning rather than allowing unbounded memory growth
/// on slow WebSocket clients (P1-12).
pub(crate) fn try_send_outbox(outbox: &mpsc::Sender<String>, frame: String) -> bool {
    match outbox.try_send(frame) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            tracing::warn!(
                capacity = BIDI_OUTBOX_CAPACITY,
                "BiDi client outbox full; dropping event frame for slow client"
            );
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => false,
    }
}

pub(crate) type BidiHub = Arc<Mutex<BidiHubState>>;
pub(crate) type PendingFetchMap = Arc<StdMutex<HashMap<String, BidiPendingFetch>>>;
pub(crate) type PendingDialogSlot = Arc<StdMutex<Option<BidiPendingDialog>>>;

/// One subscription registered by a BiDi WebSocket client via `session.subscribe`.
#[derive(Debug, Clone)]
pub(crate) struct BidiSubscription {
    #[allow(dead_code)] // Retained alongside map key for diagnostics.
    pub id: String,
    pub events: Vec<String>,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
}

/// One connected WebSocket client attached to a BiDi session.
pub(crate) struct BidiClient {
    #[allow(dead_code)] // Retained alongside map key for client diagnostics.
    pub id: u64,
    pub outbox: mpsc::Sender<String>,
    pub subscriptions: HashMap<String, BidiSubscription>,
}

/// W3C BiDi `network.UrlPattern` representation (`string` or structured `pattern`).
#[derive(Debug, Clone)]
pub(crate) enum BidiUrlPattern {
    String(String),
    Pattern {
        protocol: Option<String>,
        hostname: Option<String>,
        port: Option<String>,
        pathname: Option<String>,
        search: Option<String>,
    },
}

/// Network intercept rule installed via `network.addIntercept`.
#[derive(Debug, Clone)]
pub(crate) struct BidiNetworkIntercept {
    pub id: String,
    pub phases: Vec<String>,
    pub contexts: Option<Vec<String>>,
    pub url_patterns: Vec<BidiUrlPattern>,
}

/// BiDi metadata for a `script.addPreloadScript` registration.
/// Execution is owned by `diting_page::Page` via `PageOp::AddInitScript` /
/// `PageOp::RemoveInitScript` (Rule R4).
#[derive(Debug, Clone)]
pub(crate) struct BidiInitScript {
    pub id: String,
    pub engine_script_ids: HashMap<String, String>,
    #[allow(dead_code)] // Retained registration metadata for diagnostics.
    pub function_decl: String,
    #[allow(dead_code)] // Retained registration metadata for diagnostics.
    pub arguments: Vec<Value>,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
    #[allow(dead_code)] // Retained registration metadata for diagnostics.
    pub sandbox: Option<String>,
    pub compiled_source: String,
    pub needs_priv: bool,
}

/// Off-actor pending intercepted request waiting for `network.continueRequest` /
/// `continueResponse` / `provideResponse` / `failRequest` / `continueWithAuth`.
pub(crate) struct BidiPendingFetch {
    #[allow(dead_code)] // Retained alongside map key for diagnostics.
    pub request_id: String,
    pub context_id: String,
    pub phase: String,
    #[allow(dead_code)] // Matched intercept ids recorded at pause time.
    pub intercepts: Vec<String>,
    pub request: diting::diting_net::InterceptedRequest,
}

/// Off-actor pending JavaScript dialog waiting for `browsingContext.handleUserPrompt`.
pub(crate) struct BidiPendingDialog {
    pub kind: String,
    #[allow(dead_code)] // Dialog text recorded at pause time.
    pub message: String,
    #[allow(dead_code)] // Prompt default value recorded at pause time.
    pub default_prompt: String,
    pub resolver: std::sync::mpsc::SyncSender<(bool, Option<String>)>,
}

/// One discovered child `<iframe>` browsing context registered by `getTree`.
#[derive(Debug, Clone)]
pub(crate) struct BidiChildFrame {
    pub frame_id: String,
    pub parent_context_id: String,
    pub top_context_id: String,
    pub user_context: String,
    pub url: String,
    pub realm_id: String,
    pub sandbox_realms: HashMap<String, String>,
    /// In-flight child iframe navigation `(nav_id, target_url, from_cmd)`.
    pub pending_nav: Option<(String, String, bool)>,
}

/// Virtual headless client window state for `browser.getClientWindows` / `setClientWindowState`.
#[derive(Debug, Clone)]
pub(crate) struct BidiClientWindow {
    pub id: String,
    pub active: bool,
    pub state: String,
    pub x: i64,
    pub y: i64,
    pub width: u64,
    pub height: u64,
}

/// Network body data collector registered via `network.addDataCollector`.
#[derive(Debug, Clone)]
pub(crate) struct BidiDataCollector {
    pub id: String,
    pub data_types: Vec<String>,
    pub max_encoded_data_size: u64,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
}

/// Collected network payload stored for `network.getData` / `disownData`.
#[derive(Debug, Clone)]
pub(crate) struct BidiCollectedBody {
    pub collector_ids: Vec<String>,
    #[allow(dead_code)] // Retained provenance metadata for diagnostics.
    pub context_id: String,
    #[allow(dead_code)] // Retained provenance metadata for diagnostics.
    pub user_context: String,
    #[allow(dead_code)] // Retained alongside map key for diagnostics.
    pub data_type: String,
    pub body: Vec<u8>,
    #[allow(dead_code)] // Retained encoding classification metadata.
    pub is_utf8: bool,
}

/// Extensible per-session state for BiDi domains (child frames, client windows,
/// extra headers, network data collectors, download behavior, event buffers).
#[derive(Default)]
pub(crate) struct BidiSessionExtras {
    pub child_frames: HashMap<String, BidiChildFrame>,
    pub client_windows: HashMap<String, BidiClientWindow>,
    pub client_window_order: Vec<String>,
    pub download_behavior_global: Option<Value>,
    pub download_behavior_by_uc: HashMap<String, Value>,
    pub extra_headers_global: Vec<(String, String)>,
    pub extra_headers_by_uc: HashMap<String, Vec<(String, String)>>,
    pub extra_headers_by_ctx: HashMap<String, Vec<(String, String)>>,
    pub data_collectors: HashMap<String, BidiDataCollector>,
    pub collected_data: HashMap<String, BidiCollectedBody>,
    /// FIFO insertion order of keys in `collected_data` for bounded byte eviction.
    pub collected_data_order: VecDeque<String>,
    /// Aggregate payload bytes currently retained in `collected_data`.
    pub collected_data_bytes: usize,
    pub log_buffer: Vec<(String, String, Value)>,
    pub uc_accept_insecure: HashMap<String, bool>,
    pub uc_unhandled_prompt: HashMap<String, Value>,
    pub screencasts: HashMap<String, super::screencast::BidiScreencast>,
    /// Weak back-reference to Classic `WdHub` for upgraded (`webSocketUrl: true`)
    /// sessions so BiDi-created/closed tabs sync into Classic `window/handles`.
    pub classic_wd: Option<crate::webdriver::WdHubWeak>,
    /// Per-userContext RFC 7234 cacheability mirror (`url -> expires_at`) used to
    /// project accurate `fromCache` flags on BiDi network response events.
    pub http_cache_mirror: HashMap<String, HashMap<String, std::time::Instant>>,
    /// Most recent committed navigation UUID per child `<iframe>` context id
    /// (used for `document.open()` / `document.close()` lifecycle events).
    pub child_frame_last_nav: HashMap<String, String>,
}

/// One step in a top-level browsing context's joint session history (tracking
/// both top-level document/fragment transitions and child `<iframe>` navigations).
#[derive(Debug, Clone)]
pub(crate) struct JointHistoryStep {
    pub top_url: String,
    pub top_doc_epoch: u64,
    pub top_hist_idx: usize,
    pub frame_urls: BTreeMap<String, String>,
}

/// Per-context UI/window, navigation barrier, and joint-history metadata.
#[derive(Debug, Clone, Default)]
pub(crate) struct BidiContextMeta {
    pub client_window: String,
    pub active: bool,
    pub original_opener: Option<String>,
    pub last_sd_url: String,
    pub last_sd_ts_ms: u64,
    pub coep_require_corp: bool,
    pub pending_download_nav: Option<String>,
    pub download_done: Arc<Notify>,
    pub nav_seq: u64,
    pub pending_deferred_load: bool,
    pub pending_deferred_nav_id: Option<String>,
    pub pending_inflight_iframes: bool,
    pub pending_parser_media: bool,
    pub top_doc_epoch: u64,
    pub joint_history: Vec<JointHistoryStep>,
    pub joint_history_idx: usize,
    pub initial_about_blank_frames: HashSet<String>,
    /// Effective per-context HTTP cache bypass state (`network.setCacheBehavior`).
    pub cache_bypass: bool,
    /// Most recent committed navigation UUID for this top-level context.
    pub last_nav_id: String,
}

/// One top-level BiDi browsing context mapped 1:1 to a Diting engine session
/// (and Classic WebDriver window handle when backed by Classic WebDriver).
pub(crate) struct BidiContextSlot {
    pub context_id: String,
    pub engine_session: String,
    pub user_context: String,
    pub url: String,
    pub title: String,
    pub realm_id: String,
    pub sandbox_realms: HashMap<String, String>,
    pub nav_commit_in_flight: Arc<watch::Sender<bool>>,
    pub nav_barrier: Arc<Notify>,
    pub pending_fetches: Arc<StdMutex<HashMap<String, BidiPendingFetch>>>,
    pub pending_dialog: Arc<StdMutex<Option<BidiPendingDialog>>>,
    pub fetch_armed: bool,
    pub pressed_keys: Vec<String>,
    pub pressed_buttons: Vec<u32>,
    pub push_task: Option<tokio::task::JoinHandle<()>>,
    pub dialog_task: Option<tokio::task::JoinHandle<()>>,
    pub fetch_task: Option<tokio::task::JoinHandle<()>>,
    pub meta: BidiContextMeta,
}

impl Drop for BidiContextSlot {
    fn drop(&mut self) {
        self.nav_barrier.notify_waiters();
        if let Some(h) = self.push_task.take() {
            h.abort();
        }
        if let Some(h) = self.dialog_task.take() {
            h.abort();
        }
        if let Some(h) = self.fetch_task.take() {
            h.abort();
        }
    }
}

/// Cloned lock-free handle to one browsing context for async domain commands.
#[derive(Clone)]
pub(crate) struct BidiContextRef {
    pub context_id: String,
    pub top_context_id: String,
    pub frame_id: Option<String>,
    pub engine_session: String,
    pub user_context: String,
    pub url: String,
    #[allow(dead_code)] // Snapshot field retained for context handle completeness.
    pub title: String,
    #[allow(dead_code)] // Snapshot field retained for context handle completeness.
    pub realm_id: String,
    pub nav_commit_in_flight: Arc<watch::Sender<bool>>,
    pub nav_barrier: Arc<Notify>,
    #[allow(dead_code)] // Snapshot field retained for off-actor fetch access.
    pub pending_fetches: Arc<StdMutex<HashMap<String, BidiPendingFetch>>>,
    pub pending_dialog: Arc<StdMutex<Option<BidiPendingDialog>>>,
}

/// Resolved `script.Target` (`{ context, sandbox? }` or `{ realm }`).
#[derive(Clone, Debug)]
pub(crate) struct BidiTargetRef {
    pub context_id: String,
    pub top_context_id: String,
    pub frame_id: Option<String>,
    pub engine_session: String,
    pub user_context: String,
    pub realm_id: String,
    pub sandbox: Option<String>,
}

/// One WebDriver BiDi session (either standalone via `session.new` or upgraded
/// from Classic `POST /session` with `webSocketUrl: true`).
pub(crate) struct BidiSession {
    #[allow(dead_code)] // Retained alongside map key for diagnostics.
    pub id: String,
    pub is_standalone: bool,
    pub default_user_context: String,
    /// BiDi `userContext` id -> key in `BidiHubState::contexts_reg`.
    pub user_contexts: HashMap<String, String>,
    /// BiDi `context` id (== Classic window handle) -> context slot.
    pub contexts: HashMap<String, BidiContextSlot>,
    pub context_order: Vec<String>,
    pub clients: HashMap<u64, BidiClient>,
    pub intercepts: HashMap<String, BidiNetworkIntercept>,
    pub bidi_init_scripts: HashMap<String, BidiInitScript>,
    pub accept_insecure_certs: bool,
    pub unhandled_prompt_behavior: Value,
    pub cache_behavior_global: String,
    pub extras: BidiSessionExtras,
}

#[derive(Default)]
pub(crate) struct BidiHubState {
    pub sessions: HashMap<String, BidiSession>,
    pub contexts_reg: BrowserContextRegistry,
    pub next_client_id: u64,
    pub next_script_id: u64,
    pub next_sub_id: u64,
    pub in_flight_sessions: Arc<AtomicUsize>,
    pub in_flight_contexts: Arc<AtomicUsize>,
    /// Live WebSocket connections (both pre-session standalone sockets and
    /// attached session sockets) counted once per socket via [`BidiClientPermit`].
    pub active_ws_clients: Arc<AtomicUsize>,
}

/// RAII connection permit counting every BiDi WebSocket socket (including
/// pre-session standalone sockets before `session.new`) against `MAX_BIDI_CLIENTS`
/// without double-counting once the socket attaches to a session (P1-12).
pub(crate) struct BidiClientPermit {
    counter: Arc<AtomicUsize>,
}

impl BidiClientPermit {
    pub(crate) fn try_acquire(state: &BidiHubState, max_clients: usize) -> Option<Self> {
        // Also respect any attached clients injected directly without WS upgrade
        // (e.g., synthetic tests), while avoiding double-counting normal sockets
        // whose permit is already reflected in `active_ws_clients`.
        let attached: usize = state.sessions.values().map(|s| s.clients.len()).sum();
        if attached >= max_clients {
            return None;
        }
        let mut cur = state.active_ws_clients.load(Ordering::Acquire);
        loop {
            if cur >= max_clients {
                return None;
            }
            match state.active_ws_clients.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(&state.active_ws_clients),
                    });
                }
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for BidiClientPermit {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

impl BidiHubState {
    pub(crate) fn alloc_client_id(&mut self) -> u64 {
        self.next_client_id = self.next_client_id.wrapping_add(1).max(1);
        self.next_client_id
    }

    pub(crate) fn alloc_sub_id(&mut self) -> String {
        self.next_sub_id = self.next_sub_id.wrapping_add(1);
        uuid::Uuid::new_v4().to_string()
    }

    pub(crate) fn alloc_script_id(&mut self) -> String {
        self.next_script_id = self.next_script_id.wrapping_add(1);
        format!("script-{}", self.next_script_id)
    }

    pub(crate) fn total_contexts(&self) -> usize {
        self.sessions.values().map(|s| s.contexts.len()).sum()
    }
}

/// RAII reservation guard for concurrent session/context creations.
pub(crate) struct BidiQuotaGuard {
    sessions: Option<Arc<AtomicUsize>>,
    contexts: Arc<AtomicUsize>,
}

impl BidiQuotaGuard {
    pub(crate) fn reserve_session_and_context(guard: &BidiHubState) -> Result<Self, BidiError> {
        let cur_sessions = guard
            .sessions
            .len()
            .saturating_add(guard.in_flight_sessions.load(Ordering::Acquire));
        let cur_contexts = guard
            .total_contexts()
            .saturating_add(guard.in_flight_contexts.load(Ordering::Acquire));
        if cur_sessions >= MAX_BIDI_SESSIONS || cur_contexts >= MAX_BIDI_TOTAL_CONTEXTS {
            return Err(BidiError::session_not_created(
                "maximum WebDriver BiDi sessions reached",
            ));
        }
        guard.in_flight_sessions.fetch_add(1, Ordering::AcqRel);
        guard.in_flight_contexts.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            sessions: Some(Arc::clone(&guard.in_flight_sessions)),
            contexts: Arc::clone(&guard.in_flight_contexts),
        })
    }

    pub(crate) fn reserve_context(guard: &BidiHubState) -> Result<Self, BidiError> {
        let cur_contexts = guard
            .total_contexts()
            .saturating_add(guard.in_flight_contexts.load(Ordering::Acquire));
        if cur_contexts >= MAX_BIDI_TOTAL_CONTEXTS {
            return Err(BidiError::unknown_error(
                "maximum WebDriver BiDi browsing contexts reached",
            ));
        }
        guard.in_flight_contexts.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            sessions: None,
            contexts: Arc::clone(&guard.in_flight_contexts),
        })
    }
}

impl Drop for BidiQuotaGuard {
    fn drop(&mut self) {
        if let Some(ref s) = self.sessions {
            s.fetch_sub(1, Ordering::AcqRel);
        }
        self.contexts.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cancellation-safe engine-session guard: if an async creator is dropped
/// before committing into `BidiHubState`, spawns `close_session_and_wait`.
pub(crate) struct BidiEngineCancelGuard(Option<String>);

impl BidiEngineCancelGuard {
    pub(crate) fn new(engine: String) -> Self {
        Self(Some(engine))
    }

    pub(crate) fn disarm(&mut self) -> Option<String> {
        self.0.take()
    }
}

impl Drop for BidiEngineCancelGuard {
    fn drop(&mut self) {
        if let Some(eng) = self.0.take() {
            tokio::spawn(async move {
                close_session_and_wait(&eng).await;
            });
        }
    }
}

/// Current Unix epoch time in milliseconds (W3C BiDi `timestamp` format).
pub(crate) fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn new_context_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub(crate) fn new_realm_id() -> String {
    format!("realm-{}", uuid::Uuid::new_v4().simple())
}

pub(crate) fn host_of(headers: &HeaderMap) -> String {
    headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && crate::host_guard::parse_host_part(s).is_some())
        .unwrap_or("127.0.0.1:8089")
        .to_string()
}

/// Serialize a `BidiContextSlot` as W3C BiDi `browsingContext.Info` with explicit `children`.
pub(crate) fn context_info_with_children(slot: &BidiContextSlot, children: Value) -> Value {
    let cw = if slot.meta.client_window.is_empty() {
        slot.context_id.as_str()
    } else {
        slot.meta.client_window.as_str()
    };
    json!({
        "context": slot.context_id,
        "url": slot.url,
        "userContext": slot.user_context,
        "parent": Value::Null,
        "children": children,
        "originalOpener": slot.meta.original_opener,
        "clientWindow": cw,
    })
}

/// Serialize a `BidiContextSlot` as W3C BiDi `browsingContext.Info`.
pub(crate) fn context_info_json(slot: &BidiContextSlot) -> Value {
    context_info_with_children(slot, json!([]))
}

/// Build W3C BiDi `script.WindowRealmInfo` JSON for a browsing context's realm.
pub(crate) fn realm_info_json(slot: &BidiContextSlot, sandbox: Option<&str>) -> Value {
    let origin = diting::whatwg_url_origin_str(&slot.url).unwrap_or_else(|| "null".to_string());
    let realm_id = match sandbox {
        Some(sb) => slot
            .sandbox_realms
            .get(sb)
            .cloned()
            .unwrap_or_else(|| slot.realm_id.clone()),
        None => slot.realm_id.clone(),
    };
    let mut obj = json!({
        "realm": realm_id,
        "origin": origin,
        "type": "window",
        "context": slot.context_id,
        "userContext": slot.user_context,
    });
    if let Some(sb) = sandbox {
        obj["sandbox"] = json!(sb);
    }
    obj
}

/// Build W3C BiDi `script.WindowRealmInfo` JSON for a child iframe's realm.
pub(crate) fn child_realm_info_json_hub(child: &BidiChildFrame, sandbox: Option<&str>) -> Value {
    let origin = diting::whatwg_url_origin_str(&child.url).unwrap_or_else(|| "null".to_string());
    let realm_id = match sandbox {
        Some(sb) => child
            .sandbox_realms
            .get(sb)
            .cloned()
            .unwrap_or_else(|| child.realm_id.clone()),
        None => child.realm_id.clone(),
    };
    let mut obj = json!({
        "realm": realm_id,
        "origin": origin,
        "type": "window",
        "context": child.frame_id,
        "userContext": child.user_context,
    });
    if let Some(sb) = sandbox {
        obj["sandbox"] = json!(sb);
    }
    obj
}

/// Resolve the realm id for a BiDi channel message (creating and announcing a
/// sandbox realm on first use when `sandbox` is present) and emit `script.message`.
pub(crate) fn emit_channel_message_locked(
    session: &mut BidiSession,
    context_id: &str,
    default_realm: Option<&str>,
    rest: &str,
) {
    let Ok(payload) = serde_json::from_str::<Value>(rest) else {
        return;
    };
    let Some(channel) = payload.get("channel").and_then(Value::as_str) else {
        return;
    };
    let sb = payload
        .get("sandbox")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut created_realm: Option<Value> = None;
    let (realm_id, uc) = if let Some(slot) = session.contexts.get_mut(context_id) {
        let uc = slot.user_context.clone();
        let rid = if let Some(sb) = sb {
            if let Some(existing) = slot.sandbox_realms.get(sb) {
                existing.clone()
            } else {
                let rid = new_realm_id();
                slot.sandbox_realms.insert(sb.to_string(), rid.clone());
                created_realm = Some(realm_info_json(slot, Some(sb)));
                rid
            }
        } else {
            default_realm
                .map(str::to_string)
                .unwrap_or_else(|| slot.realm_id.clone())
        };
        (rid, uc)
    } else if let Some(child) = session.extras.child_frames.get_mut(context_id) {
        let uc = child.user_context.clone();
        let rid = if let Some(sb) = sb {
            if let Some(existing) = child.sandbox_realms.get(sb) {
                existing.clone()
            } else {
                let rid = new_realm_id();
                child.sandbox_realms.insert(sb.to_string(), rid.clone());
                created_realm = Some(child_realm_info_json_hub(child, Some(sb)));
                rid
            }
        } else {
            default_realm
                .map(str::to_string)
                .unwrap_or_else(|| child.realm_id.clone())
        };
        (rid, uc)
    } else {
        return;
    };
    if let Some(info) = created_realm {
        emit_event_locked(
            session,
            Some(context_id),
            Some(&uc),
            "script.realmCreated",
            info,
        );
    }
    let mut data = payload
        .get("value")
        .cloned()
        .unwrap_or_else(|| json!({ "type": "undefined" }));
    super::log::patch_empty_window_contexts(&mut data, context_id, 0);
    emit_event_locked(
        session,
        Some(context_id),
        Some(&uc),
        "script.message",
        json!({
            "channel": channel,
            "data": data,
            "source": {
                "realm": realm_id,
                "context": context_id,
                "userContext": uc,
            }
        }),
    );
}

/// Return true if `sub` matches `(method, context_opt, user_context_opt)`,
/// treating subscriptions on a top-level navigable as covering descendant frames.
pub(crate) fn subscription_matches_in_session(
    session: &BidiSession,
    sub: &BidiSubscription,
    method: &str,
    context_opt: Option<&str>,
    user_context_opt: Option<&str>,
) -> bool {
    let module = method.split('.').next().unwrap_or("");
    let event_match = sub.events.iter().any(|ev| ev == method || ev == module);
    if !event_match {
        return false;
    }
    if let Some(ref ctxs) = sub.contexts {
        let Some(c) = context_opt else {
            return false;
        };
        if ctxs.iter().any(|x| x == c) {
            return true;
        }
        if let Some(child) = session.extras.child_frames.get(c) {
            return ctxs
                .iter()
                .any(|x| x == &child.top_context_id || x == &child.parent_context_id);
        }
        return false;
    }
    if let Some(ref ucs) = sub.user_contexts {
        return user_context_opt.is_some_and(|u| ucs.iter().any(|x| x == u));
    }
    true
}

/// Return true if at least one client in `session` is subscribed to `method` for
/// the given context / userContext scope.
pub(crate) fn has_event_subscriber_locked(
    session: &BidiSession,
    method: &str,
    context_opt: Option<&str>,
    user_context_opt: Option<&str>,
) -> bool {
    session.clients.values().any(|client| {
        client.subscriptions.values().any(|sub| {
            subscription_matches_in_session(session, sub, method, context_opt, user_context_opt)
        })
    })
}

/// Emit a BiDi event to every subscribed client in `session` (at most once per
/// client even if multiple subscriptions overlap).
pub(crate) fn emit_event_locked(
    session: &BidiSession,
    context_opt: Option<&str>,
    user_context_opt: Option<&str>,
    method: &str,
    params: Value,
) {
    let mut encoded: Option<String> = None;
    for client in session.clients.values() {
        let matched = client.subscriptions.values().any(|sub| {
            subscription_matches_in_session(session, sub, method, context_opt, user_context_opt)
        });
        if matched {
            let frame = encoded.get_or_insert_with(|| event_frame(method, params.clone()));
            let _ = try_send_outbox(&client.outbox, frame.clone());
        }
    }
}

/// Emit a BiDi event and buffer `log.entryAdded` entries for replay upon late
/// `session.subscribe(["log.entryAdded"])`.
pub(crate) fn emit_and_buffer_log_locked(
    session: &mut BidiSession,
    context_id: &str,
    user_context: &str,
    params: Value,
) {
    let delivered = has_event_subscriber_locked(
        session,
        "log.entryAdded",
        Some(context_id),
        Some(user_context),
    );
    emit_event_locked(
        session,
        Some(context_id),
        Some(user_context),
        "log.entryAdded",
        params.clone(),
    );
    if !delivered {
        if session.extras.log_buffer.len() >= 100 {
            session.extras.log_buffer.remove(0);
        }
        session
            .extras
            .log_buffer
            .push((context_id.to_string(), user_context.to_string(), params));
    }
}

/// Lock `hub` briefly and emit a BiDi event for `sid`.
pub(crate) async fn emit_event(
    hub: &BidiHub,
    sid: &str,
    context_opt: Option<&str>,
    user_context_opt: Option<&str>,
    method: &str,
    params: Value,
) {
    let guard = hub.lock().await;
    if let Some(session) = guard.sessions.get(sid) {
        emit_event_locked(session, context_opt, user_context_opt, method, params);
    }
}

const MAX_CACHE_MIRROR_ENTRIES: usize = 1024;

fn eval_cache_mirror_hop(
    mirror: &mut HashMap<String, std::time::Instant>,
    (bypassed, skip_lookup): (bool, bool),
    method: &str,
    url: &str,
    req_hdrs: &HashMap<String, String>,
    status: u16,
    resp_hdrs: &HashMap<String, String>,
) -> bool {
    use diting::diting_net::cache_policy::{
        compute_expires_at, get_header_ci, parse_response_cache_policy, parse_vary_header_names,
        request_forbids_cache_lookup, request_forbids_cache_storage, request_requires_validation,
    };

    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    if !matches!(method, "GET" | "HEAD" | "OPTIONS") {
        mirror.remove(url);
        return false;
    }
    if method != "GET" || status == 304 || status == 0 {
        return false;
    }
    let now = std::time::Instant::now();
    let forbids_lookup =
        request_forbids_cache_lookup(Some(req_hdrs)) || request_requires_validation(Some(req_hdrs));
    if !bypassed && !skip_lookup && !forbids_lookup && mirror.get(url).is_some_and(|exp| *exp > now)
    {
        return true;
    }
    if !bypassed && !request_forbids_cache_storage(Some(req_hdrs)) {
        let cacheable_status = status == 200
            || (matches!(status, 301 | 302 | 307 | 308)
                && get_header_ci(resp_hdrs, "location").is_some());
        let no_set_cookie = get_header_ci(resp_hdrs, "set-cookie").is_none();
        let vary_ok = parse_vary_header_names(resp_hdrs, Some(4))
            .is_some_and(|v| v.is_empty() || v.iter().all(|h| h == "accept-encoding"));
        if cacheable_status && no_set_cookie && vary_ok {
            let policy = parse_response_cache_policy(resp_hdrs, false);
            let now_unix = now_millis() / 1000;
            if policy.store
                && let Some(exp) = compute_expires_at(&policy, now, now_unix, Some(86_400), false)
            {
                if mirror.len() >= MAX_CACHE_MIRROR_ENTRIES {
                    mirror.retain(|_, v| *v > now);
                    if mirror.len() >= MAX_CACHE_MIRROR_ENTRIES
                        && let Some(old_k) = mirror.keys().next().cloned()
                    {
                        mirror.remove(&old_k);
                    }
                }
                mirror.insert(url.to_string(), exp);
            }
        }
    }
    false
}

/// Update `response.fromCache` on projected BiDi network events using the
/// session's per-userContext RFC 7234 cache mirror and per-context
/// `cacheBehavior` bypass flag.
pub(crate) fn apply_cache_mirror_to_events(
    session: &mut BidiSession,
    context_id: &str,
    uc: &str,
    row: &diting::diting_browser::page::NetworkEvent,
    is_reload: bool,
    ignore_cache: bool,
    events: &mut [(&'static str, Value)],
) {
    let bypassed = ignore_cache
        || session
            .contexts
            .get(context_id)
            .is_some_and(|s| s.meta.cache_bypass || s.fetch_armed);
    let mirror = session
        .extras
        .http_cache_mirror
        .entry(uc.to_string())
        .or_default();

    let mark_from_cache = |evs: &mut [(&'static str, Value)], rc: usize| {
        for (method, ev) in evs.iter_mut() {
            if matches!(
                *method,
                "network.responseStarted" | "network.responseCompleted"
            ) && ev.get("redirectCount").and_then(Value::as_u64) == Some(rc as u64)
                && let Some(resp) = ev.get_mut("response").and_then(Value::as_object_mut)
            {
                resp.insert("fromCache".to_string(), Value::Bool(true));
            }
        }
    };

    for (idx, hop) in row.redirects.iter().enumerate() {
        let hop_url = if idx == 0 {
            row.url.as_str()
        } else {
            row.redirects[idx - 1].url.as_str()
        };
        let hop_method = hop.request_method.as_deref().unwrap_or(&row.method);
        let hop_req_hdrs = hop.request_headers.as_ref().unwrap_or(&row.headers);
        if eval_cache_mirror_hop(
            mirror,
            (bypassed, false),
            hop_method,
            hop_url,
            hop_req_hdrs,
            hop.status,
            &hop.headers,
        ) {
            mark_from_cache(events, idx);
        }
    }

    if row.status > 0 {
        let final_url = if !row.final_url.is_empty() {
            row.final_url.as_str()
        } else if let Some(last) = row.redirects.last() {
            last.url.as_str()
        } else {
            row.url.as_str()
        };
        let skip_doc_reload = is_reload && row.resource_type == "Document";
        if row.from_cache
            || eval_cache_mirror_hop(
                mirror,
                (bypassed, skip_doc_reload),
                &row.method,
                final_url,
                &row.headers,
                row.status,
                &row.response_headers,
            )
        {
            mark_from_cache(events, row.redirects.len());
        }
    }
}
