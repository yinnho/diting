//! Classic WebDriver (`webdriver.rs`) <-> WebDriver BiDi (`bidi/hub.rs`) bridge hooks.
//!
//! Keeps Classic sessions upgraded with `webSocketUrl: true` synchronized with
//! `BidiHub` (shared `IsolatedContext` cookie jar / cache / storage partition,
//! window create/close, navigation events, and console event forwarding).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::context_registry::IsolatedContext;
use crate::session::{PageOp, SessionCommand, send_command};

use super::hub::{
    BidiHub, BidiSession, DEFAULT_USER_CONTEXT, build_armed_context_slot, close_bidi_session,
    context_info_json, emit_console_calls, emit_event_locked, install_bidi_init_script_on_context,
    new_realm_id, now_millis, realm_info_json, teardown_context_slot,
};

/// Inspect a Classic `POST /session` request body to check whether the caller
/// requested BiDi upgrade (`"webSocketUrl": true`) in `alwaysMatch`,
/// `firstMatch`, or legacy `desiredCapabilities`.
pub(crate) fn parse_web_socket_url_requested(body: &Value) -> bool {
    if let Some(caps) = body.get("capabilities") {
        if caps
            .get("alwaysMatch")
            .and_then(|m| m.get("webSocketUrl"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return true;
        }
        if let Some(first_match) = caps.get("firstMatch").and_then(Value::as_array)
            && first_match
                .iter()
                .any(|m| m.get("webSocketUrl").and_then(Value::as_bool) == Some(true))
        {
            return true;
        }
    }
    body.get("desiredCapabilities")
        .and_then(|d| d.get("webSocketUrl"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Extract `acceptInsecureCerts` from W3C `capabilities` (`alwaysMatch` / `firstMatch`).
pub(crate) fn parse_accept_insecure_certs(body: &Value) -> bool {
    let caps = body.get("capabilities").unwrap_or(body);
    if let Some(v) = caps
        .get("alwaysMatch")
        .and_then(|m| m.get("acceptInsecureCerts"))
        .and_then(Value::as_bool)
    {
        return v;
    }
    if let Some(arr) = caps.get("firstMatch").and_then(Value::as_array) {
        for item in arr {
            if let Some(v) = item.get("acceptInsecureCerts").and_then(Value::as_bool) {
                return v;
            }
        }
    }
    false
}

/// Extract `unhandledPromptBehavior` from W3C `capabilities` (`Value::Null`
/// when unspecified so per-prompt W3C BiDi defaults apply, e.g. `file: "ignore"`).
pub(crate) fn parse_unhandled_prompt_behavior(body: &Value) -> Value {
    let caps = body.get("capabilities").unwrap_or(body);
    if let Some(v) = caps
        .get("alwaysMatch")
        .and_then(|m| m.get("unhandledPromptBehavior"))
        .filter(|v| v.is_string() || v.is_object())
    {
        return v.clone();
    }
    if let Some(arr) = caps.get("firstMatch").and_then(Value::as_array) {
        for item in arr {
            if let Some(v) = item
                .get("unhandledPromptBehavior")
                .filter(|v| v.is_string() || v.is_object())
            {
                return v.clone();
            }
        }
    }
    Value::Null
}

/// Attach a newly created Classic WebDriver session (`webSocketUrl: true`) to
/// `BidiHub` with `is_standalone: false`, sharing the same `IsolatedContext`
/// (cookie jar, HTTP cache, origin context, storage partition) and initial tab.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn attach_classic_session(
    hub: &BidiHub,
    sid: String,
    handle: String,
    engine_session: String,
    mut isolated_ctx: IsolatedContext,
    accept_insecure_certs: bool,
    unhandled_prompt_behavior: Value,
    classic_wd: Option<crate::webdriver::WdHubWeak>,
) {
    let reg_key = format!("classic:{sid}:{DEFAULT_USER_CONTEXT}");
    isolated_ctx.id = reg_key.clone();
    // Ensure a deterministic DPR = 1.0 on the upgraded Classic session so
    // screenshot / viewport measurements never vary with random stealth personas.
    let _ = send_command(&engine_session, |reply| SessionCommand::Emulate {
        op: crate::session::EmulateOp::DeviceMetrics {
            width: 1280.0,
            height: 720.0,
            mobile: false,
            ratio: 1.0,
            panel: None,
            orientation: None,
        },
        reply,
    })
    .await;
    let file_ignore =
        super::push::resolve_prompt_handler(&unhandled_prompt_behavior, "file") == "ignore";
    super::lifecycle::install_file_prompt_cfg(&engine_session, file_ignore).await;
    let slot = build_armed_context_slot(
        hub,
        &sid,
        handle.clone(),
        engine_session,
        DEFAULT_USER_CONTEXT,
        false,
    )
    .await;

    let mut user_contexts = HashMap::new();
    user_contexts.insert(DEFAULT_USER_CONTEXT.to_string(), reg_key);
    let mut contexts = HashMap::new();
    contexts.insert(handle.clone(), slot);

    let session = BidiSession {
        is_standalone: false,
        default_user_context: DEFAULT_USER_CONTEXT.to_string(),
        user_contexts,
        contexts,
        context_order: vec![handle],
        in_flight_contexts: Default::default(),
        clients: HashMap::new(),
        intercepts: HashMap::new(),
        bidi_init_scripts: HashMap::new(),
        accept_insecure_certs,
        unhandled_prompt_behavior,
        cache_behavior_global: "default".to_string(),
        extras: super::hub::BidiSessionExtras {
            classic_wd,
            ..Default::default()
        },
    };

    let mut guard = hub.lock().await;
    guard.contexts_reg.insert(isolated_ctx);
    guard.sessions.insert(sid, session);
}

/// Mirror a new Classic WebDriver window (`POST /session/:sid/window/new`) into
/// `BidiHub` if `sid` is BiDi-enabled.
pub(crate) async fn attach_classic_window(
    hub: &BidiHub,
    sid: &str,
    handle: String,
    engine_session: String,
) {
    let (has_intercepts, init_scripts, cache_bypass, accept_insecure) = {
        let guard = hub.lock().await;
        let Some(session) = guard.sessions.get(sid) else {
            return;
        };
        let scripts: Vec<(String, String, bool)> = session
            .bidi_init_scripts
            .values()
            .filter(|sc| {
                sc.contexts.is_none()
                    && sc
                        .user_contexts
                        .as_ref()
                        .is_none_or(|ucs| ucs.iter().any(|u| u == DEFAULT_USER_CONTEXT))
            })
            .map(|sc| (sc.id.clone(), sc.compiled_source.clone(), sc.needs_priv))
            .collect();
        (
            !session.intercepts.is_empty(),
            scripts,
            session.cache_behavior_global == "bypass",
            session.accept_insecure_certs,
        )
    };

    if accept_insecure {
        let _ = send_command(&engine_session, |reply| SessionCommand::Page {
            op: PageOp::IgnoreCertErrors { ignore: true },
            reply,
        })
        .await;
    }
    if cache_bypass {
        let _ = send_command(&engine_session, |reply| SessionCommand::Page {
            op: PageOp::CacheDisabled { disabled: true },
            reply,
        })
        .await;
    }

    let mut installed = Vec::new();
    for (sc_id, src, needs_priv) in init_scripts {
        let pfx = if needs_priv {
            "__diting_bidi_preload"
        } else {
            "bidi"
        };
        let eng_id = format!("{pfx}:{sc_id}:{handle}");
        if install_bidi_init_script_on_context(&engine_session, eng_id.clone(), src)
            .await
            .is_ok()
        {
            installed.push((sc_id, eng_id));
        }
    }

    let slot = build_armed_context_slot(
        hub,
        sid,
        handle.clone(),
        engine_session,
        DEFAULT_USER_CONTEXT,
        has_intercepts,
    )
    .await;

    let orphan = {
        let mut guard = hub.lock().await;
        if let Some(session) = guard.sessions.get_mut(sid) {
            let info = context_info_json(&slot);
            let r_info = realm_info_json(&slot, None);
            session.contexts.insert(handle.clone(), slot);
            session.context_order.push(handle.clone());
            for (sc_id, eng_id) in installed {
                if let Some(sc) = session.bidi_init_scripts.get_mut(&sc_id) {
                    sc.engine_script_ids.insert(handle.clone(), eng_id);
                }
            }
            emit_event_locked(
                session,
                Some(&handle),
                Some(DEFAULT_USER_CONTEXT),
                "browsingContext.contextCreated",
                info,
            );
            emit_event_locked(
                session,
                Some(&handle),
                Some(DEFAULT_USER_CONTEXT),
                "script.realmCreated",
                r_info,
            );
            None
        } else {
            Some(slot)
        }
    };
    if let Some(slot) = orphan {
        teardown_context_slot(slot, false).await;
    }
}

/// Propagate a BiDi-created top-level context into the linked Classic `WdHub`
/// (drops `BidiHub` lock before locking `WdHub` to avoid lock-order cycles).
pub(crate) async fn sync_bidi_window_added(hub: &BidiHub, sid: &str, handle: &str, engine: &str) {
    let wd = {
        let guard = hub.lock().await;
        guard
            .sessions
            .get(sid)
            .and_then(|s| s.extras.classic_wd.clone())
    };
    if let Some(wd) = wd {
        crate::webdriver::bidi_sync_add_window(&wd, sid, handle.to_string(), engine.to_string())
            .await;
    }
}

/// Propagate a BiDi-closed top-level context removal into the linked Classic `WdHub`.
pub(crate) async fn sync_bidi_window_removed(hub: &BidiHub, sid: &str, handle: &str) {
    let wd = {
        let guard = hub.lock().await;
        guard
            .sessions
            .get(sid)
            .and_then(|s| s.extras.classic_wd.clone())
    };
    if let Some(wd) = wd {
        crate::webdriver::bidi_sync_remove_window(&wd, sid, handle).await;
    }
}

/// Remove a Classic WebDriver window (`DELETE /session/:sid/window`) from `BidiHub`
/// (Classic owns closing the underlying engine session).
pub(crate) async fn detach_classic_window(hub: &BidiHub, sid: &str, handle: &str) {
    let (slot, cleared_ids) = {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return;
        };
        let Some(slot) = session.contexts.remove(handle) else {
            return;
        };
        session.context_order.retain(|c| c != handle);
        for sc in session.bidi_init_scripts.values_mut() {
            sc.engine_script_ids.remove(handle);
        }
        let info = context_info_json(&slot);
        let uc = slot.user_context.clone();
        session
            .extras
            .log_buffer
            .retain(|(cid, _, _)| cid != handle);
        let old_kids: Vec<_> = session
            .extras
            .child_frames
            .values()
            .filter(|cf| cf.top_context_id == handle)
            .cloned()
            .collect();
        let mut cleared_ids: Vec<String> = old_kids.iter().map(|cf| cf.frame_id.clone()).collect();
        cleared_ids.push(handle.to_string());
        session
            .extras
            .child_frames
            .retain(|_, cf| cf.top_context_id != handle);
        for sc in session.extras.screencasts.values_mut() {
            if sc.context_id == handle {
                sc.abort_task();
            }
        }
        session
            .extras
            .screencasts
            .retain(|_, sc| sc.context_id != handle);
        let live_cws: std::collections::HashSet<String> = session
            .contexts
            .values()
            .map(super::browsing_context::effective_cw)
            .collect();
        session
            .extras
            .client_windows
            .retain(|k, _| live_cws.contains(k));
        session
            .extras
            .client_window_order
            .retain(|k| live_cws.contains(k));
        for cf in &old_kids {
            for sb_r in cf.sandbox_realms.values() {
                emit_event_locked(
                    session,
                    Some(&cf.frame_id),
                    Some(&uc),
                    "script.realmDestroyed",
                    json!({ "realm": sb_r }),
                );
            }
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(&uc),
                "script.realmDestroyed",
                json!({ "realm": cf.realm_id }),
            );
        }
        for sb_r in slot.sandbox_realms.values() {
            emit_event_locked(
                session,
                Some(handle),
                Some(&uc),
                "script.realmDestroyed",
                json!({ "realm": sb_r }),
            );
        }
        emit_event_locked(
            session,
            Some(handle),
            Some(&uc),
            "script.realmDestroyed",
            json!({ "realm": slot.realm_id }),
        );
        emit_event_locked(
            session,
            Some(handle),
            Some(&uc),
            "browsingContext.contextDestroyed",
            info,
        );
        (slot, cleared_ids)
    };
    super::input::clear_input_state_for_contexts(sid, &cleared_ids);
    teardown_context_slot(slot, false).await;
}

/// Detach and clean up a Classic-backed BiDi session when Classic `DELETE /session/:sid`
/// or stale session reaping terminates it.
pub(crate) async fn detach_classic_session(hub: &BidiHub, sid: &str) {
    let _ = close_bidi_session(hub, sid).await;
}

/// Forward console calls captured during Classic `execute/sync` / `execute/async`
/// to BiDi subscribers.
pub(crate) async fn emit_classic_console_calls(
    hub: &BidiHub,
    sid: &str,
    handle: &str,
    calls: Vec<(String, String, String)>,
) {
    emit_console_calls(hub, sid, handle, calls).await;
}

/// Emit BiDi navigation lifecycle events when Classic `POST /session/:sid/url` or
/// `refresh` navigates a shared tab.
pub(crate) async fn emit_classic_nav_event(hub: &BidiHub, sid: &str, handle: &str, url: &str) {
    let ts = now_millis();
    let nav_id = uuid::Uuid::new_v4().to_string();
    let mut guard = hub.lock().await;
    let Some(session) = guard.sessions.get_mut(sid) else {
        return;
    };
    let Some(slot) = session.contexts.get_mut(handle) else {
        return;
    };
    let old_realm = slot.realm_id.clone();
    let old_sbs: Vec<String> = slot.sandbox_realms.drain().map(|(_, r)| r).collect();
    slot.url = url.to_string();
    slot.realm_id = new_realm_id();
    let new_realm_info = realm_info_json(slot, None);
    let uc = slot.user_context.clone();
    for sb_r in old_sbs {
        emit_event_locked(
            session,
            Some(handle),
            Some(&uc),
            "script.realmDestroyed",
            json!({ "realm": sb_r }),
        );
    }
    emit_event_locked(
        session,
        Some(handle),
        Some(&uc),
        "script.realmDestroyed",
        json!({ "realm": old_realm }),
    );
    emit_event_locked(
        session,
        Some(handle),
        Some(&uc),
        "script.realmCreated",
        new_realm_info,
    );
    let payload = json!({
        "context": handle,
        "navigation": nav_id,
        "timestamp": ts,
        "url": url,
    });
    emit_event_locked(
        session,
        Some(handle),
        Some(&uc),
        "browsingContext.domContentLoaded",
        payload.clone(),
    );
    emit_event_locked(
        session,
        Some(handle),
        Some(&uc),
        "browsingContext.load",
        payload,
    );
}
