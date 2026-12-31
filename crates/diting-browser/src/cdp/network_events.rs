//! The page's requests as `Network.*` events. The engine files a request
//! as one finished row; Chrome tells it in steps, so each row is told as
//! `requestWillBeSent`, then `responseReceived` and `loadingFinished` —
//! or `loadingFailed` when no response came — to every session that has
//! `Network` on. Times are the row's own, not live ones. A redirect chain
//! is told hop by hop, as Chrome does (`redir-probe.cjs`): one
//! `requestWillBeSent` per hop under one `requestId`, each hop after the
//! first carrying the response that sent it onward, and only the final
//! hop answering with `responseReceived`/`loadingFinished`.

use diting::diting_browser::page::NetworkEvent;
use diting::diting_net::NetFailure;
use serde_json::{Map, Value, json};

use super::params::string;
use super::{Failure, Hub, Out, PageSlot, SharedHub, loader_of, page_of, session_msg, to_sessions};
use crate::session::{SessionCommand, send_command};

/// Chrome's resource types; what the engine calls anything else is `Other`.
const TYPES: &[&str] = &[
    "Document",
    "Stylesheet",
    "Image",
    "Media",
    "Font",
    "Script",
    "TextTrack",
    "XHR",
    "Fetch",
    "Prefetch",
    "EventSource",
    "WebSocket",
    "Manifest",
    "SignedExchange",
    "Ping",
    "CSPViolationReport",
    "Preflight",
    "Other",
];

fn resource_type(row: &NetworkEvent) -> &str {
    TYPES
        .iter()
        .find(|known| **known == row.resource_type)
        .copied()
        .unwrap_or("Other")
}

/// How a request that got no response failed, in Chrome's words: the
/// engine's [`NetFailure`] for it, spelled the way DevTools spells it.
///
/// Probed on Chrome 158: a refused connection, a CORS refusal because the
/// allow-origin header is missing or names another origin, and a URL
/// blocked by `Network.setBlockedURLs` (no `errorText`, `blockedReason:
/// inspector`). `ERR_NAME_NOT_RESOLVED` is Chrome's name for a failed
/// lookup but was not probed: the sandbox answers every name. A timeout
/// is told apart by the engine but not probed (Chrome waits minutes), so it
/// says what everything unread says: `net::ERR_FAILED`. A connection closed
/// without a word, a reset, a body that ends short and a chunked body that
/// is cut were all probed (`reset-probe.cjs`). One caveat: the engine says
/// "empty response" for any connection that closes before a response
/// begins; Chrome's name for one that closes after *some* header bytes is
/// not probed.
#[derive(Debug, PartialEq)]
pub(super) struct Failed {
    pub error_text: String,
    pub blocked_reason: Option<&'static str>,
    pub cors: Option<(&'static str, String)>,
}

pub(super) fn failed(failure: &NetFailure) -> Failed {
    let plain = |text: &str| Failed {
        error_text: text.to_string(),
        blocked_reason: None,
        cors: None,
    };
    let cors = |kind: &'static str, parameter: String| Failed {
        error_text: "net::ERR_FAILED".to_string(),
        blocked_reason: None,
        cors: Some((kind, parameter)),
    };
    match failure {
        NetFailure::ConnectionRefused => plain("net::ERR_CONNECTION_REFUSED"),
        NetFailure::NameNotResolved => plain("net::ERR_NAME_NOT_RESOLVED"),
        NetFailure::UnsafePort => plain("net::ERR_UNSAFE_PORT"),
        NetFailure::InternetDisconnected => plain("net::ERR_INTERNET_DISCONNECTED"),
        NetFailure::BlockedByClient => plain("net::ERR_BLOCKED_BY_CLIENT"),
        NetFailure::Aborted => plain("net::ERR_ABORTED"),
        NetFailure::EmptyResponse => plain("net::ERR_EMPTY_RESPONSE"),
        NetFailure::ConnectionReset => plain("net::ERR_CONNECTION_RESET"),
        NetFailure::ContentLengthMismatch => plain("net::ERR_CONTENT_LENGTH_MISMATCH"),
        NetFailure::IncompleteChunkedEncoding => plain("net::ERR_INCOMPLETE_CHUNKED_ENCODING"),
        NetFailure::BlockedByInspector => Failed {
            error_text: String::new(),
            blocked_reason: Some("inspector"),
            cors: None,
        },
        NetFailure::CorsMissingAllowOrigin => cors("MissingAllowOriginHeader", String::new()),
        NetFailure::CorsAllowOriginMismatch(allowed) => {
            cors("AllowOriginMismatch", allowed.clone())
        }
        NetFailure::TimedOut => plain("net::ERR_TIMED_OUT"),
        NetFailure::Other => plain("net::ERR_FAILED"),
    }
}

/// A failed navigation's `errorText`: always a `net::ERR_*` name, as
/// Playwright's `page.goto` error carries it.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn navigation_error(failure: &NetFailure) -> String {
    match failed(failure).error_text {
        text if text.is_empty() => "net::ERR_FAILED".to_string(),
        text => text,
    }
}

pub(super) fn navigation_error_with_message(
    failure: &NetFailure,
    err_msg: &str,
    url: &str,
) -> String {
    if !matches!(failure, NetFailure::Other) {
        return navigation_error(failure);
    }
    if let Some(code) = extract_net_err_code(err_msg) {
        return code.to_string();
    }
    if url.trim().to_ascii_lowercase().starts_with("file:")
        && (err_msg.contains("file:// access is disabled")
            || err_msg.contains("Failed to read file")
            || err_msg.contains("No such file"))
    {
        return "net::ERR_FILE_NOT_FOUND".to_string();
    }
    navigation_error(failure)
}

fn extract_net_err_code(text: &str) -> Option<&str> {
    if let Some(idx) = text.find("net::ERR_") {
        let rest = &text[idx..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
            .unwrap_or(rest.len());
        return Some(&rest[..end]);
    }
    if let Some(idx) = text.find("reason: ") {
        let reason = text[idx + 8..].trim();
        return match reason {
            "BlockedByClient" => Some("net::ERR_BLOCKED_BY_CLIENT"),
            "Aborted" => Some("net::ERR_ABORTED"),
            "AccessDenied" => Some("net::ERR_ACCESS_DENIED"),
            "BlockedByResponse" => Some("net::ERR_BLOCKED_BY_RESPONSE"),
            "TimedOut" => Some("net::ERR_TIMED_OUT"),
            _ => None,
        };
    }
    None
}

/// Who asked: a script for what a script fetched, otherwise nothing the
/// engine tracks.
fn initiator(kind: &str) -> Value {
    match kind {
        "Fetch" | "XHR" => json!({ "type": "script", "stack": { "callFrames": [] } }),
        _ => json!({ "type": "other" }),
    }
}

#[inline]
fn is_internal_header(name: &str) -> bool {
    name.len() >= 9 && name.as_bytes()[..9].eq_ignore_ascii_case(b"__diting_")
}

pub(super) fn headers(map: &std::collections::HashMap<String, String>) -> Value {
    Value::Object(
        map.iter()
            .filter(|(name, _)| !is_internal_header(name))
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect::<Map<_, _>>(),
    )
}

pub(super) fn browser_visible_request_headers(
    map: &std::collections::HashMap<String, String>,
) -> Value {
    Value::Object(
        map.iter()
            .filter(|(name, _)| !is_internal_header(name) && !name.eq_ignore_ascii_case("cookie"))
            .map(|(name, value)| (name.clone(), json!(value)))
            .collect::<Map<_, _>>(),
    )
}

pub(super) fn associated_cookies_json(hub: &Hub, page: &PageSlot, hop_url: &str) -> Value {
    let Some(jar) = hub.contexts.jar(&page.context) else {
        return Value::Array(Vec::new());
    };
    let Ok(parsed) = url::Url::parse(hop_url) else {
        return Value::Array(Vec::new());
    };
    let items: Vec<Value> = jar
        .associated_cookies_for(&parsed)
        .into_iter()
        .map(|(c, blocked)| {
            json!({
                "blockedReasons": blocked,
                "cookie": crate::session::to_cdp_cookie(&c),
            })
        })
        .collect();
    Value::Array(items)
}

/// The events for `rows`, written for the sessions of `page` that have
/// `Network` on. `local` is the socket a command came in on, or 0 for
/// none.
#[optimize(size)]
pub(super) fn network_frames(
    hub: &Hub,
    local: u64,
    page: &PageSlot,
    rows: &[NetworkEvent],
    out: &mut Out,
) {
    if rows.is_empty() {
        return;
    }
    let target = page.target_id.as_str();
    let any_page_network = hub
        .sessions
        .values()
        .any(|slot| slot.on(target) && slot.network_on);
    let any_log = hub
        .sessions
        .values()
        .any(|slot| slot.on(target) && slot.log_on);
    // Zero-alloc fast skip when no session subscribes to Network events on this
    // page (and none of the rows are worker requests, failures, or HTTP >=400
    // log entries): avoids `loader_of` String formatting, `BTreeMap` headers,
    // `associated_cookies_json`, and every `serde_json::Value` allocation.
    if !any_page_network
        && rows.iter().all(|row| {
            row.url.starts_with("ws://")
                || row.url.starts_with("wss://")
                || (row.error.is_none()
                    && row.status != 0
                    && row.status < 400
                    && !row
                        .headers
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case("__diting_worker_wid")))
        })
    {
        return;
    }
    let loader = loader_of(page);
    let primary_doc_req_id = page.doc_rows.get(&loader).map(String::as_str);
    let fallback_primary_idx = if primary_doc_req_id.is_none() && page.announced.contains(&loader) {
        rows.iter().rposition(|r| resource_type(r) == "Document")
    } else {
        None
    };
    for (idx, row) in rows.iter().enumerate() {
        // WebSocket handshakes use their own `Network.webSocket*` event family
        // rather than `Network.requestWillBeSent`/`responseReceived`.
        if row.url.starts_with("ws://") || row.url.starts_with("wss://") {
            continue;
        }
        let worker_wid = row
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("__diting_worker_wid"))
            .map(|(_, v)| v.as_str());
        let worker_sessions = worker_wid
            .map(|wid| super::workers::worker_network_sessions(hub, target, wid))
            .unwrap_or_default();
        let to_worker = !worker_sessions.is_empty();
        if !any_page_network && !to_worker {
            if row.error.is_none() && row.status != 0 && row.status < 400 {
                continue;
            }
            let kind = resource_type(row);
            let is_primary_doc = kind == "Document"
                && match primary_doc_req_id {
                    Some(id) => row.request_id == id,
                    None => fallback_primary_idx == Some(idx),
                };
            let wire_id = if is_primary_doc {
                loader.as_str()
            } else {
                row.request_id.as_str()
            };
            if row.error.is_some() || row.status == 0 {
                if any_log {
                    let why = failed(row.failure.as_ref().unwrap_or(&NetFailure::Other));
                    let base_error_text = if matches!(row.failure, None | Some(NetFailure::Other)) {
                        if kind != "Document"
                            && row.url.trim().to_ascii_lowercase().starts_with("file:")
                        {
                            ""
                        } else {
                            row.error
                                .as_deref()
                                .and_then(extract_net_err_code)
                                .unwrap_or(&why.error_text)
                        }
                    } else {
                        &why.error_text
                    };
                    let error_text =
                        if kind == "Font" && base_error_text == "net::ERR_BLOCKED_BY_CLIENT" {
                            "net::ERR_BLOCKED_BY_CLIENT.Inspector"
                        } else {
                            base_error_text
                        };
                    to_sessions(
                        hub,
                        out,
                        local,
                        target,
                        |slot| slot.log_on,
                        "Log.entryAdded",
                        || {
                            json!({
                                "entry": {
                                    "source": "network",
                                    "level": "error",
                                    "text": format!("Failed to load resource: {error_text}"),
                                    "timestamp": row.timestamp * 1000.0,
                                    "url": row.url,
                                    "networkRequestId": wire_id,
                                }
                            })
                        },
                    );
                }
                continue;
            }
            if row.status >= 400 {
                let landed = if row.final_url.is_empty() {
                    &row.url
                } else {
                    &row.final_url
                };
                let reason = http_status_reason(row.status);
                let text = if reason.is_empty() {
                    format!(
                        "Failed to load resource: the server responded with a status of {}",
                        row.status
                    )
                } else {
                    format!(
                        "Failed to load resource: the server responded with a status of {} ({})",
                        row.status, reason
                    )
                };
                let ts_ms = super::now_secs() * 1000.0;
                let entry = json!({
                    "source": "network",
                    "level": "error",
                    "text": text,
                    "timestamp": ts_ms,
                    "url": landed,
                    "networkRequestId": wire_id,
                });
                if let Ok(mut logs) = page.log_entries.lock() {
                    const MAX_LOG_ENTRIES: usize = 2048;
                    if logs.len() >= MAX_LOG_ENTRIES {
                        let drop_n = logs.len() - MAX_LOG_ENTRIES + 1;
                        logs.drain(..drop_n);
                    }
                    logs.push(entry.clone());
                }
                if any_log {
                    to_sessions(
                        hub,
                        out,
                        local,
                        target,
                        |s| s.log_on,
                        "Log.entryAdded",
                        || json!({ "entry": entry }),
                    );
                }
            }
            continue;
        }
        let mut kind = resource_type(row);
        if kind == "Fetch" {
            let is_sse = row.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("accept")
                    && v.to_ascii_lowercase().contains("text/event-stream")
            });
            if is_sse {
                kind = "EventSource";
            } else if let Ok(mut q) = page.pending_xhr_hints.lock()
                && let Some(pos) = q
                    .iter()
                    .position(|(u, m)| u == &row.url && m.eq_ignore_ascii_case(&row.method))
            {
                q.remove(pos);
                kind = "XHR";
            }
        }
        // Only the loader's committed main-document row carries
        // `requestId == loaderId` (what Playwright's `page.goto` looks for and
        // `remember_doc_rows` maps for `Network.getResponseBody`). Earlier
        // superseded documents in the same navigation batch (e.g. a
        // pre-redirect document) or async subframe documents keep their own
        // engine `request_id` so two requests never collide on `loaderId`.
        let is_primary_doc = kind == "Document"
            && match primary_doc_req_id {
                Some(id) => row.request_id == id,
                None => fallback_primary_idx == Some(idx),
            };
        let wire_id = if is_primary_doc {
            loader.as_str()
        } else {
            row.request_id.as_str()
        };
        let started = row.started.unwrap_or(row.timestamp);
        let effective_loader = if to_worker { "" } else { loader.as_str() };
        let mut send = |method: &str, params: Value| {
            if to_worker {
                for (cid, level) in &worker_sessions {
                    super::deliver(
                        hub,
                        out,
                        local,
                        (*cid, level.clone()),
                        method,
                        params.clone(),
                    );
                }
            } else {
                to_sessions(
                    hub,
                    out,
                    local,
                    target,
                    |slot| slot.network_on,
                    method,
                    || params.clone(),
                );
            }
        };
        // A hop of the chain: the first is the request as it went out,
        // each next one is what the previous hop's redirect sent for, and
        // carries that response. All share one `requestId`, as Chrome's do.
        type HopEntry<'a> = (
            &'a str,
            &'a str,
            &'a std::collections::HashMap<String, String>,
            Option<&'a str>,
            Option<(Value, u16, Value)>,
        );
        let hops: Vec<HopEntry<'_>> = if row.redirects.is_empty() {
            vec![(
                row.url.as_str(),
                row.method.as_str(),
                &row.headers,
                row.post_data.as_deref(),
                None,
            )]
        } else {
            let mut cur_method = row.redirects[0]
                .request_method
                .as_deref()
                .unwrap_or(row.method.as_str());
            let first_hdrs = row.redirects[0]
                .request_headers
                .as_ref()
                .unwrap_or(&row.headers);
            let first_pd = row.redirects[0]
                .request_post_data
                .as_deref()
                .or(row.post_data.as_deref());
            let mut hops = vec![(row.url.as_str(), cur_method, first_hdrs, first_pd, None)];
            for (i, hop) in row.redirects.iter().enumerate() {
                let from = if i == 0 {
                    row.url.as_str()
                } else {
                    row.redirects[i - 1].url.as_str()
                };
                if let Some(next_m) = row
                    .redirects
                    .get(i + 1)
                    .and_then(|nh| nh.request_method.as_deref())
                {
                    cur_method = next_m;
                } else if hop.status == 303
                    || (matches!(hop.status, 301 | 302) && cur_method.eq_ignore_ascii_case("POST"))
                {
                    cur_method = "GET";
                }
                let next_hdrs = row
                    .redirects
                    .get(i + 1)
                    .and_then(|nh| nh.request_headers.as_ref())
                    .unwrap_or(&row.headers);
                let next_pd = if i + 1 < row.redirects.len() {
                    row.redirects[i + 1].request_post_data.as_deref()
                } else if !cur_method.eq_ignore_ascii_case("GET")
                    && !cur_method.eq_ignore_ascii_case("HEAD")
                {
                    row.post_data.as_deref()
                } else {
                    None
                };
                let hop_headers = headers(&hop.headers);
                let redirect_response = json!({
                    "url": from,
                    "status": hop.status,
                    "statusText": "",
                    "headers": hop_headers.clone(),
                    "mimeType": "",
                    "charset": "",
                    "fromDiskCache": false,
                    "fromServiceWorker": false,
                    "fromPrefetchCache": false,
                    "connectionReused": false,
                    "connectionId": 0,
                    "encodedDataLength": 0,
                    "securityState": "unknown",
                });
                hops.push((
                    hop.url.as_str(),
                    cur_method,
                    next_hdrs,
                    next_pd,
                    Some((redirect_response, hop.status, hop_headers)),
                ));
            }
            hops
        };
        let total_hops = hops.len();
        let already_announced = page.announced.contains(wire_id);
        let req_sent_count = page
            .announced_req_hops
            .get(wire_id)
            .copied()
            .unwrap_or(usize::from(already_announced));
        let req_extra_count = page
            .announced_req_extra_hops
            .get(wire_id)
            .copied()
            .unwrap_or(usize::from(page.request_extra_announced.contains(wire_id)));
        let resp_extra_count = page
            .announced_resp_extra_hops
            .get(wire_id)
            .copied()
            .unwrap_or(usize::from(page.response_extra_announced.contains(wire_id)));
        let is_proxy_connect_407 = row
            .error
            .as_deref()
            .is_some_and(|e| e.contains("proxy_connect_407"));
        for (hop_idx, (hop_url, hop_method, hop_req_hdrs, hop_pd, redirect_info)) in
            hops.into_iter().enumerate()
        {
            let has_redirect = redirect_info.is_some();
            if let Some((_, hop_status, ref hop_headers)) = redirect_info
                && hop_idx.saturating_sub(1) >= resp_extra_count
            {
                send(
                    "Network.responseReceivedExtraInfo",
                    json!({
                        "requestId": wire_id,
                        "blockedCookies": [],
                        "headers": hop_headers,
                        "statusCode": hop_status,
                        "resourceIPAddressSpace": "Local",
                    }),
                );
            }
            if hop_idx >= req_sent_count {
                let mut req_obj = json!({
                    "url": hop_url,
                    "method": hop_method,
                    "headers": browser_visible_request_headers(hop_req_hdrs),
                    "initialPriority": "High",
                    "referrerPolicy": "strict-origin-when-cross-origin",
                    "mixedContentType": "none",
                });
                if !hop_method.eq_ignore_ascii_case("GET")
                    && !hop_method.eq_ignore_ascii_case("HEAD")
                    && let Some(pd) = hop_pd.filter(|s| !s.is_empty())
                {
                    req_obj["hasPostData"] = json!(true);
                    req_obj["postData"] = json!(pd);
                }
                let mut frame = json!({
                    "requestId": wire_id,
                    "loaderId": effective_loader,
                    "documentURL": page.url,
                    "request": req_obj,
                    "timestamp": started,
                    "wallTime": started,
                    "initiator": initiator(kind),
                    "redirectHasExtraInfo": has_redirect,
                    "type": kind,
                    "hasUserGesture": false,
                });
                if !to_worker {
                    frame["frameId"] = json!(target);
                }
                if let Some((redirect_response, _, _)) = redirect_info {
                    frame["redirectResponse"] = redirect_response;
                }
                send("Network.requestWillBeSent", frame);
            }
            let hop_went_to_wire = hop_idx + 1 < total_hops
                || hop_idx >= req_sent_count
                || (row.error.is_none() && row.status != 0);
            if hop_went_to_wire && hop_idx >= req_extra_count {
                let extra_headers = extra_request_headers(hop_url, hop_req_hdrs, already_announced);
                let assoc_cookies = associated_cookies_json(hub, page, hop_url);
                send(
                    "Network.requestWillBeSentExtraInfo",
                    json!({
                        "requestId": wire_id,
                        "associatedCookies": assoc_cookies,
                        "headers": extra_headers,
                    }),
                );
            }
        }
        if row.error.is_some() || row.status == 0 {
            if is_proxy_connect_407 {
                send(
                    "Network.responseReceived",
                    json!({
                        "requestId": wire_id,
                        "loaderId": loader,
                        "timestamp": row.timestamp,
                        "type": kind,
                        "response": {
                            "url": &row.url,
                            "status": 407,
                            "statusText": "Proxy Authentication Required",
                            "headers": {},
                            "mimeType": "",
                            "charset": "",
                            "fromDiskCache": false,
                            "fromServiceWorker": false,
                            "fromPrefetchCache": false,
                            "connectionReused": false,
                            "connectionId": 0,
                            "encodedDataLength": 0,
                            "securityState": "unknown",
                        },
                        "hasExtraInfo": false,
                        "frameId": target,
                    }),
                );
            }
            let why = failed(row.failure.as_ref().unwrap_or(&NetFailure::Other));
            let base_error_text = if matches!(row.failure, None | Some(NetFailure::Other)) {
                if kind != "Document" && row.url.trim().to_ascii_lowercase().starts_with("file:") {
                    ""
                } else {
                    row.error
                        .as_deref()
                        .and_then(extract_net_err_code)
                        .unwrap_or(&why.error_text)
                }
            } else {
                &why.error_text
            };
            // Chromium DevTools Fetch.failRequest(BlockedByClient) reports
            // `net::ERR_BLOCKED_BY_CLIENT.Inspector` for Font subresources
            // while Document navigations report `net::ERR_BLOCKED_BY_CLIENT`.
            let error_text = if kind == "Font" && base_error_text == "net::ERR_BLOCKED_BY_CLIENT" {
                "net::ERR_BLOCKED_BY_CLIENT.Inspector"
            } else {
                base_error_text
            };
            let canceled = error_text == "net::ERR_ABORTED"
                || matches!(row.failure, Some(NetFailure::Aborted));
            let mut params = json!({
                "requestId": wire_id,
                "timestamp": row.timestamp,
                "type": kind,
                "errorText": error_text,
                "canceled": canceled,
            });
            if let Some(reason) = why.blocked_reason {
                params["blockedReason"] = json!(reason);
            }
            if let Some((error, parameter)) = why.cors {
                params["corsErrorStatus"] =
                    json!({ "corsError": error, "failedParameter": parameter });
            }
            send("Network.loadingFailed", params);
            to_sessions(
                hub,
                out,
                local,
                target,
                |slot| slot.log_on,
                "Log.entryAdded",
                || {
                    json!({
                        "entry": {
                            "source": "network",
                            "level": "error",
                            "text": format!("Failed to load resource: {error_text}"),
                            "timestamp": row.timestamp * 1000.0,
                            "url": row.url,
                            "networkRequestId": wire_id,
                        }
                    })
                },
            );
            continue;
        }
        let landed = if row.final_url.is_empty() {
            &row.url
        } else {
            &row.final_url
        };
        let content_type = row
            .response_headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map(|(_, value)| value.as_str())
            .unwrap_or("");
        let mime = content_type.split(';').next().unwrap_or("").trim();
        let charset = content_type
            .split(';')
            .skip(1)
            .find_map(|part| part.trim().strip_prefix("charset="))
            .unwrap_or("")
            .trim_matches('"');
        let raw_wire_status = row
            .headers
            .get("__diting_raw_status")
            .and_then(|s| s.parse::<u16>().ok());
        let raw_wire_headers = row
            .headers
            .get("__diting_raw_resp_headers")
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let is_revalidated_304 = raw_wire_status == Some(304);
        let from_disk_cache = row.from_cache && !is_revalidated_304;
        if from_disk_cache {
            send(
                "Network.requestServedFromCache",
                json!({ "requestId": wire_id }),
            );
        }
        for slot in hub.sessions.values() {
            if slot.on(target)
                && slot.network_on
                && let Ok(mut seen) = slot.network_seen_ids.lock()
            {
                seen.insert(wire_id.to_string());
            }
        }
        let mut resp_frame = json!({
            "requestId": wire_id,
            "loaderId": effective_loader,
            "timestamp": row.timestamp,
            "type": kind,
            "response": {
                "url": landed,
                "status": row.status,
                "statusText": "",
                "headers": headers(&row.response_headers),
                "mimeType": mime,
                "charset": charset,
                "fromDiskCache": from_disk_cache,
                "fromServiceWorker": false,
                "fromPrefetchCache": false,
                "connectionReused": false,
                "connectionId": 0,
                "encodedDataLength": row.body_size,
                "securityState": "unknown",
            },
            "hasExtraInfo": true,
        });
        if !to_worker {
            resp_frame["frameId"] = json!(target);
        }
        send("Network.responseReceived", resp_frame);
        if total_hops.saturating_sub(1) >= resp_extra_count
            && !page.response_extra_announced.contains(wire_id)
        {
            send(
                "Network.responseReceivedExtraInfo",
                json!({
                    "requestId": wire_id,
                    "blockedCookies": [],
                    "headers": raw_wire_headers.unwrap_or_else(|| headers(&row.response_headers)),
                    "statusCode": raw_wire_status.unwrap_or(row.status),
                    "resourceIPAddressSpace": "Local",
                }),
            );
        }
        let log_entry_to_emit = if row.status >= 400 {
            let reason = http_status_reason(row.status);
            let text = if reason.is_empty() {
                format!(
                    "Failed to load resource: the server responded with a status of {}",
                    row.status
                )
            } else {
                format!(
                    "Failed to load resource: the server responded with a status of {} ({})",
                    row.status, reason
                )
            };
            let ts_ms = super::now_secs() * 1000.0;
            let entry = json!({
                "source": "network",
                "level": "error",
                "text": text,
                "timestamp": ts_ms,
                "url": landed,
                "networkRequestId": wire_id,
            });
            if let Ok(mut logs) = page.log_entries.lock() {
                const MAX_LOG_ENTRIES: usize = 2048;
                if logs.len() >= MAX_LOG_ENTRIES {
                    let drop_n = logs.len() - MAX_LOG_ENTRIES + 1;
                    logs.drain(..drop_n);
                }
                logs.push(entry.clone());
            }
            Some(entry)
        } else {
            None
        };
        if (kind == "Script" && row.status >= 400)
            || (kind == "Document" && matches!(row.failure, Some(NetFailure::Aborted)))
        {
            send(
                "Network.loadingFailed",
                json!({
                    "requestId": wire_id,
                    "timestamp": row.timestamp,
                    "type": kind,
                    "errorText": "net::ERR_ABORTED",
                    "canceled": true,
                }),
            );
        } else {
            if row.body_size > 0 {
                send(
                    "Network.dataReceived",
                    json!({
                        "requestId": wire_id,
                        "timestamp": row.timestamp,
                        "dataLength": row.body_size,
                        "encodedDataLength": row.body_size,
                    }),
                );
            }
            send(
                "Network.loadingFinished",
                json!({
                    "requestId": wire_id,
                    "timestamp": row.timestamp,
                    "encodedDataLength": row.body_size,
                    "encodedBodyLength": row.body_size,
                }),
            );
        }
        if let Some(entry) = log_entry_to_emit {
            to_sessions(
                hub,
                out,
                local,
                target,
                |s| s.log_on,
                "Log.entryAdded",
                || json!({ "entry": entry }),
            );
        }
    }
}

/// Remember which engine row the current loader's document is told as, so
/// `Network.getResponseBody` can translate the wire id back.
pub(super) fn remember_doc_rows(page: &mut PageSlot, rows: &[NetworkEvent]) {
    let loader = loader_of(page);
    let mut saw_doc_ct = false;
    for row in rows {
        if row.resource_type == "Document" {
            page.doc_rows.insert(loader.clone(), row.request_id.clone());
            page.main_csp = row
                .response_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
                .map(|(_, v)| v.clone());
            page.csp_issue_emitted = false;
            page.audit_issues.clear();
            page.manifest_cache = None;
            if let Some((_, ct)) = row
                .response_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                let mime = ct.split(';').next().unwrap_or("").trim();
                if !mime.is_empty() {
                    page.mime_type = mime.to_ascii_lowercase();
                    saw_doc_ct = true;
                }
            }
        }
    }
    if !saw_doc_ct {
        if let Some(rest) = page.url.strip_prefix("data:") {
            let head = rest.split(',').next().unwrap_or("");
            let mime = head.split(';').next().unwrap_or("").trim();
            page.mime_type = if mime.is_empty() {
                "text/plain".to_string()
            } else {
                mime.to_ascii_lowercase()
            };
        } else {
            page.mime_type = "text/html".to_string();
        }
    }
    if page.doc_rows.len() > 16 {
        let keep_from = page.loader.saturating_sub(16);
        page.doc_rows.retain(|wire, _| {
            wire.rsplit_once("ldr")
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .is_some_and(|n| n >= keep_from)
        });
    }
}

/// `Network.getResponseBody`: the body the page kept for the request, as
/// Chrome words it — text as is, anything else base64. A request nothing
/// was kept for is `No resource with given identifier found`, enabled or
/// not.
pub(super) async fn response_body(
    hub: SharedHub,
    session: &str,
    params: &Value,
) -> Result<Value, Failure> {
    let request_id = string(params, "requestId")?.to_string();
    let (engine, request_id, max_res, max_total) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        let slot = hub.sessions.get(session);
        let network_on = slot.is_some_and(|s| s.network_on);
        let seen = slot.is_some_and(|s| {
            s.network_seen_ids
                .lock()
                .ok()
                .is_some_and(|set| set.contains(&request_id))
        });
        if !network_on || !seen {
            return Err(Failure::from("No resource with given identifier found"));
        }
        // A document was told under its loader id; the engine knows the row.
        let request_id = page
            .doc_rows
            .get(&request_id)
            .cloned()
            .unwrap_or(request_id);
        (
            page.engine_session.clone(),
            request_id,
            slot.and_then(|s| s.max_resource_buffer_size),
            slot.and_then(|s| s.max_total_buffer_size),
        )
    };
    let kept = send_command(&engine, |reply| SessionCommand::ResponseBody {
        request_id,
        reply,
    })
    .await
    .map_err(|err| Failure::from(session_msg(err)))?;
    match kept {
        Some(body) => {
            let byte_len = if body.base64_encoded {
                let trimmed = body.body.as_bytes();
                let pad = trimmed.iter().rev().take(2).filter(|&&b| b == b'=').count();
                (trimmed.len() / 4) * 3 - pad
            } else {
                body.body.len()
            };
            let evicted = max_res.is_some_and(|lim| lim >= 0 && byte_len > lim as usize)
                || max_total.is_some_and(|lim| lim >= 0 && byte_len > lim as usize);
            if evicted {
                return Err(Failure::from(
                    "Request content was evicted from inspector cache",
                ));
            }
            Ok(json!({ "body": body.body, "base64Encoded": body.base64_encoded }))
        }
        None => Err(Failure::from("No resource with given identifier found")),
    }
}

/// `Network.getRequestPostData`: returns the POST body recorded for `requestId`.
pub(super) async fn request_post_data(
    hub: SharedHub,
    session: &str,
    params: &Value,
) -> Result<Value, Failure> {
    let request_id = string(params, "requestId")?.to_string();
    let (engine, request_id) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        let slot = hub.sessions.get(session);
        let network_on = slot.is_some_and(|s| s.network_on);
        let seen = slot.is_some_and(|s| {
            s.network_seen_ids
                .lock()
                .ok()
                .is_some_and(|set| set.contains(&request_id))
        });
        if !network_on || !seen {
            return Err(Failure::from("No post data available for the request"));
        }
        let request_id = page
            .doc_rows
            .get(&request_id)
            .cloned()
            .unwrap_or(request_id);
        (page.engine_session.clone(), request_id)
    };
    let kept = send_command(&engine, |reply| SessionCommand::RequestPostData {
        request_id,
        reply,
    })
    .await
    .map_err(|err| Failure::from(session_msg(err)))?;
    match kept {
        Some(pd) => Ok(json!({ "postData": pd })),
        None => Err(Failure::from("No post data available for the request")),
    }
}

/// `Network.loadNetworkResource`: fetches `url` via the page's HTTP client and
/// exposes the response body through an `IO` stream handle.
pub(super) async fn load_network_resource(
    hub: SharedHub,
    session: &str,
    params: &Value,
) -> Result<Value, Failure> {
    let url = string(params, "url")?.to_string();
    let (engine, streams) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        (page.engine_session.clone(), page.io_streams.clone())
    };
    match send_command(&engine, |reply| SessionCommand::LoadNetworkResource {
        url,
        reply,
    })
    .await
    {
        Ok((status, hdrs, bytes)) => {
            let handle = super::fetch::register_io_stream(&streams, bytes).await;
            let success = (200..400).contains(&status);
            Ok(json!({
                "resource": {
                    "success": success,
                    "httpStatusCode": status,
                    "stream": handle,
                    "headers": headers(&hdrs),
                }
            }))
        }
        Err(err) => Ok(json!({
            "resource": {
                "success": false,
                "netError": -2,
                "netErrorName": session_msg(err),
            }
        })),
    }
}

/// Build `Network.requestWillBeSentExtraInfo` headers, ensuring transport-level
/// headers (`Host`, `Accept-Encoding`) are present for HTTP/HTTPS requests.
pub(super) fn extra_request_headers(
    hop_url: &str,
    pairs: &std::collections::HashMap<String, String>,
    strip_basic_auth: bool,
) -> Value {
    let mut map = match headers(pairs) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    if strip_basic_auth {
        map.retain(|k, v| {
            !(k.eq_ignore_ascii_case("authorization")
                && v.as_str().is_some_and(|s| s.starts_with("Basic ")))
        });
    }
    let has_host = map.keys().any(|k| k.eq_ignore_ascii_case("host"));
    if !has_host
        && let Ok(parsed) = url::Url::parse(hop_url)
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host) = parsed.host_str()
    {
        let authority = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        map.insert("Host".to_string(), Value::String(authority));
    }
    let has_accept_encoding = map
        .keys()
        .any(|k| k.eq_ignore_ascii_case("accept-encoding"));
    if !has_accept_encoding {
        map.insert(
            "Accept-Encoding".to_string(),
            Value::String("gzip, deflate, br, zstd".to_string()),
        );
    }
    Value::Object(map)
}

fn http_status_reason(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_engine_knows_of_a_failure_is_chromes_word_for_it() {
        assert_eq!(
            failed(&NetFailure::ConnectionRefused).error_text,
            "net::ERR_CONNECTION_REFUSED"
        );
        assert_eq!(
            failed(&NetFailure::NameNotResolved).error_text,
            "net::ERR_NAME_NOT_RESOLVED"
        );
        assert_eq!(
            failed(&NetFailure::UnsafePort).error_text,
            "net::ERR_UNSAFE_PORT"
        );
        for (failure, chrome) in [
            (NetFailure::EmptyResponse, "net::ERR_EMPTY_RESPONSE"),
            (NetFailure::ConnectionReset, "net::ERR_CONNECTION_RESET"),
            (
                NetFailure::ContentLengthMismatch,
                "net::ERR_CONTENT_LENGTH_MISMATCH",
            ),
            (
                NetFailure::IncompleteChunkedEncoding,
                "net::ERR_INCOMPLETE_CHUNKED_ENCODING",
            ),
        ] {
            assert_eq!(failed(&failure).error_text, chrome, "{failure:?}");
        }
        assert_eq!(
            failed(&NetFailure::TimedOut).error_text,
            "net::ERR_TIMED_OUT"
        );
        assert_eq!(failed(&NetFailure::Other).error_text, "net::ERR_FAILED");
    }

    #[test]
    fn a_url_blocked_from_the_inspector_has_no_error_text() {
        let blocked = failed(&NetFailure::BlockedByInspector);
        assert_eq!(blocked.error_text, "");
        assert_eq!(blocked.blocked_reason, Some("inspector"));
        assert_eq!(blocked.cors, None);
    }

    #[test]
    fn a_cors_refusal_says_whether_the_header_was_missing_or_wrong() {
        let missing = failed(&NetFailure::CorsMissingAllowOrigin);
        assert_eq!(missing.error_text, "net::ERR_FAILED");
        assert_eq!(
            missing.cors,
            Some(("MissingAllowOriginHeader", String::new()))
        );
        let wrong = failed(&NetFailure::CorsAllowOriginMismatch(
            "http://example.test".into(),
        ));
        assert_eq!(
            wrong.cors,
            Some(("AllowOriginMismatch", "http://example.test".to_string()))
        );
    }

    #[test]
    fn a_failed_navigation_is_always_a_net_error() {
        assert_eq!(
            navigation_error(&NetFailure::BlockedByInspector),
            "net::ERR_FAILED"
        );
        assert_eq!(
            navigation_error(&NetFailure::ConnectionRefused),
            "net::ERR_CONNECTION_REFUSED"
        );
    }

    #[test]
    fn wave20c_headers_strip_internal_and_cookie_case_insensitively() {
        let mut map = std::collections::HashMap::new();
        map.insert("Accept".to_string(), "application/json".to_string());
        map.insert("Cookie".to_string(), "sid=abc".to_string());
        map.insert("__DITING_raw_status".to_string(), "304".to_string());
        map.insert("__diting_worker_wid".to_string(), "w1".to_string());
        let vis = browser_visible_request_headers(&map);
        let obj = vis.as_object().unwrap();
        assert_eq!(obj.len(), 1);
        assert_eq!(
            obj.get("Accept").and_then(Value::as_str),
            Some("application/json")
        );
        let all = headers(&map);
        let all_obj = all.as_object().unwrap();
        assert_eq!(all_obj.len(), 2);
        assert!(all_obj.contains_key("Cookie"));
        assert!(!all_obj.contains_key("__diting_worker_wid"));
    }
}
