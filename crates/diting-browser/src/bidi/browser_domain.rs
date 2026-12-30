//! W3C WebDriver BiDi `browser` module:
//! - `browser.getUserContexts`
//! - `browser.createUserContext`
//! - `browser.removeUserContext`
//! - `browser.getClientWindows`
//! - `browser.setClientWindowState`
//! - `browser.setDownloadBehavior`
//! - `browser.close`

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::RwLock;

use crate::context_registry::BrowserContextRegistry;

use super::envelope::BidiError;
use super::hub::{
    BidiClientWindow, BidiContextSlot, BidiHub, BidiSession, DEFAULT_USER_CONTEXT,
    MAX_BIDI_USER_CONTEXTS_PER_SESSION, close_bidi_session, teardown_context_slot,
};

const DEFAULT_WINDOW_WIDTH: u64 = 800;
const DEFAULT_WINDOW_HEIGHT: u64 = 600;
const MAXIMIZED_WINDOW_WIDTH: u64 = 1920;
const MAXIMIZED_WINDOW_HEIGHT: u64 = 1080;
const MAX_SAFE_JS_INT: i64 = 9_007_199_254_740_991;
const MIN_SAFE_JS_INT: i64 = -9_007_199_254_740_991;
const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;

const VALID_PROMPT_TYPES: &[&str] = &[
    "alert",
    "beforeUnload",
    "confirm",
    "default",
    "file",
    "prompt",
];
const VALID_PROMPT_HANDLERS: &[&str] = &["accept", "dismiss", "ignore"];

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
        "browser.getClientWindows" => {
            Ok((handle_get_client_windows(hub, socket_sid).await?, false))
        }
        "browser.setClientWindowState" => Ok((
            handle_set_client_window_state(hub, socket_sid, params).await?,
            false,
        )),
        "browser.setDownloadBehavior" => Ok((
            handle_set_download_behavior(hub, socket_sid, params).await?,
            false,
        )),
        "browser.close" => Ok((handle_close(hub, socket_sid).await?, true)),
        _ => Err(BidiError::unknown_command(format!(
            "unknown browser command: {method}"
        ))),
    }
}

fn slot_client_window_id(slot: &BidiContextSlot) -> &str {
    if slot.meta.client_window.is_empty() {
        slot.context_id.as_str()
    } else {
        slot.meta.client_window.as_str()
    }
}

fn sync_client_windows(session: &mut BidiSession) {
    let mut live_ids: Vec<String> = Vec::new();
    let mut active_cw: Option<String> = None;
    for cid in &session.context_order {
        let Some(slot) = session.contexts.get(cid) else {
            continue;
        };
        let cw = slot_client_window_id(slot).to_string();
        if !live_ids.contains(&cw) {
            live_ids.push(cw.clone());
        }
        if slot.meta.active {
            active_cw = Some(cw);
        }
    }
    for slot in session.contexts.values() {
        let cw = slot_client_window_id(slot).to_string();
        if !live_ids.contains(&cw) {
            live_ids.push(cw.clone());
            if slot.meta.active {
                active_cw = Some(cw);
            }
        }
    }

    session
        .extras
        .client_window_order
        .retain(|id| live_ids.contains(id));
    session
        .extras
        .client_windows
        .retain(|id, _| live_ids.contains(id));

    for cw in &live_ids {
        if !session.extras.client_window_order.contains(cw) {
            session.extras.client_window_order.push(cw.clone());
        }
        session
            .extras
            .client_windows
            .entry(cw.clone())
            .or_insert_with(|| BidiClientWindow {
                id: cw.clone(),
                active: false,
                state: "normal".to_string(),
                x: 0,
                y: 0,
                width: DEFAULT_WINDOW_WIDTH,
                height: DEFAULT_WINDOW_HEIGHT,
            });
    }

    let effective_active = active_cw.or_else(|| session.extras.client_window_order.last().cloned());
    for (id, win) in session.extras.client_windows.iter_mut() {
        win.active = effective_active.as_deref() == Some(id.as_str());
    }
}

fn client_window_info_json(win: &BidiClientWindow) -> Value {
    json!({
        "clientWindow": win.id,
        "active": win.active,
        "state": win.state,
        "x": win.x,
        "y": win.y,
        "width": win.width,
        "height": win.height,
    })
}

fn parse_js_int(val: &Value, field: &str) -> Result<i64, BidiError> {
    if let Some(n) = val.as_i64() {
        return (MIN_SAFE_JS_INT..=MAX_SAFE_JS_INT)
            .contains(&n)
            .then_some(n)
            .ok_or_else(|| {
                BidiError::invalid_argument(format!("'{field}' must be a safe integer"))
            });
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && (MIN_SAFE_JS_INT as f64..=MAX_SAFE_JS_INT as f64).contains(&f)
    {
        return Ok(f as i64);
    }
    Err(BidiError::invalid_argument(format!(
        "'{field}' must be a safe integer"
    )))
}

fn parse_js_uint(val: &Value, field: &str) -> Result<u64, BidiError> {
    if let Some(n) = val.as_u64() {
        return (n <= MAX_SAFE_JS_UINT).then_some(n).ok_or_else(|| {
            BidiError::invalid_argument(format!("'{field}' must be a non-negative safe integer"))
        });
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && (0.0..=MAX_SAFE_JS_UINT as f64).contains(&f)
    {
        return Ok(f as u64);
    }
    Err(BidiError::invalid_argument(format!(
        "'{field}' must be a non-negative safe integer"
    )))
}

pub(crate) async fn handle_get_client_windows(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;
    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    sync_client_windows(session);
    let windows: Vec<Value> = session
        .extras
        .client_window_order
        .iter()
        .filter_map(|id| session.extras.client_windows.get(id))
        .map(client_window_info_json)
        .collect();
    Ok(json!({ "clientWindows": windows }))
}

pub(crate) async fn handle_set_client_window_state(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
    params: &Value,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;

    let cw_id = params
        .get("clientWindow")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'clientWindow'"))?;
    let state = params
        .get("state")
        .and_then(Value::as_str)
        .ok_or_else(|| BidiError::invalid_argument("missing required string 'state'"))?;
    if !matches!(state, "normal" | "minimized" | "maximized" | "fullscreen") {
        return Err(BidiError::invalid_argument(format!(
            "invalid client window state: {state}"
        )));
    }

    let (x, y, width, height) = if state == "normal" {
        let x = params.get("x").map(|v| parse_js_int(v, "x")).transpose()?;
        let y = params.get("y").map(|v| parse_js_int(v, "y")).transpose()?;
        let width = params
            .get("width")
            .map(|v| parse_js_uint(v, "width"))
            .transpose()?;
        let height = params
            .get("height")
            .map(|v| parse_js_uint(v, "height"))
            .transpose()?;
        (x, y, width, height)
    } else {
        (None, None, None, None)
    };

    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    sync_client_windows(session);
    let Some(win) = session.extras.client_windows.get_mut(cw_id) else {
        return Err(BidiError::unknown_error(format!(
            "unknown client window: {cw_id}"
        )));
    };

    match state {
        "normal" => {
            if matches!(win.state.as_str(), "maximized" | "fullscreen") {
                win.x = 0;
                win.y = 0;
                win.width = DEFAULT_WINDOW_WIDTH;
                win.height = DEFAULT_WINDOW_HEIGHT;
            }
            win.state = "normal".to_string();
            if let Some(nx) = x {
                win.x = nx;
            }
            if let Some(ny) = y {
                win.y = ny;
            }
            if let Some(nw) = width {
                win.width = nw;
            }
            if let Some(nh) = height {
                win.height = nh;
            }
        }
        "maximized" => {
            win.state = "maximized".to_string();
            win.x = win.x.min(0);
            win.y = win.y.min(0);
            win.width = win.width.max(MAXIMIZED_WINDOW_WIDTH);
            win.height = win.height.max(MAXIMIZED_WINDOW_HEIGHT);
        }
        "fullscreen" => {
            win.state = "fullscreen".to_string();
            win.x = 0;
            win.y = 0;
            win.width = MAXIMIZED_WINDOW_WIDTH;
            win.height = MAXIMIZED_WINDOW_HEIGHT;
        }
        "minimized" => {
            if matches!(win.state.as_str(), "maximized" | "fullscreen") {
                win.x = 0;
                win.y = 0;
                win.width = DEFAULT_WINDOW_WIDTH;
                win.height = DEFAULT_WINDOW_HEIGHT;
            }
            win.state = "minimized".to_string();
        }
        _ => {}
    }

    Ok(client_window_info_json(win))
}

pub(crate) async fn handle_set_download_behavior(
    hub: &BidiHub,
    socket_sid: &Arc<RwLock<Option<String>>>,
    params: &Value,
) -> Result<Value, BidiError> {
    let sid = socket_sid
        .read()
        .await
        .clone()
        .ok_or_else(|| BidiError::invalid_session_id("no active BiDi session"))?;

    let behavior_val = params
        .get("downloadBehavior")
        .ok_or_else(|| BidiError::invalid_argument("missing required 'downloadBehavior'"))?;
    let behavior: Option<Value> = match behavior_val {
        Value::Null => None,
        Value::Object(obj) => {
            let kind = obj.get("type").and_then(Value::as_str).ok_or_else(|| {
                BidiError::invalid_argument("downloadBehavior requires string 'type'")
            })?;
            match kind {
                "allowed" => {
                    let folder = obj
                        .get("destinationFolder")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            BidiError::invalid_argument(
                                "allowed downloadBehavior requires string 'destinationFolder'",
                            )
                        })?;
                    let folder_owned = folder.to_string();
                    tokio::task::spawn_blocking(move || {
                        crate::server::validate_download_dir(&folder_owned)
                    })
                    .await
                    .map_err(|_| BidiError::unknown_error("destinationFolder validation failed"))?
                    .map_err(BidiError::invalid_argument)?;
                    Some(json!({
                        "type": "allowed",
                        "destinationFolder": folder,
                    }))
                }
                "denied" => Some(json!({ "type": "denied" })),
                other => {
                    return Err(BidiError::invalid_argument(format!(
                        "invalid downloadBehavior type: {other}"
                    )));
                }
            }
        }
        _ => {
            return Err(BidiError::invalid_argument(
                "'downloadBehavior' must be an object or null",
            ));
        }
    };

    let user_contexts: Option<Vec<String>> = match params.get("userContexts") {
        None => None,
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| {
                BidiError::invalid_argument("'userContexts' must be an array of strings")
            })?;
            if arr.is_empty() {
                return Err(BidiError::invalid_argument(
                    "'userContexts' must be a non-empty array",
                ));
            }
            let mut ucs = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    BidiError::invalid_argument("every entry in 'userContexts' must be a string")
                })?;
                ucs.push(s.to_string());
            }
            Some(ucs)
        }
    };

    let mut guard = hub.lock().await;
    let session = guard
        .sessions
        .get_mut(&sid)
        .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
    if let Some(ucs) = user_contexts {
        for uc in &ucs {
            if !session.user_contexts.contains_key(uc) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown user context: {uc}"
                )));
            }
        }
        for uc in ucs {
            match &behavior {
                Some(val) => {
                    session
                        .extras
                        .download_behavior_by_uc
                        .insert(uc, val.clone());
                }
                None => {
                    session.extras.download_behavior_by_uc.remove(&uc);
                }
            }
        }
    } else {
        session.extras.download_behavior_global = behavior;
    }
    Ok(json!({}))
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

fn parse_accept_insecure_certs_param(params: &Value) -> Result<Option<bool>, BidiError> {
    match params.get("acceptInsecureCerts") {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| BidiError::invalid_argument("'acceptInsecureCerts' must be a boolean")),
    }
}

fn parse_unhandled_prompt_behavior_param(params: &Value) -> Result<Option<Value>, BidiError> {
    let Some(val) = params.get("unhandledPromptBehavior") else {
        return Ok(None);
    };
    let Some(obj) = val.as_object() else {
        return Err(BidiError::invalid_argument(
            "'unhandledPromptBehavior' must be an object",
        ));
    };
    for (k, v) in obj {
        if !VALID_PROMPT_TYPES.contains(&k.as_str()) {
            return Err(BidiError::invalid_argument(format!(
                "unknown unhandledPromptBehavior key: {k}"
            )));
        }
        let Some(handler) = v.as_str() else {
            return Err(BidiError::invalid_argument(format!(
                "unhandledPromptBehavior.{k} must be a string"
            )));
        };
        if !VALID_PROMPT_HANDLERS.contains(&handler) {
            return Err(BidiError::invalid_argument(format!(
                "invalid unhandledPromptBehavior.{k} value: {handler}"
            )));
        }
    }
    Ok(Some(val.clone()))
}

fn validate_proxy_host_port(raw: &str, field: &str) -> Result<(), BidiError> {
    if raw.is_empty()
        || raw.contains("://")
        || raw.contains('/')
        || raw.contains('?')
        || raw.contains('#')
        || raw.contains('@')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(BidiError::invalid_argument(format!(
            "invalid {field} host/port: {raw}"
        )));
    }
    if !raw.starts_with('[') && raw.matches(':').count() > 1 {
        return Err(BidiError::invalid_argument(format!(
            "invalid {field} IPv6 host (must be bracketed): {raw}"
        )));
    }
    let port_opt = if raw.starts_with('[') {
        let Some(end) = raw.find(']') else {
            return Err(BidiError::invalid_argument(format!(
                "unclosed IPv6 bracket in {field}: {raw}"
            )));
        };
        let rest = &raw[end + 1..];
        if rest.is_empty() {
            None
        } else if let Some(p) = rest.strip_prefix(':') {
            Some(p)
        } else {
            return Err(BidiError::invalid_argument(format!(
                "invalid {field} host/port: {raw}"
            )));
        }
    } else if let Some((_, p)) = raw.split_once(':') {
        Some(p)
    } else {
        None
    };
    if let Some(p) = port_opt
        && (p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err())
    {
        return Err(BidiError::invalid_argument(format!(
            "invalid {field} port: {raw}"
        )));
    }
    let parsed = url::Url::parse(&format!("http://{raw}"))
        .map_err(|_| BidiError::invalid_argument(format!("invalid {field} host/port: {raw}")))?;
    if parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(BidiError::invalid_argument(format!(
            "invalid {field} host/port: {raw}"
        )));
    }
    Ok(())
}

fn parse_proxy_config(params: &Value) -> Result<(Option<String>, Option<String>), BidiError> {
    let Some(proxy_val) = params.get("proxy") else {
        return Ok((None, None));
    };
    let Some(obj) = proxy_val.as_object() else {
        return Err(BidiError::invalid_argument("proxy must be an object"));
    };
    let Some(proxy_type) = obj.get("proxyType").and_then(Value::as_str) else {
        return Err(BidiError::invalid_argument(
            "proxy requires string 'proxyType'",
        ));
    };
    match proxy_type {
        "direct" | "system" | "autodetect" => Ok((None, None)),
        "pac" => {
            if obj
                .get("proxyAutoconfigUrl")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(BidiError::invalid_argument(
                    "pac proxy requires string 'proxyAutoconfigUrl'",
                ));
            }
            Ok((None, None))
        }
        "manual" => {
            let mut http_proxy: Option<&str> = None;
            if let Some(v) = obj.get("httpProxy") {
                let s = v.as_str().ok_or_else(|| {
                    BidiError::invalid_argument("proxy 'httpProxy' must be a string")
                })?;
                validate_proxy_host_port(s, "httpProxy")?;
                http_proxy = Some(s);
            }
            let mut ssl_proxy: Option<&str> = None;
            if let Some(v) = obj.get("sslProxy") {
                let s = v.as_str().ok_or_else(|| {
                    BidiError::invalid_argument("proxy 'sslProxy' must be a string")
                })?;
                validate_proxy_host_port(s, "sslProxy")?;
                ssl_proxy = Some(s);
            }
            if let Some(v) = obj.get("ftpProxy") {
                let s = v.as_str().ok_or_else(|| {
                    BidiError::invalid_argument("proxy 'ftpProxy' must be a string")
                })?;
                validate_proxy_host_port(s, "ftpProxy")?;
            }
            let has_socks_proxy = obj.contains_key("socksProxy");
            let has_socks_version = obj.contains_key("socksVersion");
            if has_socks_proxy != has_socks_version {
                return Err(BidiError::invalid_argument(
                    "manual proxy 'socksProxy' and 'socksVersion' must be provided together",
                ));
            }
            let mut socks_proxy: Option<(&str, u8)> = None;
            if has_socks_proxy {
                let s = obj
                    .get("socksProxy")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        BidiError::invalid_argument("proxy 'socksProxy' must be a string")
                    })?;
                validate_proxy_host_port(s, "socksProxy")?;
                let ver = obj
                    .get("socksVersion")
                    .and_then(|v| parse_js_uint(v, "socksVersion").ok())
                    .filter(|&n| n <= 255)
                    .ok_or_else(|| {
                        BidiError::invalid_argument(
                            "proxy 'socksVersion' must be an integer between 0 and 255",
                        )
                    })? as u8;
                socks_proxy = Some((s, ver));
            }
            let bypass = if let Some(v) = obj.get("noProxy") {
                let arr = v.as_array().ok_or_else(|| {
                    BidiError::invalid_argument("proxy 'noProxy' must be an array of strings")
                })?;
                let mut items = Vec::with_capacity(arr.len());
                for elem in arr {
                    let s = elem.as_str().ok_or_else(|| {
                        BidiError::invalid_argument("every entry in 'noProxy' must be a string")
                    })?;
                    items.push(s);
                }
                let joined = items.join(",");
                (!joined.is_empty()).then_some(joined)
            } else {
                None
            };
            let raw_proxy = if let Some(h) = http_proxy {
                Some(format!("http://{h}"))
            } else if let Some(s) = ssl_proxy {
                Some(format!("http://{s}"))
            } else if let Some((s, ver)) = socks_proxy {
                let scheme = if ver == 4 { "socks4" } else { "socks5" };
                Some(format!("{scheme}://{s}"))
            } else {
                None
            };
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
    let accept_insecure = parse_accept_insecure_certs_param(params)?;
    let unhandled_prompt = parse_unhandled_prompt_behavior_param(params)?;
    let (proxy_url, proxy_bypass) = parse_proxy_config(params)?;

    let uc_id = uuid::Uuid::new_v4().simple().to_string();
    let reg_key = format!("bidi:{sid}:{uc_id}");

    let mut guard = hub.lock().await;
    let Some(session) = guard.sessions.get(&sid) else {
        return Err(BidiError::invalid_session_id("session not found"));
    };
    if session.user_contexts.len() >= MAX_BIDI_USER_CONTEXTS_PER_SESSION {
        return Err(BidiError::unknown_error(format!(
            "maximum user contexts per session reached ({MAX_BIDI_USER_CONTEXTS_PER_SESSION})"
        )));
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
        if let Some(b) = accept_insecure {
            session.extras.uc_accept_insecure.insert(uc_id.clone(), b);
        }
        if let Some(upb) = unhandled_prompt {
            session
                .extras
                .uc_unhandled_prompt
                .insert(uc_id.clone(), upb);
        }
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

    let (removed_slots, cleared_ids, disposed_iso) = {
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
        session.extras.uc_accept_insecure.remove(uc_id);
        session.extras.uc_unhandled_prompt.remove(uc_id);
        session.extras.download_behavior_by_uc.remove(uc_id);
        session.extras.extra_headers_by_uc.remove(uc_id);
        session.extras.http_cache_mirror.remove(uc_id);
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
        let mut cleared_ids: Vec<String> = Vec::with_capacity(doomed_cids.len());
        let mut slots = Vec::with_capacity(doomed_cids.len());
        for cid in &doomed_cids {
            session.context_order.retain(|x| x != cid);
            if let Some(slot) = session.contexts.remove(cid) {
                for sc in session.bidi_init_scripts.values_mut() {
                    sc.engine_script_ids.remove(cid);
                }
                for cf in session
                    .extras
                    .child_frames
                    .values()
                    .filter(|cf| cf.top_context_id == *cid)
                {
                    cleared_ids.push(cf.frame_id.clone());
                }
                cleared_ids.push(cid.clone());
                super::lifecycle::emit_destroyed_context_and_realms_locked(session, &slot);
                slots.push(slot);
            }
        }
        super::network::prune_collectors_for_user_context(session, uc_id, &cleared_ids);
        sync_client_windows(session);
        let iso = guard.contexts_reg.remove_non_default(&reg_key);
        (slots, cleared_ids, iso)
    };

    if !cleared_ids.is_empty() {
        super::input::clear_input_state_for_contexts(&sid, &cleared_ids);
    }
    for slot in removed_slots {
        super::classic_bridge::sync_bidi_window_removed(hub, &sid, &slot.context_id).await;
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
