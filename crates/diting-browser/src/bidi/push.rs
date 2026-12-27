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
use super::remote_value::{BIDI_CHANNEL_PREFIX, BIDI_EV_PREFIX};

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
    let is_attachment = super::downloads::is_attachment_disposition(&row.response_headers);
    let final_url = if !row.final_url.is_empty() {
        row.final_url.as_str()
    } else if let Some(last) = row.redirects.last() {
        last.url.as_str()
    } else {
        row.url.as_str()
    };
    let (uc, need_resp_body, child_dl_match) = {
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
        let child_dl = if is_attachment && (200..=399).contains(&row.status) {
            let mut matched: Option<(String, String)> = None;
            for cf in session.extras.child_frames.values_mut() {
                if cf.top_context_id != context_id {
                    continue;
                }
                let url_hit = cf.pending_nav.as_ref().is_some_and(|(_, pu, _)| {
                    pu == &row.url || pu == final_url || row.redirects.iter().any(|h| &h.url == pu)
                });
                if url_hit && let Some((nav_id, _, _)) = cf.pending_nav.take() {
                    matched = Some((cf.frame_id.clone(), nav_id));
                    break;
                }
            }
            matched
        } else {
            if row.status > 0 {
                for cf in session.extras.child_frames.values_mut() {
                    if cf.top_context_id != context_id {
                        continue;
                    }
                    let done_src_nav = cf.pending_nav.as_ref().is_some_and(|(_, pu, from_cmd)| {
                        !from_cmd
                            && (pu == &row.url
                                || pu == final_url
                                || row.redirects.iter().any(|h| &h.url == pu))
                    });
                    if done_src_nav {
                        cf.pending_nav = None;
                    }
                }
            }
            None
        };
        let want_resp = row.status > 0
            && (child_dl.is_some()
                || super::network::has_matching_collector(session, context_id, &uc, "response"));
        (uc, want_resp, child_dl)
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

    let dl_bytes = child_dl_match
        .as_ref()
        .map(|_| resp_bytes.clone().unwrap_or_default());

    {
        let mut guard = hub.lock().await;
        let state = &mut *guard;
        let Some(session) = state.sessions.get_mut(sid) else {
            return false;
        };
        if !session.contexts.contains_key(context_id) {
            return false;
        }
        if let Some(bytes) = resp_bytes
            && super::network::has_matching_collector(session, context_id, &uc, "response")
        {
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
    }
    if let Some((frame_id, child_nav_id)) = child_dl_match {
        let suggested_filename =
            super::downloads::extract_disposition_filename(&row.response_headers)
                .or_else(|| {
                    url::Url::parse(final_url).ok().and_then(|u| {
                        u.path_segments()
                            .and_then(|mut s| s.next_back())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| "download".to_string());
        let dl = diting::diting_browser::page::PageDownload {
            url: final_url.to_string(),
            suggested_filename,
            bytes: dl_bytes.unwrap_or_default(),
        };
        super::downloads::handle_child_frame_download(
            hub,
            sid,
            &frame_id,
            &uc,
            dl,
            Some(child_nav_id),
            ts,
        )
        .await;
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
) -> Option<Option<String>> {
    let nav_id = uuid::Uuid::new_v4().to_string();
    let (uc, to_fetch): (String, Vec<(String, usize)>) = {
        let mut guard = hub.lock().await;
        let session = guard.sessions.get_mut(sid)?;
        let slot = session.contexts.get(context_id)?;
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
    let session = state.sessions.get_mut(sid)?;
    if !session.contexts.contains_key(context_id) {
        return None;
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
        let (old_realm, old_sbs, new_realm_info) = {
            let slot = session.contexts.get_mut(context_id).expect("checked");
            let old = slot.realm_id.clone();
            let sbs: Vec<String> = slot.sandbox_realms.drain().map(|(_, r)| r).collect();
            slot.url = url.clone();
            slot.title = title;
            slot.realm_id = new_realm_id();
            (old, sbs, realm_info_json(slot, None))
        };
        for sb_r in old_sbs {
            emit_event_locked(
                session,
                Some(context_id),
                Some(&uc),
                "script.realmDestroyed",
                json!({ "realm": sb_r }),
            );
        }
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
            "userContext": uc,
        });
        emit_event_locked(
            session,
            Some(context_id),
            Some(&uc),
            "browsingContext.navigationStarted",
            nav_payload.clone(),
        );
        emit_event_locked(
            session,
            Some(context_id),
            Some(&uc),
            "browsingContext.navigationCommitted",
            nav_payload.clone(),
        );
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
                "userContext": uc,
            }),
        );
    } else if !nav.history
        && let Some(att_row) = nav.rows.iter().rev().find(|r| {
            r.resource_type == "Document"
                && super::downloads::is_attachment_disposition(&r.response_headers)
        })
    {
        let effective_nav_ctx = {
            let slot = &session.contexts[context_id];
            if slot.url == "about:blank"
                && let Some(ref opener) = slot.meta.original_opener
                && session.contexts.contains_key(opener)
            {
                opener.as_str()
            } else {
                context_id
            }
        };
        emit_event_locked(
            session,
            Some(effective_nav_ctx),
            Some(&uc),
            "browsingContext.navigationStarted",
            json!({
                "context": effective_nav_ctx,
                "navigation": nav_id,
                "timestamp": ts,
                "url": att_row.url,
                "userContext": uc,
            }),
        );
        return Some(Some(nav_id));
    }
    Some(None)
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
        let mut last_attachment_nav: Option<String> = None;
        let mut peeked: Option<SessionEvent> = None;
        while let Some(event) = match peeked.take() {
            Some(ev) => Some(ev),
            None => events.recv().await,
        } {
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
                    match handle_push_navigated_event(
                        &hub,
                        &sid,
                        &context_id,
                        &engine_session_owned,
                        *nav,
                        ts,
                    )
                    .await
                    {
                        Some(att_nav) => last_attachment_nav = att_nav,
                        None => break,
                    }
                    continue;
                }
                SessionEvent::Download(dl) => {
                    let nav_opt = last_attachment_nav.take();
                    if !super::downloads::handle_page_download(
                        &hub,
                        &sid,
                        &context_id,
                        *dl,
                        nav_opt,
                        ts,
                    )
                    .await
                    {
                        break;
                    }
                    continue;
                }
                SessionEvent::SameDocument { url, kind } => {
                    // Brief yield so any concurrent `script.evaluate`/`callFunction`
                    // reply carrying the exact `BIDI_EV_PREFIX` `historyUpdated` /
                    // `fragmentNavigated` envelope stamps `last_sd_url` first.
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let ts_now = now_millis();
                    let mut guard = hub.lock().await;
                    let Some(session) = guard.sessions.get_mut(&sid) else {
                        break;
                    };
                    if !session.contexts.contains_key(&context_id) {
                        break;
                    }
                    let (uc, dup) = {
                        let slot = session.contexts.get_mut(&context_id).expect("checked");
                        let is_dup = slot.meta.last_sd_url == url
                            && ts_now.saturating_sub(slot.meta.last_sd_ts_ms) < 500;
                        slot.url = url.clone();
                        if !is_dup {
                            slot.meta.last_sd_url = url.clone();
                            slot.meta.last_sd_ts_ms = ts_now;
                        }
                        (slot.user_context.clone(), is_dup)
                    };
                    if dup {
                        continue;
                    }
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
                                    "timestamp": ts_now,
                                    "url": url,
                                    "userContext": uc,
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
                                    "timestamp": ts_now,
                                    "url": url,
                                    "userContext": uc,
                                }),
                            );
                        }
                    }
                    continue;
                }
                other => {
                    let mut pending_action = None;
                    {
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
                                if let Some(rest) = text.strip_prefix(BIDI_EV_PREFIX) {
                                    let effective_rest: std::borrow::Cow<'_, str> = if rest
                                        .contains("\"hp\":true")
                                    {
                                        match events.try_recv() {
                                            Ok(SessionEvent::Console {
                                                text: next_text, ..
                                            }) if next_text
                                                .strip_prefix(BIDI_EV_PREFIX)
                                                .and_then(|r2| {
                                                    super::log::is_hp_ps_fragment_pair(rest, r2)
                                                })
                                                .is_some() =>
                                            {
                                                let frag_url = next_text
                                                    .strip_prefix(BIDI_EV_PREFIX)
                                                    .and_then(|r2| {
                                                        super::log::is_hp_ps_fragment_pair(rest, r2)
                                                    })
                                                    .unwrap_or_default();
                                                std::borrow::Cow::Owned(
                                                        json!({"e": "fragmentNavigated", "u": frag_url, "hc": true})
                                                            .to_string(),
                                                    )
                                            }
                                            Ok(other_ev) => {
                                                peeked = Some(other_ev);
                                                std::borrow::Cow::Borrowed(rest)
                                            }
                                            Err(_) => std::borrow::Cow::Borrowed(rest),
                                        }
                                    } else {
                                        std::borrow::Cow::Borrowed(rest)
                                    };
                                    pending_action = super::log::handle_bidi_internal_ev_locked(
                                        session,
                                        &context_id,
                                        &uc,
                                        &effective_rest,
                                        ts,
                                    );
                                } else if let Some(rest) = text.strip_prefix(
                                    super::browsing_context_frames::ENGINE_FRAME_EVENT_PREFIX,
                                ) {
                                    super::browsing_context_frames::handle_engine_frame_event_locked(
                                        session,
                                        &context_id,
                                        &uc,
                                        rest,
                                        ts,
                                    );
                                } else if !text.starts_with('\0')
                                    && let Some((target_ctx, _target_realm, entry)) =
                                        super::log::resolve_and_build_log_entry_locked(
                                            session,
                                            &level,
                                            &text,
                                            &url,
                                            &context_id,
                                            &realm_id,
                                            &uc,
                                            ts,
                                        )
                                {
                                    super::hub::emit_and_buffer_log_locked(
                                        session,
                                        &target_ctx,
                                        &uc,
                                        entry,
                                    );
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
                                    "userContext": uc,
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
                                let (url, uc, barrier, nav_id) = {
                                    let slot =
                                        session.contexts.get_mut(&context_id).expect("checked");
                                    slot.title = title;
                                    slot.meta.pending_inflight_iframes = has_inflight_iframes;
                                    slot.meta.pending_parser_media = has_pending_parser_media;
                                    let nav_id =
                                        if !has_inflight_iframes && !has_pending_parser_media {
                                            slot.meta.pending_deferred_load = false;
                                            slot.meta.pending_deferred_nav_id.take()
                                        } else {
                                            slot.meta.pending_deferred_nav_id.clone()
                                        };
                                    (
                                        slot.url.clone(),
                                        slot.user_context.clone(),
                                        Arc::clone(&slot.nav_barrier),
                                        nav_id,
                                    )
                                };
                                let payload = json!({
                                    "context": context_id,
                                    "navigation": nav_id.map(Value::String).unwrap_or(Value::Null),
                                    "timestamp": ts,
                                    "url": url,
                                    "userContext": uc,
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
                                    barrier.notify_waiters();
                                }
                            }
                            SessionEvent::ParserMediaSettled => {
                                let (url, uc, barrier, emit_load, nav_id) = {
                                    let slot =
                                        session.contexts.get_mut(&context_id).expect("checked");
                                    slot.meta.pending_parser_media = false;
                                    let ready = !slot.meta.pending_inflight_iframes;
                                    let nav_id = if ready {
                                        slot.meta.pending_deferred_load = false;
                                        slot.meta.pending_deferred_nav_id.take()
                                    } else {
                                        None
                                    };
                                    (
                                        slot.url.clone(),
                                        slot.user_context.clone(),
                                        Arc::clone(&slot.nav_barrier),
                                        ready,
                                        nav_id,
                                    )
                                };
                                if emit_load {
                                    emit_event_locked(
                                        session,
                                        Some(&context_id),
                                        Some(&uc),
                                        "browsingContext.load",
                                        json!({
                                            "context": context_id,
                                            "navigation": nav_id.map(Value::String).unwrap_or(Value::Null),
                                            "timestamp": ts,
                                            "url": url,
                                            "userContext": uc,
                                        }),
                                    );
                                    barrier.notify_waiters();
                                }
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
                                        "userContext": uc,
                                    }),
                                );
                            }
                            SessionEvent::Navigated(nav) => {
                                if let Some((url, title)) = nav.landed
                                    && let Some(slot) = session.contexts.get_mut(&context_id)
                                {
                                    if !url.is_empty() {
                                        slot.url = url;
                                    }
                                    slot.title = title;
                                }
                            }
                            SessionEvent::Barrier(_)
                            | SessionEvent::Network(_)
                            | SessionEvent::Download(_)
                            | SessionEvent::SameDocument { .. } => {}
                        }
                    }
                    if let Some(act) = pending_action {
                        super::popup::run_async_actions(&hub, &sid, vec![act]).await;
                    }
                }
            }
        }
    });
    Some(handle)
}

/// Resolve W3C BiDi `unhandledPromptBehavior` into `"accept"`, `"dismiss"`, or `"ignore"`.
pub(crate) fn resolve_prompt_handler(policy: &Value, kind: &str) -> &'static str {
    let default_for_kind = match kind {
        "file" => "ignore",
        "beforeunload" | "beforeUnload" => "accept",
        _ => "dismiss",
    };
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
            .unwrap_or(default_for_kind)
    } else {
        default_for_kind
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
                    let mut payload = json!({
                        "context": context_id,
                        "type": pause.kind,
                        "message": pause.message,
                        "handler": handler,
                        "userContext": uc,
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
                }
                if handler == "ignore" {
                    if let Ok(mut pending) = pending_dialog.lock() {
                        *pending = Some(BidiPendingDialog {
                            kind: pause.kind.clone(),
                            message: pause.message.clone(),
                            default_prompt: pause.default_prompt.clone(),
                            resolver: pause.resolver.clone(),
                        });
                    }
                    None
                } else {
                    let accept = handler == "accept";
                    let text =
                        (accept && pause.kind == "prompt").then(|| pause.default_prompt.clone());
                    let mut closed = json!({
                        "context": context_id,
                        "accepted": accept,
                        "type": pause.kind,
                        "userContext": uc,
                    });
                    if let Some(ref t) = text {
                        closed["userText"] = json!(t);
                    }
                    emit_event_locked(
                        session,
                        Some(&context_id),
                        Some(&uc),
                        "browsingContext.userPromptClosed",
                        closed,
                    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_prompt_handler_applies_w3c_bidi_per_type_defaults() {
        // Unspecified capability (`Value::Null`): file => ignore, beforeunload => accept, others => dismiss.
        assert_eq!(resolve_prompt_handler(&Value::Null, "file"), "ignore");
        assert_eq!(
            resolve_prompt_handler(&Value::Null, "beforeunload"),
            "accept"
        );
        assert_eq!(resolve_prompt_handler(&Value::Null, "alert"), "dismiss");
        assert_eq!(resolve_prompt_handler(&Value::Null, "confirm"), "dismiss");
        assert_eq!(resolve_prompt_handler(&Value::Null, "prompt"), "dismiss");

        // String shorthand applies across all prompt types including file.
        assert_eq!(resolve_prompt_handler(&json!("accept"), "file"), "accept");
        assert_eq!(
            resolve_prompt_handler(&json!("accept and notify"), "file"),
            "accept"
        );
        assert_eq!(resolve_prompt_handler(&json!("dismiss"), "file"), "dismiss");
        assert_eq!(
            resolve_prompt_handler(&json!("dismiss and notify"), "file"),
            "dismiss"
        );
        assert_eq!(resolve_prompt_handler(&json!("ignore"), "alert"), "ignore");

        // Object policy prefers type key, then `default`, then per-type W3C default.
        let obj = json!({"file": "ignore", "default": "accept"});
        assert_eq!(resolve_prompt_handler(&obj, "file"), "ignore");
        assert_eq!(resolve_prompt_handler(&obj, "alert"), "accept");
        let only_alert = json!({"alert": "accept"});
        assert_eq!(resolve_prompt_handler(&only_alert, "file"), "ignore");
        assert_eq!(
            resolve_prompt_handler(&only_alert, "beforeunload"),
            "accept"
        );
        assert_eq!(resolve_prompt_handler(&only_alert, "alert"), "accept");
    }
}
