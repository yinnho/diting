//! The `/json` HTTP discovery side of the bridge: the page list, the
//! `/json/new`, `/json/close`, `/json/activate` target verbs Puppeteer and
//! Selenium-era drivers call, and `/json/protocol` — the schema
//! chrome-remote-interface generates its client from (descriptions and
//! experimental flags are stripped; the shape is `devtools-protocol`'s,
//! BSD-3-Clause, Chromium Authors).

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::hub::Hub;
use super::{host_of, SharedHub};

static PROTOCOL: &str = include_str!("protocol.json");

pub(super) async fn protocol() -> Response {
    ([(header::CONTENT_TYPE, "application/json")], PROTOCOL).into_response()
}

fn entry(hub: &Hub, host: &str, target_id: &str) -> Option<Value> {
    let page = hub.pages.get(target_id)?;
    Some(json!({
        "description": "",
        "devtoolsFrontendUrl": "",
        "id": page.target_id,
        "title": page.title,
        "type": "page",
        "url": page.url,
        "webSocketDebuggerUrl": format!("ws://{host}/devtools/page/{}", page.target_id),
    }))
}

pub(super) async fn list(State(hub): State<SharedHub>, headers: HeaderMap) -> Json<Value> {
    let host = host_of(&headers);
    let hub = hub.lock().await;
    let mut ids: Vec<&String> = hub.pages.keys().collect();
    ids.sort();
    Json(Value::Array(
        ids.into_iter()
            .filter_map(|id| entry(&hub, &host, id))
            .collect(),
    ))
}

/// `/json/new?URL` (GET or PUT): the whole query string is the URL, as in
/// Chrome — `about:blank` when empty.
pub(super) async fn new_target(
    State(hub): State<SharedHub>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let host = host_of(&headers);
    let url = match uri.query() {
        Some(query) if !query.is_empty() && !query.contains('=') => percent_decode(query),
        _ => String::new(),
    };
    let url = if url.is_empty() {
        "about:blank".to_string()
    } else {
        url
    };
    let reply = super::target::create_http_target(hub.clone(), &url).await;
    match reply {
        Ok(id) => {
            let hub = hub.lock().await;
            match entry(&hub, &host, &id) {
                Some(value) => Json(value).into_response(),
                None => (StatusCode::INTERNAL_SERVER_ERROR, "target vanished").into_response(),
            }
        }
        Err(message) => (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    }
}

pub(super) async fn close(State(hub): State<SharedHub>, Path(id): Path<String>) -> Response {
    match super::target::close_http_target(hub, &id).await {
        true => (StatusCode::OK, "Target is closing").into_response(),
        false => (StatusCode::NOT_FOUND, format!("No such target id: {id}")).into_response(),
    }
}

pub(super) async fn activate(State(hub): State<SharedHub>, Path(id): Path<String>) -> Response {
    if hub.lock().await.pages.contains_key(&id) {
        (StatusCode::OK, "Target activated").into_response()
    } else {
        (StatusCode::NOT_FOUND, format!("No such target id: {id}")).into_response()
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&raw[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
