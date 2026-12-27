//! Background engine event listeners for WebDriver BiDi browsing contexts:
//! - [`spawn_context_push`]: consumes `SessionCommand::Subscribe` and projects
//!   `SessionEvent` into `script.message`, `log.entryAdded`, `network.*`,
//!   `browsingContext.load` / `fragmentNavigated` / `historyUpdated`, and
//!   `input.fileDialogOpened`.
//! - [`spawn_dialog_listener`]: consumes `PageOp::DialogIntercept` pauses and
//!   emits `browsingContext.userPromptOpened` (or auto-resolves via
//!   `unhandledPromptBehavior` when no subscriber is listening).
//! - [`spawn_fetch_listener`]: consumes `PageOp::FetchIntercept` pauses, matches
//!   `session.intercepts`, stores `BidiPendingFetch`, and emits blocked
//!   `network.beforeRequestSent` / `network.responseStarted` / `network.authRequired`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use diting::diting_js::ops::DialogPause;
use diting::diting_net::{InterceptResolution, InterceptedRequest};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::session::{PageOp, SameDocumentKind, SessionCommand, SessionEvent, send_command};

use super::hub::{
    BidiHub, BidiPendingDialog, BidiPendingFetch, PendingDialogSlot, PendingFetchMap,
    emit_event_locked, has_event_subscriber_locked, new_realm_id, now_millis, realm_info_json,
};
use super::remote_value::BIDI_CHANNEL_PREFIX;

static BIDI_FETCH_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_PENDING_FETCHES_PER_CONTEXT: usize = 1024;

/// Subscribe to `engine_session` events and spawn the BiDi projection task for
/// `(sid, context_id)`.
pub(crate) async fn spawn_context_push(
    hub: BidiHub,
    sid: String,
    context_id: String,
    engine_session: &str,
    mut nav_watch_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let (sink, mut events) = mpsc::channel(2048);
    if send_command(engine_session, |reply| SessionCommand::Subscribe {
        sink,
        reply,
    })
    .await
    .is_err()
    {
        return None;
    }

    let handle = tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let SessionEvent::Barrier(slot) = event {
                if let Ok(mut g) = slot.lock()
                    && let Some(tx) = g.take()
                {
                    let _ = tx.send(());
                }
                continue;
            }
            if *nav_watch_rx.borrow() {
                let _ = nav_watch_rx.wait_for(|&in_flight| !in_flight).await;
            }
            let ts = now_millis();
            let mut guard = hub.lock().await;
            let Some(session) = guard.sessions.get_mut(&sid) else {
                break;
            };
            if !session.contexts.contains_key(&context_id) {
                break;
            }
            match event {
                SessionEvent::Console { level, text, url } => {
                    let (realm_id, uc) = {
                        let slot = &session.contexts[&context_id];
                        (slot.realm_id.clone(), slot.user_context.clone())
                    };
                    if let Some(rest) = text.strip_prefix(BIDI_CHANNEL_PREFIX) {
                        if let Ok(payload) = serde_json::from_str::<Value>(rest)
                            && let Some(channel) = payload.get("channel").and_then(Value::as_str)
                        {
                            let data = payload
                                .get("value")
                                .cloned()
                                .unwrap_or_else(|| json!({ "type": "undefined" }));
                            emit_event_locked(
                                session,
                                Some(&context_id),
                                Some(&uc),
                                "script.message",
                                json!({
                                    "channel": channel,
                                    "data": data,
                                    "source": {
                                        "realm": realm_id,
                                        "context": context_id,
                                    }
                                }),
                            );
                        }
                        continue;
                    }
                    // Never leak internal NUL-prefixed CDP / frame / binding / cargs sentinels.
                    if text.starts_with('\0') {
                        continue;
                    }
                    if let Some(entry) = super::log::console_event_to_log_entry(
                        &level,
                        &text,
                        &url,
                        &context_id,
                        &realm_id,
                        ts,
                    ) {
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "log.entryAdded",
                            entry,
                        );
                    }
                }
                SessionEvent::Network(row) => {
                    let uc = session.contexts[&context_id].user_context.clone();
                    for (method, params) in
                        super::network::project_network_event(&row, &context_id, None, ts)
                    {
                        emit_event_locked(session, Some(&context_id), Some(&uc), method, params);
                    }
                }
                SessionEvent::Navigated(nav) => {
                    let nav_id = uuid::Uuid::new_v4().to_string();
                    let uc = session.contexts[&context_id].user_context.clone();
                    if !nav.history {
                        for row in &nav.rows {
                            for (method, params) in super::network::project_network_event(
                                row,
                                &context_id,
                                Some(&nav_id),
                                ts,
                            ) {
                                emit_event_locked(
                                    session,
                                    Some(&context_id),
                                    Some(&uc),
                                    method,
                                    params,
                                );
                            }
                        }
                    }
                    if let Some((url, title)) = nav.landed {
                        let (old_realm, new_realm_info) = {
                            let slot = session.contexts.get_mut(&context_id).expect("checked");
                            let old = slot.realm_id.clone();
                            slot.url = url.clone();
                            slot.title = title;
                            slot.realm_id = new_realm_id();
                            slot.sandbox_realms.clear();
                            (old, realm_info_json(slot, None))
                        };
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "script.realmDestroyed",
                            json!({ "realm": old_realm }),
                        );
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "script.realmCreated",
                            new_realm_info,
                        );
                        let nav_payload = json!({
                            "context": context_id,
                            "navigation": nav_id,
                            "timestamp": ts,
                            "url": url,
                        });
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "browsingContext.domContentLoaded",
                            nav_payload.clone(),
                        );
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "browsingContext.load",
                            nav_payload,
                        );
                    } else if let Some((unreachable_url, _err)) = nav.error_doc {
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "browsingContext.navigationFailed",
                            json!({
                                "context": context_id,
                                "navigation": nav_id,
                                "timestamp": ts,
                                "url": unreachable_url,
                            }),
                        );
                    }
                }
                SessionEvent::SameDocument { url, kind } => {
                    let uc = {
                        let slot = session.contexts.get_mut(&context_id).expect("checked");
                        slot.url = url.clone();
                        slot.user_context.clone()
                    };
                    match kind {
                        SameDocumentKind::Fragment => {
                            emit_event_locked(
                                session,
                                Some(&context_id),
                                Some(&uc),
                                "browsingContext.fragmentNavigated",
                                json!({
                                    "context": context_id,
                                    "navigation": Value::Null,
                                    "timestamp": ts,
                                    "url": url,
                                }),
                            );
                        }
                        SameDocumentKind::History => {
                            emit_event_locked(
                                session,
                                Some(&context_id),
                                Some(&uc),
                                "browsingContext.historyUpdated",
                                json!({
                                    "context": context_id,
                                    "timestamp": ts,
                                    "url": url,
                                }),
                            );
                        }
                    }
                }
                SessionEvent::WriteNav => {
                    let (url, uc) = {
                        let slot = &session.contexts[&context_id];
                        (slot.url.clone(), slot.user_context.clone())
                    };
                    let payload = json!({
                        "context": context_id,
                        "navigation": Value::Null,
                        "timestamp": ts,
                        "url": url,
                    });
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.domContentLoaded",
                        payload.clone(),
                    );
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.load",
                        payload,
                    );
                }
                SessionEvent::ParserTailSettled {
                    title,
                    has_inflight_iframes,
                    has_pending_parser_media,
                } => {
                    let (url, uc) = {
                        let slot = session.contexts.get_mut(&context_id).expect("checked");
                        slot.title = title;
                        (slot.url.clone(), slot.user_context.clone())
                    };
                    let payload = json!({
                        "context": context_id,
                        "navigation": Value::Null,
                        "timestamp": ts,
                        "url": url,
                    });
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.domContentLoaded",
                        payload.clone(),
                    );
                    if !has_inflight_iframes && !has_pending_parser_media {
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            "browsingContext.load",
                            payload,
                        );
                    }
                }
                SessionEvent::ParserMediaSettled => {
                    let (url, uc) = {
                        let slot = &session.contexts[&context_id];
                        (slot.url.clone(), slot.user_context.clone())
                    };
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.load",
                        json!({
                            "context": context_id,
                            "navigation": Value::Null,
                            "timestamp": ts,
                            "url": url,
                        }),
                    );
                }
                SessionEvent::FileChooserOpened { mode, .. } => {
                    let uc = session.contexts[&context_id].user_context.clone();
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "input.fileDialogOpened",
                        json!({
                            "context": context_id,
                            "multiple": mode == "selectMultiple",
                        }),
                    );
                }
                SessionEvent::Download(_) | SessionEvent::Barrier(_) => {}
            }
        }
    });
    Some(handle)
}

/// Resolve W3C BiDi `unhandledPromptBehavior` into `"accept"`, `"dismiss"`, or `"ignore"`.
pub(crate) fn resolve_prompt_handler(policy: &Value, kind: &str) -> &'static str {
    let raw = if let Some(s) = policy.as_str() {
        s
    } else if let Some(obj) = policy.as_object() {
        let key = match kind {
            "beforeunload" => "beforeUnload",
            other => other,
        };
        obj.get(key)
            .and_then(Value::as_str)
            .or_else(|| obj.get("default").and_then(Value::as_str))
            .unwrap_or("dismiss")
    } else {
        "dismiss"
    };
    match raw {
        "accept" | "accept and notify" => "accept",
        "ignore" => "ignore",
        _ => "dismiss",
    }
}

/// Arm `PageOp::DialogIntercept` on `engine_session` and spawn [`spawn_dialog_listener`].
pub(crate) async fn arm_dialog_on_context(
    hub: BidiHub,
    sid: String,
    context_id: String,
    engine_session: &str,
    pending_dialog: PendingDialogSlot,
) -> Option<tokio::task::JoinHandle<()>> {
    let (tx, rx) = mpsc::channel(64);
    if send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::DialogIntercept { tx: Some(tx) },
        reply,
    })
    .await
    .is_err()
    {
        return None;
    }
    Some(spawn_dialog_listener(
        hub,
        sid,
        context_id,
        rx,
        pending_dialog,
    ))
}

/// Consume `DialogPause` events from the engine, storing `BidiPendingDialog` and
/// emitting `browsingContext.userPromptOpened` when a subscriber is listening,
/// or auto-handling per `unhandledPromptBehavior` otherwise.
pub(crate) fn spawn_dialog_listener(
    hub: BidiHub,
    sid: String,
    context_id: String,
    mut rx: mpsc::Receiver<DialogPause>,
    pending_dialog: PendingDialogSlot,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(pause) = rx.recv().await {
            let decision = {
                let guard = hub.lock().await;
                let Some(session) = guard.sessions.get(&sid) else {
                    break;
                };
                let Some(slot) = session.contexts.get(&context_id) else {
                    break;
                };
                let uc = slot.user_context.clone();
                let handler =
                    resolve_prompt_handler(&session.unhandled_prompt_behavior, &pause.kind);
                let has_sub = has_event_subscriber_locked(
                    session,
                    "browsingContext.userPromptOpened",
                    Some(&context_id),
                    Some(&uc),
                );
                if has_sub {
                    if let Ok(mut pending) = pending_dialog.lock() {
                        *pending = Some(BidiPendingDialog {
                            kind: pause.kind.clone(),
                            message: pause.message.clone(),
                            default_prompt: pause.default_prompt.clone(),
                            resolver: pause.resolver.clone(),
                        });
                    }
                    let mut payload = json!({
                        "context": context_id,
                        "type": pause.kind,
                        "message": pause.message,
                        "handler": handler,
                    });
                    if pause.kind == "prompt" {
                        payload["defaultValue"] = json!(pause.default_prompt);
                    }
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.userPromptOpened",
                        payload,
                    );
                    None
                } else {
                    let accept = handler == "accept";
                    let text =
                        (accept && pause.kind == "prompt").then(|| pause.default_prompt.clone());
                    Some((accept, text))
                }
            };
            if let Some((accept, text)) = decision {
                let _ = pause.resolver.send((accept, text));
            }
        }
    })
}

/// Arm `PageOp::FetchIntercept` on `engine_session` and spawn [`spawn_fetch_listener`].
pub(crate) async fn arm_fetch_on_context(
    hub: BidiHub,
    sid: String,
    context_id: String,
    engine_session: &str,
    pending_fetches: PendingFetchMap,
) -> Option<tokio::task::JoinHandle<()>> {
    let (tx, rx) = mpsc::channel(512);
    if send_command(engine_session, |reply| SessionCommand::Page {
        op: PageOp::FetchIntercept { tx: Some(tx) },
        reply,
    })
    .await
    .is_err()
    {
        return None;
    }
    Some(spawn_fetch_listener(
        hub,
        sid,
        context_id,
        rx,
        pending_fetches,
    ))
}

/// Ensure `PageOp::FetchIntercept` is armed on all contexts matching a newly
/// added intercept (called by Wave 2 `network.addIntercept`).
#[allow(dead_code)] // Called by Wave 2 `network.addIntercept`.
pub(crate) async fn ensure_fetch_armed(
    hub: &BidiHub,
    sid: &str,
    target_contexts: Option<&[String]>,
) {
    let to_arm: Vec<(String, String, PendingFetchMap)> = {
        let guard = hub.lock().await;
        let Some(session) = guard.sessions.get(sid) else {
            return;
        };
        session
            .contexts
            .values()
            .filter(|slot| {
                !slot.fetch_armed
                    && target_contexts.is_none_or(|ctxs| ctxs.iter().any(|c| c == &slot.context_id))
            })
            .map(|slot| {
                (
                    slot.context_id.clone(),
                    slot.engine_session.clone(),
                    Arc::clone(&slot.pending_fetches),
                )
            })
            .collect()
    };
    for (cid, engine, pending) in to_arm {
        let task =
            arm_fetch_on_context(hub.clone(), sid.to_string(), cid.clone(), &engine, pending).await;
        let mut guard = hub.lock().await;
        if let Some(slot) = guard
            .sessions
            .get_mut(sid)
            .and_then(|s| s.contexts.get_mut(&cid))
        {
            if let Some(h) = task {
                slot.fetch_armed = true;
                slot.fetch_task = Some(h);
            }
        } else if let Some(h) = task {
            h.abort();
        }
    }
}

/// Disarm `PageOp::FetchIntercept` across all contexts in `sid` once no
/// intercepts remain (called by Wave 2 `network.removeIntercept`).
#[allow(dead_code)] // Called by Wave 2 `network.removeIntercept`.
pub(crate) async fn disarm_fetch_if_unused(hub: &BidiHub, sid: &str) {
    let to_disarm: Vec<(String, Option<tokio::task::JoinHandle<()>>, PendingFetchMap)> = {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return;
        };
        if !session.intercepts.is_empty() {
            return;
        }
        let mut out = Vec::new();
        for slot in session.contexts.values_mut() {
            if slot.fetch_armed {
                slot.fetch_armed = false;
                out.push((
                    slot.engine_session.clone(),
                    slot.fetch_task.take(),
                    Arc::clone(&slot.pending_fetches),
                ));
            }
        }
        out
    };
    for (engine, task, pending) in to_disarm {
        if let Some(h) = task {
            h.abort();
        }
        if let Ok(mut map) = pending.lock() {
            for (_, pf) in map.drain() {
                let _ = pf.request.resolver.send(InterceptResolution::Continue {
                    url: None,
                    method: None,
                    headers: None,
                    body: None,
                });
            }
        }
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::FetchIntercept { tx: None },
            reply,
        })
        .await;
    }
}

/// Consume engine `InterceptedRequest` pauses, match against `session.intercepts`,
/// store `BidiPendingFetch` in `pending_fetches`, and emit blocked BiDi network
/// events (or auto-continue when no intercept matches).
pub(crate) fn spawn_fetch_listener(
    hub: BidiHub,
    sid: String,
    context_id: String,
    mut rx: mpsc::Receiver<InterceptedRequest>,
    pending_fetches: PendingFetchMap,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let phase = if req.response_status == Some(401) && req.response_body.is_none() {
                "authRequired"
            } else if req.response_status.is_some() {
                "responseStarted"
            } else {
                "beforeRequestSent"
            };
            let request_id = if !req.request_id.is_empty() {
                req.request_id.clone()
            } else {
                format!(
                    "bidi-req-{}",
                    BIDI_FETCH_SEQ.fetch_add(1, Ordering::Relaxed)
                )
            };
            let ts = now_millis();

            let outcome: Result<(), (InterceptedRequest, bool)> = {
                let guard = hub.lock().await;
                let Some(session) = guard.sessions.get(&sid) else {
                    let _ = req.resolver.send(InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers: None,
                        body: None,
                    });
                    break;
                };
                let Some(slot) = session.contexts.get(&context_id) else {
                    let _ = req.resolver.send(InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers: None,
                        body: None,
                    });
                    break;
                };
                let uc = slot.user_context.clone();
                let mut matched_ids = Vec::new();
                let mut wants_response_stage = false;
                for ic in session.intercepts.values() {
                    let ctx_ok = ic
                        .contexts
                        .as_ref()
                        .is_none_or(|ctxs| ctxs.iter().any(|c| c == &context_id));
                    if !ctx_ok {
                        continue;
                    }
                    let url_ok = ic.url_patterns.is_empty()
                        || ic
                            .url_patterns
                            .iter()
                            .any(|p| super::network::url_pattern_matches_bidi(p, &req.url));
                    if !url_ok {
                        continue;
                    }
                    if ic.phases.iter().any(|p| p == "responseStarted") {
                        wants_response_stage = true;
                    }
                    if ic.phases.iter().any(|p| p == phase) {
                        matched_ids.push(ic.id.clone());
                    }
                }
                if matched_ids.is_empty() {
                    Err((req, wants_response_stage && phase == "beforeRequestSent"))
                } else {
                    let (ev_method, ev_params) = super::network::blocked_request_event(
                        &req,
                        &request_id,
                        &context_id,
                        phase,
                        &matched_ids,
                        ts,
                    );
                    let inserted = match pending_fetches.lock() {
                        Ok(mut map) if map.len() < MAX_PENDING_FETCHES_PER_CONTEXT => {
                            map.insert(
                                request_id.clone(),
                                BidiPendingFetch {
                                    request_id: request_id.clone(),
                                    context_id: context_id.clone(),
                                    phase: phase.to_string(),
                                    intercepts: matched_ids,
                                    request: req,
                                },
                            );
                            Ok(())
                        }
                        _ => Err((req, false)),
                    };
                    if inserted.is_ok() {
                        emit_event_locked(
                            session,
                            Some(&context_id),
                            Some(&uc),
                            ev_method,
                            ev_params,
                        );
                    }
                    inserted
                }
            };

            if let Err((req, need_resp_hook)) = outcome {
                if phase == "authRequired" {
                    let _ = req.resolver.send(InterceptResolution::Auth {
                        username: None,
                        password: None,
                        cancel: false,
                    });
                } else {
                    let headers = need_resp_hook.then(|| {
                        HashMap::from([
                            ("__diting_intercept_response".to_string(), "1".to_string()),
                            ("__diting_headers_unspecified".to_string(), "1".to_string()),
                        ])
                    });
                    let _ = req.resolver.send(InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers,
                        body: None,
                    });
                }
            }
        }
    })
}
