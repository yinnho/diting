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
use std::time::Duration;

use diting::diting_browser::page::NetworkEvent;
use diting::diting_js::ops::DialogPause;
use diting::diting_net::{InterceptResolution, InterceptedRequest};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::session::{
    PageNavigation, PageOp, SameDocumentKind, SessionCommand, SessionEvent, send_command,
};

use super::hub::{
    BidiHub, BidiPendingDialog, BidiPendingFetch, PendingDialogSlot, PendingFetchMap,
    emit_event_locked, has_event_subscriber_locked, new_realm_id, now_millis, realm_info_json,
};
use super::remote_value::BIDI_CHANNEL_PREFIX;

static BIDI_FETCH_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_PENDING_FETCHES_PER_CONTEXT: usize = 1024;

/// If the session already has global or per-userContext extra headers configured,
/// apply the merged set onto a freshly created context once its slot lands in
/// `session.contexts`.
async fn maybe_apply_initial_extra_headers(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    engine_session: &str,
) {
    let has_extra = {
        let guard = hub.lock().await;
        guard.sessions.get(sid).is_some_and(|s| {
            !s.extras.extra_headers_global.is_empty() || !s.extras.extra_headers_by_uc.is_empty()
        })
    };
    if !has_extra {
        return;
    }
    let hub = hub.clone();
    let sid = sid.to_string();
    let cid = context_id.to_string();
    let engine = engine_session.to_string();
    tokio::spawn(async move {
        for attempt in 0..30 {
            let merged_opt = {
                let guard = hub.lock().await;
                let Some(sess) = guard.sessions.get(&sid) else {
                    return;
                };
                sess.contexts.get(&cid).map(|slot| {
                    super::network::merge_extra_headers_for_slot(
                        &sess.extras,
                        &slot.context_id,
                        &slot.user_context,
                    )
                })
            };
            if let Some(merged) = merged_opt {
                if !merged.is_empty() {
                    let _ = send_command(&engine, |reply| SessionCommand::Page {
                        op: PageOp::ExtraHeaders { headers: merged },
                        reply,
                    })
                    .await;
                }
                return;
            }
            if attempt < 5 {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    });
}

async fn handle_push_network_event(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    engine_session: &str,
    row: NetworkEvent,
    ts: u64,
) -> bool {
    let (uc, need_resp_body) = {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return false;
        };
        let Some(slot) = session.contexts.get(context_id) else {
            return false;
        };
        let uc = slot.user_context.clone();
        if let Some(ref pd) = row.post_data
            && !pd.is_empty()
            && !super::network::was_request_body_collected(&row.request_id)
            && super::network::has_matching_collector(session, context_id, &uc, "request")
        {
            super::network::store_collected_data_locked(
                session,
                &row.request_id,
                context_id,
                &uc,
                "request",
                pd.as_bytes().to_vec(),
            );
        }
        let want_resp = row.status > 0
            && super::network::has_matching_collector(session, context_id, &uc, "response");
        (uc, want_resp)
    };

    let resp_bytes = if need_resp_body {
        super::network::fetch_response_bytes_from_engine(
            engine_session,
            &row.request_id,
            row.body_size,
        )
        .await
    } else {
        None
    };

    let mut guard = hub.lock().await;
    let state = &mut *guard;
    let Some(session) = state.sessions.get_mut(sid) else {
        return false;
    };
    if !session.contexts.contains_key(context_id) {
        return false;
    }
    if let Some(bytes) = resp_bytes {
        super::network::store_collected_data_locked(
            session,
            &row.request_id,
            context_id,
            &uc,
            "response",
            bytes,
        );
    }
    let jar = session
        .user_contexts
        .get(&uc)
        .and_then(|rk| state.contexts_reg.jar(rk));
    for (method, params) in super::network::project_network_event_with_ctx(
        &row,
        context_id,
        Some(&uc),
        None,
        ts,
        jar.as_deref(),
    ) {
        emit_event_locked(session, Some(context_id), Some(&uc), method, params);
    }
    true
}

async fn handle_push_navigated_event(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    engine_session: &str,
    nav: PageNavigation,
    ts: u64,
) -> bool {
    let nav_id = uuid::Uuid::new_v4().to_string();
    let (uc, to_fetch): (String, Vec<(String, usize)>) = {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return false;
        };
        let Some(slot) = session.contexts.get(context_id) else {
            return false;
        };
        let uc = slot.user_context.clone();
        let mut fetch_list = Vec::new();
        if !nav.history {
            let want_req =
                super::network::has_matching_collector(session, context_id, &uc, "request");
            let want_resp =
                super::network::has_matching_collector(session, context_id, &uc, "response");
            for row in &nav.rows {
                if want_req
                    && let Some(ref pd) = row.post_data
                    && !pd.is_empty()
                    && !super::network::was_request_body_collected(&row.request_id)
                {
                    super::network::store_collected_data_locked(
                        session,
                        &row.request_id,
                        context_id,
                        &uc,
                        "request",
                        pd.as_bytes().to_vec(),
                    );
                }
                if want_resp && row.status > 0 {
                    fetch_list.push((row.request_id.clone(), row.body_size));
                }
            }
        }
        (uc, fetch_list)
    };

    let mut fetched_bodies: Vec<(String, Vec<u8>)> = Vec::new();
    for (req_id, body_size) in to_fetch {
        if let Some(bytes) =
            super::network::fetch_response_bytes_from_engine(engine_session, &req_id, body_size)
                .await
        {
            fetched_bodies.push((req_id, bytes));
        }
    }

    let mut guard = hub.lock().await;
    let state = &mut *guard;
    let Some(session) = state.sessions.get_mut(sid) else {
        return false;
    };
    if !session.contexts.contains_key(context_id) {
        return false;
    }
    for (req_id, bytes) in fetched_bodies {
        super::network::store_collected_data_locked(
            session, &req_id, context_id, &uc, "response", bytes,
        );
    }
    let jar = session
        .user_contexts
        .get(&uc)
        .and_then(|rk| state.contexts_reg.jar(rk));
    if !nav.history {
        for row in &nav.rows {
            for (method, params) in super::network::project_network_event_with_ctx(
                row,
                context_id,
                Some(&uc),
                Some(&nav_id),
                ts,
                jar.as_deref(),
            ) {
                emit_event_locked(session, Some(context_id), Some(&uc), method, params);
            }
        }
    }
    if let Some((url, title)) = nav.landed {
        let (old_realm, new_realm_info) = {
            let slot = session.contexts.get_mut(context_id).expect("checked");
            let old = slot.realm_id.clone();
            slot.url = url.clone();
            slot.title = title;
            slot.realm_id = new_realm_id();
            slot.sandbox_realms.clear();
            (old, realm_info_json(slot, None))
        };
        emit_event_locked(
            session,
            Some(context_id),
            Some(&uc),
            "script.realmDestroyed",
            json!({ "realm": old_realm }),
        );
        emit_event_locked(
            session,
            Some(context_id),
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
            Some(context_id),
            Some(&uc),
            "browsingContext.domContentLoaded",
            nav_payload.clone(),
        );
        emit_event_locked(
            session,
            Some(context_id),
            Some(&uc),
            "browsingContext.load",
            nav_payload,
        );
    } else if let Some((unreachable_url, _err)) = nav.error_doc {
        emit_event_locked(
            session,
            Some(context_id),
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
    true
}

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

    maybe_apply_initial_extra_headers(&hub, &sid, &context_id, engine_session).await;
    let engine_session_owned = engine_session.to_string();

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
            match event {
                SessionEvent::Network(row) => {
                    if !handle_push_network_event(
                        &hub,
                        &sid,
                        &context_id,
                        &engine_session_owned,
                        *row,
                        ts,
                    )
                    .await
                    {
                        break;
                    }
                    continue;
                }
                SessionEvent::Navigated(nav) => {
                    if !handle_push_navigated_event(
                        &hub,
                        &sid,
                        &context_id,
                        &engine_session_owned,
                        *nav,
                        ts,
                    )
                    .await
                    {
                        break;
                    }
                    continue;
                }
                other => {
                    let mut guard = hub.lock().await;
                    let Some(session) = guard.sessions.get_mut(&sid) else {
                        break;
                    };
                    if !session.contexts.contains_key(&context_id) {
                        break;
                    }
                    match other {
                        SessionEvent::Console { level, text, url } => {
                            let (realm_id, uc) = {
                                let slot = &session.contexts[&context_id];
                                (slot.realm_id.clone(), slot.user_context.clone())
                            };
                            if let Some(rest) = text.strip_prefix(BIDI_CHANNEL_PREFIX) {
                                if let Ok(payload) = serde_json::from_str::<Value>(rest)
                                    && let Some(channel) =
                                        payload.get("channel").and_then(Value::as_str)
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
                                                "userContext": uc,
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
                            if let Some(entry) = super::log::console_event_to_log_entry_with_uc(
                                &level,
                                &text,
                                &url,
                                &context_id,
                                &realm_id,
                                Some(&uc),
                                ts,
                            ) {
                                super::hub::emit_and_buffer_log_locked(
                                    session,
                                    &context_id,
                                    &uc,
                                    entry,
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
                        SessionEvent::Download(_)
                        | SessionEvent::Barrier(_)
                        | SessionEvent::Network(_)
                        | SessionEvent::Navigated(_) => {}
                    }
                }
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
                let upb = session
                    .extras
                    .uc_unhandled_prompt
                    .get(&uc)
                    .unwrap_or(&session.unhandled_prompt_behavior);
                let handler = resolve_prompt_handler(upb, &pause.kind);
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
/// added intercept (called by `network.addIntercept`).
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
/// intercepts remain (called by `network.removeIntercept`).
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
                let _ = pf.request.resolver.send(InterceptResolution::Fail {
                    reason: "Aborted".to_string(),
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

fn phase_event_method(phase: &str) -> &'static str {
    match phase {
        "responseStarted" => "network.responseStarted",
        "authRequired" => "network.authRequired",
        _ => "network.beforeRequestSent",
    }
}

fn phase_dedup_bit(phase: &str) -> u8 {
    match phase {
        "responseStarted" => super::network::PHASE_RESPONSE_STARTED,
        "authRequired" => super::network::PHASE_AUTH_REQUIRED,
        _ => super::network::PHASE_BEFORE_REQUEST,
    }
}

/// Consume engine `InterceptedRequest` pauses, match against `session.intercepts`,
/// store `BidiPendingFetch` in `pending_fetches`, and emit blocked BiDi network
/// events (or auto-continue when no intercept matches or no client subscribes to
/// the corresponding phase event).
pub(crate) fn spawn_fetch_listener(
    hub: BidiHub,
    sid: String,
    context_id: String,
    mut rx: mpsc::Receiver<InterceptedRequest>,
    pending_fetches: PendingFetchMap,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(req) = rx.recv().await {
            let phase =
                if matches!(req.response_status, Some(401 | 407)) && req.response_body.is_none() {
                    "authRequired"
                } else if req.response_status.is_some() {
                    "responseStarted"
                } else {
                    "beforeRequestSent"
                };
            let has_engine_id = !req.request_id.is_empty();
            let request_id = if has_engine_id {
                req.request_id.clone()
            } else {
                format!(
                    "bidi-req-{}",
                    BIDI_FETCH_SEQ.fetch_add(1, Ordering::Relaxed)
                )
            };
            let is_doc = req.resource_type == "Document";
            let ts = now_millis();

            let outcome: Result<(), (InterceptedRequest, bool)> = {
                let mut guard = hub.lock().await;
                let state = &mut *guard;
                let Some(session) = state.sessions.get_mut(&sid) else {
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
                let jar = session
                    .user_contexts
                    .get(&uc)
                    .and_then(|rk| state.contexts_reg.jar(rk));

                // Capture request body data early on `beforeRequestSent` so
                // `getData`/`disownData` work while the request is blocked.
                if phase == "beforeRequestSent"
                    && let Some(ref post_bytes) = req.post_data
                    && !post_bytes.is_empty()
                    && super::network::has_matching_collector(session, &context_id, &uc, "request")
                {
                    super::network::store_collected_data_locked(
                        session,
                        &request_id,
                        &context_id,
                        &uc,
                        "request",
                        post_bytes.clone(),
                    );
                    super::network::mark_request_body_collected(&request_id);
                }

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
                    if ic
                        .phases
                        .iter()
                        .any(|p| p == "responseStarted" || p == "authRequired")
                    {
                        wants_response_stage = true;
                    }
                    if ic.phases.iter().any(|p| p == phase) {
                        matched_ids.push(ic.id.clone());
                    }
                }
                matched_ids.sort_by_key(|id| super::network::intercept_order_seq(id));

                // Emit non-blocked `responseStarted` ahead of `authRequired` if not yet emitted.
                if phase == "authRequired"
                    && !super::network::has_emitted_phase(
                        &request_id,
                        super::network::PHASE_RESPONSE_STARTED,
                    )
                {
                    let (rs_m, rs_p) = super::network::unblocked_pause_event(
                        &req,
                        &request_id,
                        &context_id,
                        Some(&uc),
                        "responseStarted",
                        ts,
                        jar.as_deref(),
                    );
                    emit_event_locked(session, Some(&context_id), Some(&uc), rs_m, rs_p);
                    super::network::mark_emitted_phase(
                        &request_id,
                        &context_id,
                        &req.url,
                        is_doc,
                        super::network::PHASE_RESPONSE_STARTED,
                    );
                }

                let has_phase_sub = has_event_subscriber_locked(
                    session,
                    phase_event_method(phase),
                    Some(&context_id),
                    Some(&uc),
                );
                let should_block = !matched_ids.is_empty() && has_phase_sub;

                if !should_block {
                    if (phase == "beforeRequestSent" || phase == "authRequired")
                        && (has_engine_id || is_doc)
                    {
                        let (ev_m, ev_p) = super::network::unblocked_pause_event(
                            &req,
                            &request_id,
                            &context_id,
                            Some(&uc),
                            phase,
                            ts,
                            jar.as_deref(),
                        );
                        emit_event_locked(session, Some(&context_id), Some(&uc), ev_m, ev_p);
                        super::network::mark_emitted_phase(
                            &request_id,
                            &context_id,
                            &req.url,
                            is_doc,
                            phase_dedup_bit(phase),
                        );
                    }
                    Err((req, wants_response_stage && phase == "beforeRequestSent"))
                } else {
                    let (ev_method, ev_params) = super::network::blocked_request_event(
                        &req,
                        &request_id,
                        &context_id,
                        Some(&uc),
                        phase,
                        &matched_ids,
                        ts,
                        jar.as_deref(),
                    );
                    let req_url = req.url.clone();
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
                        super::network::mark_emitted_phase(
                            &request_id,
                            &context_id,
                            &req_url,
                            is_doc,
                            phase_dedup_bit(phase),
                        );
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
