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

use super::envelope::{BidiError, event_frame};
use super::hub::{
    BidiChildFrame, BidiClient, BidiHub, BidiQuotaGuard, BidiSession, BidiSubscription,
    DEFAULT_USER_CONTEXT, MAX_BIDI_SESSIONS, MAX_BIDI_TOTAL_CONTEXTS, child_realm_info_json_hub,
    close_bidi_session, create_bidi_context, parse_accept_insecure_certs,
    parse_unhandled_prompt_behavior, realm_info_json, subscription_matches_in_session,
    try_send_outbox,
};

/// Known W3C WebDriver BiDi module-level subscription prefixes.
const KNOWN_MODULES: &[&str] = &["browsingContext", "script", "log", "network", "input"];

/// Known W3C WebDriver BiDi individual event names.
const KNOWN_EVENTS: &[&str] = &[
    "browsingContext.contextCreated",
    "browsingContext.contextDestroyed",
    "browsingContext.navigationStarted",
    "browsingContext.navigationCommitted",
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

/// Validate and expand BiDi module/event names into deduplicated concrete event names.
fn expand_events(raw: &[String]) -> Result<Vec<String>, BidiError> {
    let mut expanded = Vec::new();
    for name in raw {
        if !is_valid_event_or_module(name) {
            return Err(BidiError::invalid_argument(format!(
                "unknown BiDi event or module: {name}"
            )));
        }
        if KNOWN_MODULES.contains(&name.as_str()) {
            let prefix = format!("{name}.");
            for &ev in KNOWN_EVENTS {
                if ev.starts_with(&prefix) && !expanded.iter().any(|x| x == ev) {
                    expanded.push(ev.to_string());
                }
            }
        } else if !expanded.iter().any(|x| x == name) {
            expanded.push(name.clone());
        }
    }
    Ok(expanded)
}

/// Resolve each requested browsing context (including child iframes) to its
/// top-level navigable per W3C WebDriver BiDi `session.subscribe` semantics.
fn resolve_top_level_contexts(
    session: &BidiSession,
    ctxs: &[String],
) -> Result<Vec<String>, BidiError> {
    let mut resolved = Vec::with_capacity(ctxs.len());
    for c in ctxs {
        if session.contexts.contains_key(c) {
            if !resolved.contains(c) {
                resolved.push(c.clone());
            }
        } else if let Some(child) = session.extras.child_frames.get(c) {
            if !session.contexts.contains_key(&child.top_context_id) {
                return Err(BidiError::no_such_frame(format!(
                    "unknown browsing context: {c}"
                )));
            }
            if !resolved.contains(&child.top_context_id) {
                resolved.push(child.top_context_id.clone());
            }
        } else {
            return Err(BidiError::no_such_frame(format!(
                "unknown browsing context: {c}"
            )));
        }
    }
    Ok(resolved)
}

pub(crate) async fn dispatch(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    outbox: &mpsc::Sender<String>,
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
    outbox: &mpsc::Sender<String>,
    params: &Value,
) -> Result<Value, BidiError> {
    if outbox.is_closed() {
        return Err(BidiError::session_not_created(
            "BiDi WebSocket closed before session creation",
        ));
    }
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
                extras: Default::default(),
            },
        );
        // `_quota` drops here; session is now counted in `guard.sessions.len()` and
        // `create_bidi_context` reserves its own context quota slot below.
    }

    // Publish session ownership BEFORE awaiting `create_bidi_context`,
    // linearized against `run_bidi_socket`'s `drop(inbox); socket_sid.write().take()`.
    // If the WebSocket already closed or raced with another `session.new`,
    // immediately roll back the session shell without leaking anything (P1-12).
    {
        let mut w = socket_sid.write().await;
        if w.is_some() {
            drop(w);
            close_bidi_session(hub, &sid).await;
            return Err(BidiError::session_not_created(
                "a BiDi session is already active on this connection",
            ));
        }
        if outbox.is_closed() {
            drop(w);
            close_bidi_session(hub, &sid).await;
            return Err(BidiError::session_not_created(
                "BiDi WebSocket closed during session creation",
            ));
        }
        *w = Some(sid.clone());
    }

    let create_res = tokio::select! {
        biased;
        _ = outbox.closed() => Err(BidiError::session_not_created(
            "BiDi WebSocket closed during session creation",
        )),
        res = create_bidi_context(hub, &sid, DEFAULT_USER_CONTEXT, false) => res,
    };
    if let Err(err) = create_res {
        {
            let mut w = socket_sid.write().await;
            if w.as_deref() == Some(sid.as_str()) {
                *w = None;
            }
        }
        close_bidi_session(hub, &sid).await;
        return Err(BidiError::session_not_created(err.message));
    }
    if outbox.is_closed() {
        {
            let mut w = socket_sid.write().await;
            if w.as_deref() == Some(sid.as_str()) {
                *w = None;
            }
        }
        close_bidi_session(hub, &sid).await;
        return Err(BidiError::session_not_created(
            "BiDi WebSocket closed during session creation",
        ));
    }

    let platform = if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let reported_upb = if unhandled_prompt_behavior.is_null() {
        json!("dismiss and notify")
    } else {
        unhandled_prompt_behavior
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
            "unhandledPromptBehavior": reported_upb,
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
    let raw_events = parse_string_list(events_val, "events", true)?;
    let events = expand_events(&raw_events)?;

    let contexts = params
        .get("contexts")
        .map(|v| parse_string_list(v, "contexts", true))
        .transpose()?;
    let user_contexts = params
        .get("userContexts")
        .map(|v| parse_string_list(v, "userContexts", true))
        .transpose()?;
    if contexts.is_some() && user_contexts.is_some() {
        return Err(BidiError::invalid_argument(
            "'contexts' and 'userContexts' are mutually exclusive",
        ));
    }

    let want_ctx_replay = events
        .iter()
        .any(|ev| ev == "browsingContext.contextCreated");
    let want_realm_replay = events.iter().any(|ev| ev == "script.realmCreated");
    if want_ctx_replay || want_realm_replay {
        let _ = super::script::sync_child_frames_for_session_pub(hub, &sid).await;
    }

    let mut guard = hub.lock().await;
    let sub_id = guard.alloc_sub_id();
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    let normalized_contexts = contexts
        .as_deref()
        .map(|ctxs| resolve_top_level_contexts(session, ctxs))
        .transpose()?;
    if let Some(ref ucs) = user_contexts {
        for uc in ucs {
            if !session.user_contexts.contains_key(uc) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown user context: {uc}"
                )));
            }
        }
    }
    if !session.clients.contains_key(&client_id) {
        return Err(BidiError::invalid_session_id(
            "client not attached to session",
        ));
    }
    let new_sub = BidiSubscription {
        id: sub_id.clone(),
        events,
        contexts: normalized_contexts,
        user_contexts,
    };

    // W3C BiDi remote-end subscribe steps for `browsingContext.contextCreated`
    // and `script.realmCreated`: emit existing contexts/realms matched by `new_sub`
    // and not already covered by an existing subscription on this client.
    let mut replay_frames: Vec<(&'static str, Value)> = Vec::new();
    let already_covered = |session: &BidiSession, ev: &str, ctx_id: &str, uc: &str| -> bool {
        session.clients[&client_id]
            .subscriptions
            .values()
            .any(|existing| {
                subscription_matches_in_session(session, existing, ev, Some(ctx_id), Some(uc))
            })
    };
    if want_ctx_replay {
        fn collect_child_ctx_events(
            session: &BidiSession,
            new_sub: &BidiSubscription,
            scope_ids: (&str, &str, &str, &str),
            already_covered: &dyn Fn(&BidiSession, &str, &str, &str) -> bool,
            out: &mut Vec<(&'static str, Value)>,
            depth: usize,
        ) {
            let (parent_id, top_cid, uc, cw) = scope_ids;
            if depth > 32 {
                return;
            }
            let mut kids: Vec<&BidiChildFrame> = session
                .extras
                .child_frames
                .values()
                .filter(|cf| cf.top_context_id == top_cid && cf.parent_context_id == parent_id)
                .collect();
            kids.sort_by(|a, b| a.frame_id.cmp(&b.frame_id));
            for cf in kids {
                let matches = subscription_matches_in_session(
                    session,
                    new_sub,
                    "browsingContext.contextCreated",
                    Some(&cf.frame_id),
                    Some(uc),
                );
                if matches
                    && !already_covered(session, "browsingContext.contextCreated", &cf.frame_id, uc)
                {
                    out.push((
                        "browsingContext.contextCreated",
                        json!({
                            "context": cf.frame_id,
                            "url": cf.url,
                            "userContext": uc,
                            "parent": cf.parent_context_id,
                            "children": Value::Null,
                            "originalOpener": Value::Null,
                            "clientWindow": cw,
                            "hasPlannedNavigation": false,
                        }),
                    ));
                }
                collect_child_ctx_events(
                    session,
                    new_sub,
                    (&cf.frame_id, top_cid, uc, cw),
                    already_covered,
                    out,
                    depth + 1,
                );
            }
        }
        for cid in &session.context_order {
            let Some(slot) = session.contexts.get(cid) else {
                continue;
            };
            let uc = slot.user_context.as_str();
            let cw = if slot.meta.client_window.is_empty() {
                slot.context_id.as_str()
            } else {
                slot.meta.client_window.as_str()
            };
            let matches = subscription_matches_in_session(
                session,
                &new_sub,
                "browsingContext.contextCreated",
                Some(cid),
                Some(uc),
            );
            if matches && !already_covered(session, "browsingContext.contextCreated", cid, uc) {
                replay_frames.push((
                    "browsingContext.contextCreated",
                    json!({
                        "context": slot.context_id,
                        "url": slot.url,
                        "userContext": uc,
                        "parent": Value::Null,
                        "children": Value::Null,
                        "originalOpener": slot.meta.original_opener,
                        "clientWindow": cw,
                        "hasPlannedNavigation": false,
                    }),
                ));
            }
            collect_child_ctx_events(
                session,
                &new_sub,
                (cid, cid, uc, cw),
                &already_covered,
                &mut replay_frames,
                0,
            );
        }
    }
    if want_realm_replay {
        for cid in &session.context_order {
            let Some(slot) = session.contexts.get(cid) else {
                continue;
            };
            let uc = slot.user_context.as_str();
            let matches_top = subscription_matches_in_session(
                session,
                &new_sub,
                "script.realmCreated",
                Some(cid),
                Some(uc),
            );
            if matches_top && !already_covered(session, "script.realmCreated", cid, uc) {
                replay_frames.push(("script.realmCreated", realm_info_json(slot, None)));
                let mut sbs: Vec<&String> = slot.sandbox_realms.keys().collect();
                sbs.sort();
                for sb in sbs {
                    replay_frames.push(("script.realmCreated", realm_info_json(slot, Some(sb))));
                }
            }
            let mut kids: Vec<&BidiChildFrame> = session
                .extras
                .child_frames
                .values()
                .filter(|cf| cf.top_context_id == *cid)
                .collect();
            kids.sort_by(|a, b| a.frame_id.cmp(&b.frame_id));
            for cf in kids {
                let matches_k = subscription_matches_in_session(
                    session,
                    &new_sub,
                    "script.realmCreated",
                    Some(&cf.frame_id),
                    Some(uc),
                );
                if matches_k && !already_covered(session, "script.realmCreated", &cf.frame_id, uc) {
                    replay_frames
                        .push(("script.realmCreated", child_realm_info_json_hub(cf, None)));
                    let mut sbs: Vec<&String> = cf.sandbox_realms.keys().collect();
                    sbs.sort();
                    for sb in sbs {
                        replay_frames.push((
                            "script.realmCreated",
                            child_realm_info_json_hub(cf, Some(sb)),
                        ));
                    }
                }
            }
        }
    }

    // Replay buffered `log.entryAdded` events matched by the new subscription
    // (and not already covered by an existing subscription on this client),
    // skipping any entries whose context has since been destroyed.
    let mut replayed_logs: Vec<Value> = Vec::new();
    if !session.extras.log_buffer.is_empty()
        && new_sub.events.iter().any(|ev| ev == "log.entryAdded")
    {
        let buf = std::mem::take(&mut session.extras.log_buffer);
        let mut remaining = Vec::with_capacity(buf.len());
        for (ctx_id, uc_id, entry_params) in buf {
            if !session.contexts.contains_key(&ctx_id)
                && !session.extras.child_frames.contains_key(&ctx_id)
            {
                continue;
            }
            let matches_new = subscription_matches_in_session(
                session,
                &new_sub,
                "log.entryAdded",
                Some(&ctx_id),
                Some(&uc_id),
            );
            if matches_new {
                let already_sub =
                    session.clients[&client_id]
                        .subscriptions
                        .values()
                        .any(|existing| {
                            subscription_matches_in_session(
                                session,
                                existing,
                                "log.entryAdded",
                                Some(&ctx_id),
                                Some(&uc_id),
                            )
                        });
                if !already_sub {
                    replayed_logs.push(entry_params);
                }
            } else {
                remaining.push((ctx_id, uc_id, entry_params));
            }
        }
        session.extras.log_buffer = remaining;
    }

    let client = session
        .clients
        .get_mut(&client_id)
        .ok_or_else(|| BidiError::invalid_session_id("client not attached to session"))?;
    client.subscriptions.insert(sub_id.clone(), new_sub);
    for (ev_method, ev_params) in replay_frames {
        let _ = try_send_outbox(&client.outbox, event_frame(ev_method, ev_params));
    }
    for entry_params in replayed_logs {
        let _ = try_send_outbox(&client.outbox, event_frame("log.entryAdded", entry_params));
    }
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

    // Per W3C BiDi `session.UnsubscribeParameters` ordered choice,
    // `subscriptions` (UnsubscribeByIDRequest) takes precedence over `events`
    // (UnsubscribeByAttributesRequest) when both are provided.
    if let Some(subs_val) = params.get("subscriptions") {
        let sub_ids = parse_string_list(subs_val, "subscriptions", true)?;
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

    let Some(events_val) = params.get("events") else {
        return Err(BidiError::invalid_argument(
            "session.unsubscribe requires 'subscriptions' or 'events'",
        ));
    };
    let raw_events = parse_string_list(events_val, "events", true)?;
    let events = expand_events(&raw_events)?;
    let contexts = params
        .get("contexts")
        .map(|v| parse_string_list(v, "contexts", true))
        .transpose()?;

    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    let normalized_contexts = contexts
        .as_deref()
        .map(|ctxs| resolve_top_level_contexts(session, ctxs))
        .transpose()?;
    let client = session
        .clients
        .get_mut(&client_id)
        .ok_or_else(|| BidiError::invalid_session_id("client not attached to session"))?;

    let scope_matches = |sub: &BidiSubscription| -> bool {
        match (&normalized_contexts, &sub.contexts) {
            (None, None) => sub.user_contexts.is_none(),
            (Some(want), Some(have)) => want.iter().all(|c| have.contains(c)),
            _ => false,
        }
    };

    // Atomic check: every requested event must currently be subscribed in the
    // target scope before mutating any subscription.
    for target in &events {
        let subscribed = client
            .subscriptions
            .values()
            .any(|sub| scope_matches(sub) && sub.events.iter().any(|e| e == target));
        if !subscribed {
            return Err(BidiError::invalid_argument(format!(
                "not subscribed to event: {target}"
            )));
        }
    }

    // Remove matching events from matching subscriptions while keeping the
    // subscription ID registered until unsubscribed via `subscriptions`.
    for sub in client.subscriptions.values_mut() {
        if scope_matches(sub) {
            sub.events.retain(|e| !events.iter().any(|t| t == e));
        }
    }
    Ok(json!({}))
}
