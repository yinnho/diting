//! W3C WebDriver BiDi `session` module:
//! - `session.status`
//! - `session.new`
//! - `session.end`
//! - `session.subscribe`
//! - `session.unsubscribe`

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use tokio::sync::{RwLock, mpsc};

use crate::context_registry::BrowserContextRegistry;

use super::envelope::BidiError;
use super::hub::{
    BidiClient, BidiHub, BidiQuotaGuard, BidiSession, BidiSubscription, DEFAULT_USER_CONTEXT,
    MAX_BIDI_SESSIONS, MAX_BIDI_TOTAL_CONTEXTS, close_bidi_session, create_bidi_context,
    parse_accept_insecure_certs, parse_unhandled_prompt_behavior,
};

/// Known W3C WebDriver BiDi module-level subscription prefixes.
const KNOWN_MODULES: &[&str] = &["browsingContext", "script", "log", "network", "input"];

/// Known W3C WebDriver BiDi individual event names.
const KNOWN_EVENTS: &[&str] = &[
    "browsingContext.contextCreated",
    "browsingContext.contextDestroyed",
    "browsingContext.navigationStarted",
    "browsingContext.fragmentNavigated",
    "browsingContext.historyUpdated",
    "browsingContext.domContentLoaded",
    "browsingContext.load",
    "browsingContext.downloadWillBegin",
    "browsingContext.downloadEnd",
    "browsingContext.navigationAborted",
    "browsingContext.navigationFailed",
    "browsingContext.userPromptOpened",
    "browsingContext.userPromptClosed",
    "script.message",
    "script.realmCreated",
    "script.realmDestroyed",
    "log.entryAdded",
    "network.authRequired",
    "network.beforeRequestSent",
    "network.fetchError",
    "network.responseCompleted",
    "network.responseStarted",
    "input.fileDialogOpened",
];

/// Return true if `name` is a valid W3C WebDriver BiDi event name or module name.
pub(crate) fn is_valid_event_or_module(name: &str) -> bool {
    KNOWN_MODULES.contains(&name) || KNOWN_EVENTS.contains(&name)
}

pub(crate) async fn dispatch(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    outbox: &mpsc::UnboundedSender<String>,
    method: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    match method {
        "session.status" => handle_status(hub).await,
        "session.new" => handle_new(hub, client_id, socket_sid, outbox, params).await,
        "session.end" => handle_end(hub, socket_sid).await,
        "session.subscribe" => handle_subscribe(hub, client_id, socket_sid, params).await,
        "session.unsubscribe" => handle_unsubscribe(hub, client_id, socket_sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown session command: {method}"
        ))),
    }
}

pub(crate) async fn handle_status(hub: &BidiHub) -> Result<Value, BidiError> {
    let guard = hub.lock().await;
    let cur_sessions = guard
        .sessions
        .len()
        .saturating_add(guard.in_flight_sessions.load(Ordering::Acquire));
    let cur_contexts = guard
        .total_contexts()
        .saturating_add(guard.in_flight_contexts.load(Ordering::Acquire));
    let ready = cur_sessions < MAX_BIDI_SESSIONS && cur_contexts < MAX_BIDI_TOTAL_CONTEXTS;
    Ok(json!({
        "ready": ready,
        "message": if ready {
            "Diting WebDriver BiDi ready"
        } else {
            "maximum WebDriver BiDi sessions reached"
        },
    }))
}

pub(crate) async fn handle_new(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    outbox: &mpsc::UnboundedSender<String>,
    params: &Value,
) -> Result<Value, BidiError> {
    if socket_sid.read().await.is_some() {
        return Err(BidiError::session_not_created(
            "a BiDi session is already active on this connection",
        ));
    }
    if let Some(caps) = params.get("capabilities")
        && !caps.is_object()
    {
        return Err(BidiError::invalid_argument(
            "capabilities must be an object",
        ));
    }
    // Validate browserName if caller explicitly provided a non-string value.
    if let Some(bn) = params
        .get("capabilities")
        .and_then(|c| c.get("alwaysMatch"))
        .and_then(|m| m.get("browserName"))
        && !bn.is_string()
    {
        return Err(BidiError::invalid_argument("browserName must be a string"));
    }

    let accept_insecure_certs = parse_accept_insecure_certs(params);
    let unhandled_prompt_behavior = parse_unhandled_prompt_behavior(params);
    let sid = uuid::Uuid::new_v4().simple().to_string();
    let reg_key = format!("bidi:{sid}:{DEFAULT_USER_CONTEXT}");

    {
        let mut guard = hub.lock().await;
        let _quota = BidiQuotaGuard::reserve_session_and_context(&guard)?;
        let iso = BrowserContextRegistry::new_isolated(
            reg_key.clone(),
            Some(client_id),
            None,
            format!("bidi:{sid}:{DEFAULT_USER_CONTEXT}"),
            vec![format!("bidi:{sid}:{DEFAULT_USER_CONTEXT}::")],
        );
        guard.contexts_reg.insert(iso);
        let mut user_contexts = HashMap::new();
        user_contexts.insert(DEFAULT_USER_CONTEXT.to_string(), reg_key);
        let mut clients = HashMap::new();
        clients.insert(
            client_id,
            BidiClient {
                id: client_id,
                outbox: outbox.clone(),
                subscriptions: HashMap::new(),
            },
        );
        guard.sessions.insert(
            sid.clone(),
            BidiSession {
                id: sid.clone(),
                is_standalone: true,
                default_user_context: DEFAULT_USER_CONTEXT.to_string(),
                user_contexts,
                contexts: HashMap::new(),
                context_order: Vec::new(),
                clients,
                intercepts: HashMap::new(),
                bidi_init_scripts: HashMap::new(),
                accept_insecure_certs,
                unhandled_prompt_behavior: unhandled_prompt_behavior.clone(),
                cache_behavior_global: "default".to_string(),
            },
        );
        // `_quota` drops here; session is now counted in `guard.sessions.len()` and
        // `create_bidi_context` reserves its own context quota slot below.
    }

    if let Err(err) = create_bidi_context(hub, &sid, DEFAULT_USER_CONTEXT, false).await {
        close_bidi_session(hub, &sid).await;
        return Err(BidiError::session_not_created(err.message));
    }

    *socket_sid.write().await = Some(sid.clone());

    let platform = if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    Ok(json!({
        "sessionId": sid,
        "capabilities": {
            "acceptInsecureCerts": accept_insecure_certs,
            "browserName": "diting",
            "browserVersion": crate::cdp::product(),
            "platformName": platform,
            "setWindowRect": true,
            "userAgent": diting::env_knobs::default_user_agent(),
            "proxy": {},
            "unhandledPromptBehavior": unhandled_prompt_behavior,
        }
    }))
}

pub(crate) async fn handle_end(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
) -> Result<Value, BidiError> {
    let sid = {
        let mut w = socket_sid.write().await;
        w.take()
            .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?
    };
    let closed = close_bidi_session(hub, &sid).await;
    if !closed {
        return Err(BidiError::invalid_session_id("session not found"));
    }
    Ok(json!({}))
}

fn parse_string_list(
    val: &Value,
    field: &str,
    require_non_empty: bool,
) -> Result<Vec<String>, BidiError> {
    let Some(arr) = val.as_array() else {
        return Err(BidiError::invalid_argument(format!(
            "'{field}' must be an array of strings"
        )));
    };
    if require_non_empty && arr.is_empty() {
        return Err(BidiError::invalid_argument(format!(
            "'{field}' must be a non-empty array"
        )));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str().filter(|s| !s.is_empty()) else {
            return Err(BidiError::invalid_argument(format!(
                "every entry in '{field}' must be a non-empty string"
            )));
        };
        out.push(s.to_string());
    }
    Ok(out)
}

pub(crate) async fn handle_subscribe(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    params: &Value,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;

    let events_val = params
        .get("events")
        .ok_or_else(|| BidiError::invalid_argument("missing required 'events' parameter"))?;
    let events = parse_string_list(events_val, "events", true)?;
    for ev in &events {
        if !is_valid_event_or_module(ev) {
            return Err(BidiError::invalid_argument(format!(
                "unknown BiDi event or module: {ev}"
            )));
        }
    }

    let contexts = match params.get("contexts") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_string_list(v, "contexts", true)?),
    };
    let user_contexts = match params.get("userContexts") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_string_list(v, "userContexts", true)?),
    };
    if contexts.is_some() && user_contexts.is_some() {
        return Err(BidiError::invalid_argument(
            "'contexts' and 'userContexts' are mutually exclusive",
        ));
    }

    let mut guard = hub.lock().await;
    let sub_id = guard.alloc_sub_id();
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(ref ctxs) = contexts {
        for c in ctxs {
            if !session.contexts.contains_key(c) {
                return Err(BidiError::no_such_frame(format!(
                    "unknown browsing context: {c}"
                )));
            }
        }
    }
    if let Some(ref ucs) = user_contexts {
        for uc in ucs {
            if !session.user_contexts.contains_key(uc) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown user context: {uc}"
                )));
            }
        }
    }
    let client = session
        .clients
        .get_mut(&client_id)
        .ok_or_else(|| BidiError::invalid_session_id("client not attached to session"))?;
    client.subscriptions.insert(
        sub_id.clone(),
        BidiSubscription {
            id: sub_id.clone(),
            events,
            contexts,
            user_contexts,
        },
    );
    Ok(json!({ "subscription": sub_id }))
}

pub(crate) async fn handle_unsubscribe(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    params: &Value,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;

    let has_subs = params.get("subscriptions").is_some();
    let has_events = params.get("events").is_some();
    if has_subs == has_events {
        return Err(BidiError::invalid_argument(
            "session.unsubscribe requires either 'subscriptions' or 'events'",
        ));
    }

    if has_subs {
        let sub_ids = parse_string_list(&params["subscriptions"], "subscriptions", true)?;
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(&sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let client = session
            .clients
            .get_mut(&client_id)
            .ok_or_else(|| BidiError::invalid_session_id("client not attached to session"))?;
        for id in &sub_ids {
            if !client.subscriptions.contains_key(id) {
                return Err(BidiError::invalid_argument(format!(
                    "unknown subscription id: {id}"
                )));
            }
        }
        for id in sub_ids {
            client.subscriptions.remove(&id);
        }
        return Ok(json!({}));
    }

    let events = parse_string_list(&params["events"], "events", true)?;
    for ev in &events {
        if !is_valid_event_or_module(ev) {
            return Err(BidiError::invalid_argument(format!(
                "unknown BiDi event or module: {ev}"
            )));
        }
    }
    let contexts = match params.get("contexts") {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_string_list(v, "contexts", true)?),
    };

    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(ref ctxs) = contexts {
        for c in ctxs {
            if !session.contexts.contains_key(c) {
                return Err(BidiError::no_such_frame(format!(
                    "unknown browsing context: {c}"
                )));
            }
        }
    }
    let client = session
        .clients
        .get_mut(&client_id)
        .ok_or_else(|| BidiError::invalid_session_id("client not attached to session"))?;

    // Remove matching events from subscriptions whose context scope matches.
    let mut to_remove = Vec::new();
    for (id, sub) in client.subscriptions.iter_mut() {
        let scope_match = match (&contexts, &sub.contexts) {
            (None, None) => sub.user_contexts.is_none(),
            (Some(want), Some(have)) => want.iter().all(|c| have.contains(c)),
            _ => false,
        };
        if scope_match {
            sub.events.retain(|e| {
                !events
                    .iter()
                    .any(|target| e == target || e.split('.').next().is_some_and(|m| m == target))
            });
            if sub.events.is_empty() {
                to_remove.push(id.clone());
            }
        }
    }
    for id in to_remove {
        client.subscriptions.remove(&id);
    }
    Ok(json!({}))
}
