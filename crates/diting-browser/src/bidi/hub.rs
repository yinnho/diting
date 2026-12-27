//! Core W3C WebDriver BiDi hub state, session/context lifecycle, event fanout,
//! and Classic WebDriver <-> BiDi bridge hooks.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await` (`send_command`,
//! `SESSIONS.lock`, `close_session_and_wait`). Rule R4: document-start preload
//! scripts are owned by `diting_page::Page`; this hub keeps only BiDi metadata
//! (`bidi_init_scripts`) and delegates execution via `PageOp::AddInitScript` /
//! `PageOp::RemoveInitScript`.

use std::collections::HashMap;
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
#[allow(unused_imports)] // Re-exported facade for Wave 2 domain modules.
pub(crate) use super::lifecycle::{
    build_armed_context_slot, close_bidi_context, close_bidi_session, create_bidi_context,
    emit_console_calls, install_bidi_init_script_on_context, resolve_context, resolve_target,
    resolve_user_context_jar, teardown_context_slot, unblock_context_pauses,
};

pub(crate) const MAX_BIDI_SESSIONS: usize = 64;
pub(crate) const MAX_BIDI_TOTAL_CONTEXTS: usize = 48;
pub(crate) const DEFAULT_USER_CONTEXT: &str = "default";

pub(crate) type BidiHub = Arc<Mutex<BidiHubState>>;
pub(crate) type PendingFetchMap = Arc<StdMutex<HashMap<String, BidiPendingFetch>>>;
pub(crate) type PendingDialogSlot = Arc<StdMutex<Option<BidiPendingDialog>>>;

/// One subscription registered by a BiDi WebSocket client via `session.subscribe`.
#[derive(Debug, Clone)]
pub(crate) struct BidiSubscription {
    #[allow(dead_code)] // Retained alongside map key for diagnostics / Wave 2 inspection.
    pub id: String,
    pub events: Vec<String>,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
}

/// One connected WebSocket client attached to a BiDi session.
pub(crate) struct BidiClient {
    #[allow(dead_code)] // Useful for client diagnostics and Wave 2 per-client helpers.
    pub id: u64,
    pub outbox: mpsc::UnboundedSender<String>,
    pub subscriptions: HashMap<String, BidiSubscription>,
}

/// W3C BiDi `network.UrlPattern` representation (`string` or structured `pattern`).
#[derive(Debug, Clone)]
#[allow(dead_code)] // Constructed by Wave 2 `network.addIntercept`.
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
#[allow(dead_code)] // Populated by Wave 2 `network.addIntercept` / `removeIntercept`.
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
#[allow(dead_code)] // Managed by Wave 2 `script.addPreloadScript` / `removePreloadScript`.
pub(crate) struct BidiInitScript {
    pub id: String,
    pub engine_script_ids: HashMap<String, String>,
    pub function_decl: String,
    pub arguments: Vec<Value>,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
    pub sandbox: Option<String>,
    pub compiled_source: String,
    pub needs_priv: bool,
}

/// Off-actor pending intercepted request waiting for `network.continueRequest` /
/// `continueResponse` / `provideResponse` / `failRequest` / `continueWithAuth`.
#[allow(dead_code)] // Fields read by Wave 2 `network.rs` continuation handlers.
pub(crate) struct BidiPendingFetch {
    pub request_id: String,
    pub context_id: String,
    pub phase: String,
    pub intercepts: Vec<String>,
    pub request: diting::diting_net::InterceptedRequest,
}

/// Off-actor pending JavaScript dialog waiting for `browsingContext.handleUserPrompt`.
#[allow(dead_code)] // Fields read by Wave 2 `browsingContext.handleUserPrompt`.
pub(crate) struct BidiPendingDialog {
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub resolver: std::sync::mpsc::SyncSender<(bool, Option<String>)>,
}

/// One discovered child `<iframe>` browsing context registered by `getTree`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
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
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) struct BidiDataCollector {
    pub id: String,
    pub data_types: Vec<String>,
    pub max_encoded_data_size: u64,
    pub contexts: Option<Vec<String>>,
    pub user_contexts: Option<Vec<String>>,
}

/// Collected network payload stored for `network.getData` / `disownData`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct BidiCollectedBody {
    pub collector_ids: Vec<String>,
    pub context_id: String,
    pub user_context: String,
    pub data_type: String,
    pub body: Vec<u8>,
    pub is_utf8: bool,
}

/// Extensible per-session state for BiDi domains (child frames, client windows,
/// extra headers, network data collectors, download behavior, event buffers).
#[derive(Default)]
#[allow(dead_code)]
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
    pub log_buffer: Vec<(String, String, Value)>,
    pub uc_accept_insecure: HashMap<String, bool>,
    pub uc_unhandled_prompt: HashMap<String, Value>,
    pub screencasts: HashMap<String, super::screencast::BidiScreencast>,
}

/// Per-context UI/window metadata.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub(crate) struct BidiContextMeta {
    pub client_window: String,
    pub active: bool,
    pub original_opener: Option<String>,
    pub last_sd_url: String,
    pub last_sd_ts_ms: u64,
    pub coep_require_corp: bool,
    pub pending_download_nav: Option<String>,
    pub download_done: Arc<Notify>,
}

/// One top-level BiDi browsing context mapped 1:1 to a Diting engine session
/// (and Classic WebDriver window handle when backed by Classic WebDriver).
#[allow(dead_code)] // Fields consumed across Wave 1 push/hub and Wave 2 domain handlers.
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

/// Cloned lock-free handle to one browsing context for async domain commands.
#[derive(Clone)]
#[allow(dead_code)] // Consumed by Wave 2 domain commands without holding `BidiHub`.
pub(crate) struct BidiContextRef {
    pub context_id: String,
    pub top_context_id: String,
    pub frame_id: Option<String>,
    pub engine_session: String,
    pub user_context: String,
    pub url: String,
    pub title: String,
    pub realm_id: String,
    pub nav_commit_in_flight: Arc<watch::Sender<bool>>,
    pub nav_barrier: Arc<Notify>,
    pub pending_fetches: Arc<StdMutex<HashMap<String, BidiPendingFetch>>>,
    pub pending_dialog: Arc<StdMutex<Option<BidiPendingDialog>>>,
}

/// Resolved `script.Target` (`{ context, sandbox? }` or `{ realm }`).
#[derive(Clone, Debug)]
#[allow(dead_code)] // Consumed by Wave 2 `script.rs`.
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
    #[allow(dead_code)]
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
    pub next_intercept_id: u64,
    pub next_script_id: u64,
    pub next_sub_id: u64,
    pub in_flight_sessions: Arc<AtomicUsize>,
    pub in_flight_contexts: Arc<AtomicUsize>,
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

    #[allow(dead_code)] // Used by Wave 2 `network.addIntercept`.
    pub(crate) fn alloc_intercept_id(&mut self) -> String {
        self.next_intercept_id = self.next_intercept_id.wrapping_add(1);
        format!("intercept-{}", self.next_intercept_id)
    }

    #[allow(dead_code)] // Used by Wave 2 `script.addPreloadScript`.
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

/// Return true if `sub` matches `(method, context_opt, user_context_opt)`.
#[allow(dead_code)]
pub(crate) fn subscription_matches(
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
        return context_opt.is_some_and(|c| ctxs.iter().any(|x| x == c));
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
            let _ = client.outbox.send(frame.clone());
        }
    }
}

/// Emit a BiDi event and buffer `log.entryAdded` entries for replay upon late
/// `session.subscribe(["log.entryAdded"])`.
#[allow(dead_code)]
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
#[allow(dead_code)] // Called by Wave 2 domain commands (`browsingContext`, `script`, `network`).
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
