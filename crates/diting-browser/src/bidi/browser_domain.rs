//! W3C WebDriver BiDi `browser` module:
//! - `browser.getUserContexts`
//! - `browser.createUserContext`
//! - `browser.removeUserContext`
//! - `browser.close`

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::context_registry::BrowserContextRegistry;

use super::envelope::BidiError;
use super::hub::{
    BidiHub, DEFAULT_USER_CONTEXT, close_bidi_session, context_info_json, emit_event_locked,
    teardown_context_slot,
};

pub(crate) async fn dispatch(
    hub: &BidiHub,
    client_id: u64,
    socket_sid: &Arc<RwLock<Option<String>>>,
    method: &str,
    params: &Value,
) -> Result<(Value, bool), BidiError> {
    match method {
        "browser.getUserContexts" => Ok((handle_get_user_contexts(hub, socket_sid).await?, false)),
        "browser.createUserContext" => Ok((
            handle_create_user_context(hub, client_id, socket_sid, params).await?,
            false,
        )),
        "browser.removeUserContext" => Ok((
            handle_remove_user_context(hub, socket_sid, params).await?,
            false,
        )),
        "browser.close" => Ok((handle_close(hub, socket_sid).await?, true)),
        _ => Err(BidiError::unknown_command(format!(
            "unknown browser command: {method}"
        ))),
    }
}

pub(crate) async fn handle_get_user_contexts(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;
    let guard = hub.lock().await;
    let session = guard
        .sessions
        .get(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    let mut others: Vec<String> = session
        .user_contexts
        .keys()
        .filter(|k| k.as_str() != DEFAULT_USER_CONTEXT)
        .cloned()
        .collect();
    others.sort();
    let mut list = Vec::with_capacity(others.len() + 1);
    if session.user_contexts.contains_key(DEFAULT_USER_CONTEXT) {
        list.push(json!({ "userContext": DEFAULT_USER_CONTEXT }));
    }
    for uc in others {
        list.push(json!({ "userContext": uc }));
    }
    Ok(json!({ "userContexts": list }))
}

fn parse_proxy_config(params: &Value) -> Result<(Option<String>, Option<String>), BidiError> {
    let Some(proxy_val) = params.get("proxy") else {
        return Ok((None, None));
    };
    if proxy_val.is_null() {
        return Ok((None, None));
    }
    let Some(obj) = proxy_val.as_object() else {
        return Err(BidiError::invalid_argument("proxy must be an object"));
    };
    let proxy_type = obj
        .get("proxyType")
        .and_then(Value::as_str)
        .unwrap_or("direct");
    match proxy_type {
        "direct" | "system" | "autodetect" | "pac" => Ok((None, None)),
        "manual" => {
            let raw_proxy = obj
                .get("httpProxy")
                .and_then(Value::as_str)
                .or_else(|| obj.get("sslProxy").and_then(Value::as_str))
                .or_else(|| obj.get("socksProxy").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if s.contains("://") {
                        s.to_string()
                    } else if obj.get("socksProxy").is_some()
                        && obj.get("httpProxy").is_none()
                        && obj.get("sslProxy").is_none()
                    {
                        format!("socks5://{s}")
                    } else {
                        format!("http://{s}")
                    }
                });
            let bypass = obj
                .get("noProxy")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .filter(|s| !s.is_empty());
            Ok((raw_proxy, bypass))
        }
        other => Err(BidiError::invalid_argument(format!(
            "unsupported proxyType: {other}"
        ))),
    }
}

pub(crate) async fn handle_create_user_context(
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
    let (proxy_url, proxy_bypass) = parse_proxy_config(params)?;

    let uc_id = uuid::Uuid::new_v4().simple().to_string();
    let reg_key = format!("bidi:{sid}:{uc_id}");

    let mut guard = hub.lock().await;
    if !guard.sessions.contains_key(&sid) {
        return Err(BidiError::invalid_session_id("session not found"));
    }
    let mut iso = BrowserContextRegistry::new_isolated(
        reg_key.clone(),
        Some(client_id),
        proxy_url,
        format!("bidi:{sid}:{uc_id}"),
        vec![format!("bidi:{sid}:{uc_id}::")],
    );
    iso.proxy_bypass_list = proxy_bypass;
    guard.contexts_reg.insert(iso);
    if let Some(session) = guard.sessions.get_mut(&sid) {
        session.user_contexts.insert(uc_id.clone(), reg_key);
    }
    Ok(json!({ "userContext": uc_id }))
}

pub(crate) async fn handle_remove_user_context(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
    params: &Value,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;
    let Some(uc_id) = params
        .get("userContext")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(BidiError::invalid_argument(
            "missing required string 'userContext'",
        ));
    };
    if uc_id == DEFAULT_USER_CONTEXT {
        return Err(BidiError::invalid_argument(
            "cannot remove the default user context",
        ));
    }

    let (removed_slots, disposed_iso) = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(&sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let Some(reg_key) = session.user_contexts.remove(uc_id) else {
            return Err(BidiError::no_such_user_context(format!(
                "unknown user context: {uc_id}"
            )));
        };
        let doomed_cids: Vec<String> = session
            .context_order
            .iter()
            .filter(|cid| {
                session
                    .contexts
                    .get(*cid)
                    .is_some_and(|s| s.user_context == uc_id)
            })
            .cloned()
            .collect();
        let mut slots = Vec::with_capacity(doomed_cids.len());
        for cid in doomed_cids {
            session.context_order.retain(|x| x != &cid);
            if let Some(slot) = session.contexts.remove(&cid) {
                for sc in session.bidi_init_scripts.values_mut() {
                    sc.engine_script_ids.remove(&cid);
                }
                let info = context_info_json(&slot);
                emit_event_locked(
                    session,
                    Some(&cid),
                    Some(uc_id),
                    "browsingContext.contextDestroyed",
                    info,
                );
                slots.push(slot);
            }
        }
        let iso = guard.contexts_reg.remove_non_default(&reg_key);
        (slots, iso)
    };

    for slot in removed_slots {
        teardown_context_slot(slot, true).await;
    }
    if let Some(iso) = disposed_iso {
        iso.clear_storage();
    }
    Ok(json!({}))
}

pub(crate) async fn handle_close(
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
