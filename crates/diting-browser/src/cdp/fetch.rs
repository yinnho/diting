//! The `Fetch` domain: request interception. `Fetch.enable` arms the
//! page's interception channel; every paused request surfaces here as an
//! `InterceptedRequest`, is announced as `Fetch.requestPaused` to the
//! sessions that enabled the domain, and is answered by
//! `Fetch.continueRequest` / `fulfillRequest` / `failRequest` — resolved
//! straight from the pending map, never through the session actor: a
//! paused document request is what the navigate command itself waits on,
//! so routing the answer through the same serial channel would deadlock.
//!
//! Only the `Request` stage is honored: patterns asking for `Response`
//! pauses are accepted and simply never match (Chrome pauses after the
//! response arrived; the engine's hook sits before the send).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use diting::diting_js::ops::InterceptedRequest;
use diting::diting_net::{url_pattern_matches, InterceptResolution};

use super::params::{
    invalid, kinds, optional_boolean, optional_integer, optional_string, string, Kind,
};
use super::{ack, deliver, ok, page_of, page_of_mut, Failure, Out, SharedHub};
use crate::session::send_command;

/// One `Fetch.enable` pattern, already read for kind.
#[derive(Clone)]
struct FetchPattern {
    url_pattern: String,
    request_stage: String,
    resource_type: Option<String>,
}

pub(super) type StreamMap = Arc<AsyncMutex<HashMap<String, (Vec<u8>, usize)>>>;

static IO_STREAM_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_IO_STREAMS: usize = 256;

/// Insert a new `io-<seq>` handle into `streams`, evicting the oldest `io-*`
/// stream if the table reaches `MAX_IO_STREAMS` so unclosed streams cannot OOM.
async fn insert_io_stream(streams: &StreamMap, bytes: Vec<u8>) -> String {
    let handle = format!("io-{}", IO_STREAM_SEQ.fetch_add(1, Ordering::Relaxed));
    let mut map = streams.lock().await;
    while map.len() >= MAX_IO_STREAMS {
        let oldest = map
            .keys()
            .filter_map(|k| {
                k.strip_prefix("io-")
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(|n| (n, k.clone()))
            })
            .min_by_key(|(n, _)| *n)
            .map(|(_, k)| k)
            .or_else(|| map.keys().next().cloned());
        match oldest {
            Some(k) => {
                map.remove(&k);
            }
            None => break,
        }
    }
    map.insert(handle.clone(), (bytes, 0));
    handle
}

pub(super) async fn register_io_stream(streams: &StreamMap, bytes: Vec<u8>) -> String {
    insert_io_stream(streams, bytes).await
}

/// The page-level interception state the hub keeps while any session has
/// `Fetch` enabled: paused requests waiting for their answer, and the
/// patterns the drainer matches against (shared so a re-`enable` with new
/// patterns takes effect without re-arming the engine).
pub(super) struct FetchSlot {
    pub(super) pending: Arc<AsyncMutex<HashMap<String, InterceptedRequest>>>,
    patterns: Arc<RwLock<Vec<FetchPattern>>>,
    handle_auth: Arc<AtomicBool>,
    intercept_responses: Arc<RwLock<std::collections::HashSet<String>>>,
    pub(super) tx: mpsc::UnboundedSender<InterceptedRequest>,
}

/// `Fetch.enable`: read the patterns, mark the session, arm the page's
/// interception channel on first use, and spawn the drainer that turns
/// engine pauses into `Fetch.requestPaused` / `Fetch.authRequired` events.
pub(super) async fn enable(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let patterns = patterns(params)?;
    let auth_flag = optional_boolean(params, "handleAuthRequests")?.unwrap_or(false);

    // Sessions on the page that asked for pauses — the events go to all of
    // them; the first answer to a requestId resolves it (Chrome gives each
    // enabling session its own interception; the engine's channel is
    // page-level, so one pause is shared — the single-session case every
    // real client uses is exact).
    let (engine, target, spawn) = {
        let mut hub = hub.lock().await;
        hub.sessions
            .get_mut(session)
            .ok_or_else(|| Failure::from(format!("no such session {session}")))?
            .fetch_on = true;
        let page = page_of_mut(&mut hub, session)?;
        let patterns = Arc::new(RwLock::new(patterns));
        match &mut page.fetch {
            Some(slot) => {
                *slot.patterns.write().unwrap_or_else(|e| e.into_inner()) =
                    patterns.read().unwrap().clone();
                slot.handle_auth.store(auth_flag, Ordering::Relaxed);
                (None, None, None)
            }
            None => {
                let (tx, rx) = mpsc::unbounded_channel();
                let pending = Arc::new(AsyncMutex::new(HashMap::new()));
                let handle_auth = Arc::new(AtomicBool::new(auth_flag));
                let intercept_responses = Arc::new(RwLock::new(std::collections::HashSet::new()));
                let slot = FetchSlot {
                    pending: pending.clone(),
                    patterns: patterns.clone(),
                    handle_auth: handle_auth.clone(),
                    intercept_responses: intercept_responses.clone(),
                    tx: tx.clone(),
                };
                page.fetch = Some(slot);
                (
                    Some(page.engine_session.clone()),
                    Some(page.target_id.clone()),
                    Some((tx, rx, pending, patterns, handle_auth, intercept_responses)),
                )
            }
        }
    };
    if let (
        Some(engine),
        Some(target),
        Some((tx, rx, pending, patterns, handle_auth, intercept_responses)),
    ) = (engine, target, spawn)
    {
        send_command(&engine, |reply| crate::session::SessionCommand::Page {
            op: crate::session::PageOp::FetchIntercept { tx: Some(tx) },
            reply,
        })
        .await
        .map_err(|err| super::runtime::engine_failure(super::session_msg(err)))?;
        let _ = send_command(&engine, |reply| crate::session::SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_fetch_on".to_string(),
                source: "globalThis.__diting_fetch_enabled = true;".to_string(),
                run_immediately: true,
            },
            reply,
        })
        .await;
        drain(
            hub.clone(),
            target,
            rx,
            pending,
            patterns,
            handle_auth,
            intercept_responses,
        );
    }
    Ok(ack(id, session))
}

/// `Fetch.disable`: the session stops hearing pauses; when no session on
/// the page still wants them, the engine channel is disarmed and every
/// pending pause falls through to the real request (Continue semantics —
/// dropping the resolver reads as no answer).
pub(super) async fn disable(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    kinds(params, &[])?;
    let (engine, disarm, old_pending) = {
        let mut hub = hub.lock().await;
        let slot = hub
            .sessions
            .get_mut(session)
            .ok_or_else(|| Failure::from(format!("no such session {session}")))?;
        slot.fetch_on = false;
        let target = match &slot.attached {
            super::Attached::Page(target) => target.clone(),
            super::Attached::Browser(_) | super::Attached::Tab(_) | super::Attached::Worker(_) => {
                return Err(Failure::from("Fetch domain needs a page session"));
            }
        };
        let still_on = hub
            .sessions
            .values()
            .any(|other| other.id != session && other.on(&target) && other.fetch_on);
        if still_on {
            (None, false, None)
        } else {
            let page = page_of_mut(&mut hub, session)?;
            let old = page.fetch.take().map(|f| f.pending);
            (Some(page.engine_session.clone()), true, old)
        }
    };
    if let Some(pending) = old_pending {
        pending.lock().await.clear();
    }
    if disarm {
        if let Some(engine) = engine {
            send_command(&engine, |reply| crate::session::SessionCommand::Page {
                op: crate::session::PageOp::FetchIntercept { tx: None },
                reply,
            })
            .await
            .map_err(|err| super::runtime::engine_failure(super::session_msg(err)))?;
            let _ = send_command(&engine, |reply| crate::session::SessionCommand::Page {
                op: crate::session::PageOp::RemoveInitScript {
                    identifier: "__diting_fetch_on".to_string(),
                },
                reply,
            })
            .await;
            let _ = send_command(&engine, |reply| crate::session::SessionCommand::Eval {
                script: "globalThis.__diting_fetch_enabled = false;".to_string(),
                timeout_ms: Some(1000),
                reply,
            })
            .await;
        }
    }
    Ok(ack(id, session))
}

/// `IO.read` / `IO.close` on the browser's own handle table (trace streams).
pub(super) async fn browser_io(
    hub: SharedHub,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let streams = hub.lock().await.io.clone();
    stream_io(streams, id, session, method, params).await
}

async fn stream_io(
    streams: StreamMap,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let handle = string(params, "handle")?;
    if method == "IO.close" {
        let mut map = streams.lock().await;
        if handle.starts_with("blob:") {
            if let Some((_, cursor)) = map.get_mut(handle) {
                *cursor = 0;
            }
            return Ok(Out::from_frames(vec![ok(id, session, json!({}))]));
        }
        if map.remove(handle).is_none() {
            return Err(Failure::from("Invalid stream handle"));
        }
        return Ok(Out::from_frames(vec![ok(id, session, json!({}))]));
    }
    const MAX_IO_READ_BYTES: usize = 4 * 1024 * 1024;
    let offset = optional_integer(params, "offset")?.map(|v| v.max(0) as usize);
    let size = optional_integer(params, "size")?
        .map(|v| (v.max(1) as usize).min(MAX_IO_READ_BYTES))
        .unwrap_or(65536);
    let mut map = streams.lock().await;
    let Some((bytes, cursor)) = map.get_mut(handle) else {
        return Err(Failure::from("Invalid stream handle"));
    };
    let start = offset.unwrap_or(*cursor).min(bytes.len());
    let end = start.saturating_add(size).min(bytes.len());
    let chunk = &bytes[start..end];
    *cursor = end;
    let eof = end >= bytes.len();
    let (data, base64_encoded) = match std::str::from_utf8(chunk) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (
            base64::engine::general_purpose::STANDARD.encode(chunk),
            true,
        ),
    };
    Ok(Out::from_frames(vec![ok(
        id,
        session,
        json!({ "data": data, "eof": eof, "base64Encoded": base64_encoded }),
    )]))
}

/// `Fetch.continueRequest` / `fulfillRequest` / `failRequest`: look the
/// pause up in the page's pending map and hand it the client's answer.
/// The map lives on the hub, so this never touches the session actor —
/// the whole point of the bypass.
pub(super) async fn resolve(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    if matches!(method, "IO.read" | "IO.close") {
        let handle = string(params, "handle")?;
        if handle.starts_with("blob:") {
            let blob_streams = {
                let guard = hub.lock().await;
                let ctx = page_of(&guard, session)?.context.clone();
                guard.context_blobs.get(&ctx).cloned()
            };
            let Some(streams) = blob_streams else {
                if method == "IO.close" {
                    return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
                }
                return Err(Failure::from("Read failed"));
            };
            let present = streams.lock().await.contains_key(handle);
            if !present {
                if method == "IO.close" {
                    return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
                }
                return Err(Failure::from("Read failed"));
            }
            return stream_io(streams, id, Some(session), method, params).await;
        }
        let (page_streams, hub_streams) = {
            let guard = hub.lock().await;
            (
                page_of(&guard, session)?.io_streams.clone(),
                guard.io.clone(),
            )
        };
        let own = page_streams.lock().await.contains_key(handle);
        let streams = if own { page_streams } else { hub_streams };
        return stream_io(streams, id, Some(session), method, params).await;
    }

    let request_id = string(params, "requestId")?;
    if matches!(
        method,
        "Fetch.getResponseBody" | "Fetch.takeResponseBodyAsStream"
    ) {
        let (pending, streams) = {
            let guard = hub.lock().await;
            let page = page_of(&guard, session)?;
            let slot = page
                .fetch
                .as_ref()
                .ok_or_else(|| Failure::from("Invalid InterceptionId.".to_string()))?;
            (slot.pending.clone(), page.io_streams.clone())
        };
        let mut map = pending.lock().await;
        let Some(req) = map.get_mut(request_id) else {
            return Err(Failure::from("Invalid InterceptionId.".to_string()));
        };
        if method == "Fetch.getResponseBody" {
            let bytes = req.response_body.as_deref().unwrap_or(&[]);
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            return Ok(Out::from_frames(vec![ok(
                id,
                Some(session),
                json!({ "body": b64, "base64Encoded": true }),
            )]));
        }
        let bytes = req.response_body.take().unwrap_or_default();
        drop(map);
        let handle = insert_io_stream(&streams, bytes).await;
        return Ok(Out::from_frames(vec![ok(
            id,
            Some(session),
            json!({ "stream": handle }),
        )]));
    }

    let mut want_intercept_response = false;
    let resolution = match method {
        "Fetch.continueRequest" => {
            optional_string(params, "url")?;
            optional_string(params, "method")?;
            optional_string(params, "postData")?;
            let headers = header_entries(params)?;
            want_intercept_response =
                optional_boolean(params, "interceptResponse")?.unwrap_or(false);
            InterceptResolution::Continue {
                url: optional_string(params, "url")?.map(str::to_string),
                method: optional_string(params, "method")?.map(str::to_string),
                headers,
                body: post_data(params)?,
            }
        }
        "Fetch.continueResponse" => {
            let code = optional_integer(params, "responseCode")?;
            if let Some(c) = code {
                if !(100..=999).contains(&c) {
                    return Err(invalid("Invalid parameters"));
                }
            }
            optional_string(params, "responsePhrase")?;
            let mut headers = header_entries(params)?;
            if let Some(c) = code {
                headers
                    .get_or_insert_with(HashMap::new)
                    .insert("__diting_override_status".to_string(), c.to_string());
            }
            InterceptResolution::Continue {
                url: None,
                method: None,
                headers,
                body: None,
            }
        }
        "Fetch.continueWithAuth" => {
            let resp = params
                .get("authChallengeResponse")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("authChallengeResponse required"))?;
            let kind = resp
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or("Default");
            let cancel = kind == "CancelAuth";
            let username = resp
                .get("username")
                .and_then(Value::as_str)
                .map(str::to_string);
            let password = resp
                .get("password")
                .and_then(Value::as_str)
                .map(str::to_string);
            InterceptResolution::Auth {
                username,
                password,
                cancel,
            }
        }
        "Fetch.fulfillRequest" => {
            let code = super::params::integer(params, "responseCode")?;
            if !(100..=999).contains(&code) {
                return Err(invalid("Invalid parameters"));
            }
            optional_string(params, "responsePhrase")?;
            let headers = header_entries(params)?;
            InterceptResolution::Fulfill {
                status: code as u16,
                headers: headers.unwrap_or_default(),
                body: post_data(params)?.unwrap_or_default(),
            }
        }
        "Fetch.failRequest" => {
            let reason = string(params, "errorReason")?;
            kinds(params, &[("errorReason", Kind::Text)])?;
            InterceptResolution::Fail {
                reason: reason.to_string(),
            }
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };
    let (pending, intercept_responses, patterns_arc, context_jar) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        let jar = hub.context_jars.get(&page.context).cloned();
        let (pending, intercept_responses, patterns_arc) = page
            .fetch
            .as_ref()
            .map(|slot| {
                (
                    slot.pending.clone(),
                    slot.intercept_responses.clone(),
                    slot.patterns.clone(),
                )
            })
            .ok_or_else(|| Failure::from("Invalid InterceptionId.".to_string()))?;
        (pending, intercept_responses, patterns_arc, jar)
    };
    let request = pending.lock().await.remove(request_id);
    match request {
        Some(request) => {
            let mut resolution = resolution;
            if let (InterceptResolution::Fulfill { headers, .. }, Some(jar)) =
                (&resolution, context_jar.as_ref())
            {
                if let Ok(parsed_url) = url::Url::parse(&request.url) {
                    for (name, value) in headers {
                        if name.eq_ignore_ascii_case("set-cookie") {
                            jar.set_cookie(value, &parsed_url);
                        }
                    }
                }
            }
            if want_intercept_response && !request.request_id.is_empty() {
                const MAX_INTERCEPT_RESPONSES: usize = 2048;
                let mut set = intercept_responses
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                if set.len() >= MAX_INTERCEPT_RESPONSES {
                    set.clear();
                }
                set.insert(request.request_id.clone());
            }
            let has_response_pattern = patterns_arc
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|p| p.request_stage.eq_ignore_ascii_case("Response"));
            if request.response_status.is_none()
                && (want_intercept_response || has_response_pattern)
            {
                if let InterceptResolution::Continue {
                    ref mut headers, ..
                } = resolution
                {
                    match headers {
                        Some(h) => {
                            h.insert("__diting_intercept_response".to_string(), "1".to_string());
                        }
                        None => {
                            *headers = Some(HashMap::from([
                                ("__diting_intercept_response".to_string(), "1".to_string()),
                                ("__diting_headers_unspecified".to_string(), "1".to_string()),
                            ]));
                        }
                    }
                }
            }
            let _ = request.resolver.send(resolution);
            Ok(ack(id, session))
        }
        None => Err(Failure::from("Invalid InterceptionId.".to_string())),
    }
}

/// The drainer: engine pauses in, `Fetch.requestPaused` events out, and
/// the pending map the resolution commands answer from. Ends when the
/// page's interception channel closes (page or session teardown) — the
/// pending map then drops with it and in-flight pauses fall through.
fn drain(
    hub: SharedHub,
    target: String,
    mut rx: mpsc::UnboundedReceiver<InterceptedRequest>,
    pending: Arc<AsyncMutex<HashMap<String, InterceptedRequest>>>,
    patterns: Arc<RwLock<Vec<FetchPattern>>>,
    handle_auth: Arc<AtomicBool>,
    intercept_responses: Arc<RwLock<std::collections::HashSet<String>>>,
) {
    tokio::spawn(async move {
        let mut counter = 0u64;
        let mut row_to_job: HashMap<String, String> = HashMap::new();
        let is_xhr_bucket = |rt: &str| {
            rt.eq_ignore_ascii_case("Fetch")
                || rt.eq_ignore_ascii_case("XHR")
                || rt.eq_ignore_ascii_case("EventSource")
        };
        while let Some(mut request) = rx.recv().await {
            let worker_wid = request.headers.remove("__diting_worker_wid");
            let fresh_job_id =
                |row_id: &str, counter: &mut u64, map: &mut HashMap<String, String>| -> String {
                    *counter += 1;
                    let id = format!("interception-job-{}.0", *counter);
                    if !row_id.is_empty() {
                        if map.len() > 512 {
                            map.clear();
                        }
                        map.insert(row_id.to_string(), id.clone());
                    }
                    id
                };
            let auth_job_id =
                |row_id: &str, counter: &mut u64, map: &mut HashMap<String, String>| -> String {
                    if !row_id.is_empty() {
                        if let Some(existing) = map.get(row_id) {
                            return existing.clone();
                        }
                    }
                    fresh_job_id(row_id, counter, map)
                };
            // 1. 401/407 Auth challenge pause (`response_status == Some(401 | 407)` and `response_body.is_none()`).
            if matches!(request.response_status, Some(401 | 407)) && request.response_body.is_none()
            {
                if !handle_auth.load(Ordering::Relaxed) {
                    let _ = request.resolver.send(InterceptResolution::Auth {
                        username: None,
                        password: None,
                        cancel: false,
                    });
                    continue;
                }
                let is_proxy = request.response_status == Some(407);
                let request_id = auth_job_id(&request.request_id, &mut counter, &mut row_to_job);
                let origin = if is_proxy {
                    request
                        .response_headers
                        .as_ref()
                        .and_then(|h| {
                            h.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("x-diting-proxy-origin"))
                                .map(|(_, v)| v.clone())
                        })
                        .unwrap_or_default()
                } else {
                    url::Url::parse(&request.url)
                        .ok()
                        .map(|u| u.origin().ascii_serialization())
                        .unwrap_or_default()
                };
                let auth_header_name = if is_proxy {
                    "proxy-authenticate"
                } else {
                    "www-authenticate"
                };
                let www_auth = request
                    .response_headers
                    .as_ref()
                    .and_then(|h| {
                        h.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case(auth_header_name))
                            .map(|(_, v)| v.as_str())
                    })
                    .unwrap_or("");
                let scheme = www_auth
                    .split_whitespace()
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("basic")
                    .to_ascii_lowercase();
                let realm = www_auth
                    .split("realm=")
                    .nth(1)
                    .map(|r| {
                        r.split(',')
                            .next()
                            .unwrap_or(r)
                            .trim()
                            .trim_matches('"')
                            .to_string()
                    })
                    .unwrap_or_default();
                let auth_rt = if is_xhr_bucket(&request.resource_type) {
                    "XHR"
                } else {
                    request.resource_type.as_str()
                };
                let auth_ev = json!({
                    "requestId": request_id,
                    "request": {
                        "url": request.url,
                        "method": request.method,
                        "headers": super::network_events::browser_visible_request_headers(&request.headers),
                    },
                    "frameId": target,
                    "resourceType": auth_rt,
                    "authChallenge": {
                        "source": if is_proxy { "Proxy" } else { "Server" },
                        "origin": origin,
                        "scheme": scheme,
                        "realm": realm,
                    },
                });
                let mut out = Out::default();
                {
                    let hub = hub.lock().await;
                    let sessions: Vec<(u64, Option<String>)> = hub
                        .sessions
                        .values()
                        .filter(|slot| slot.on(&target) && slot.fetch_on)
                        .map(|slot| (slot.client, hub.level(Some(&slot.id))))
                        .collect();
                    for (client, level) in sessions {
                        deliver(
                            &hub,
                            &mut out,
                            0,
                            (client, level),
                            "Fetch.authRequired",
                            auth_ev.clone(),
                        );
                    }
                }
                {
                    const MAX_PENDING_FETCH: usize = 1024;
                    let mut pmap = pending.lock().await;
                    if pmap.len() >= MAX_PENDING_FETCH {
                        let _ = request.resolver.send(InterceptResolution::Auth {
                            cancel: false,
                            username: None,
                            password: None,
                        });
                        continue;
                    }
                    pmap.insert(request_id, request);
                }
                for (outbox, frame) in out.spill {
                    let _ = outbox.send(frame);
                }
                continue;
            }

            let is_response_stage = request.response_status.is_some();
            let stage_name = if is_response_stage {
                "Response"
            } else {
                "Request"
            };
            let mut resource_type = request.resource_type.clone();
            if resource_type == "Fetch" {
                let is_sse = request.headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("accept")
                        && v.to_ascii_lowercase().contains("text/event-stream")
                });
                if is_sse {
                    resource_type = "EventSource".to_string();
                } else {
                    let is_xhr = {
                        let guard = hub.lock().await;
                        guard.pages.get(&target).is_some_and(|p| {
                            p.pending_xhr_hints.lock().ok().is_some_and(|q| {
                                q.iter().any(|(u, m)| {
                                    u == &request.url && m.eq_ignore_ascii_case(&request.method)
                                })
                            })
                        })
                    };
                    if is_xhr {
                        resource_type = "XHR".to_string();
                    }
                }
            }
            let fetch_resource_type = if is_xhr_bucket(&resource_type) {
                "XHR"
            } else if resource_type.eq_ignore_ascii_case("TextTrack") {
                "Media"
            } else {
                resource_type.as_str()
            };
            let forced_response = is_response_stage
                && !request.request_id.is_empty()
                && intercept_responses
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request.request_id);
            let pats = patterns.read().unwrap_or_else(|e| e.into_inner()).clone();
            let matched = forced_response
                || pats.iter().any(|p| {
                    p.request_stage == stage_name
                        && url_pattern_matches(&p.url_pattern, &request.url)
                        && p.resource_type.as_deref().is_none_or(|rt| {
                            rt.eq_ignore_ascii_case(&resource_type)
                                || (is_xhr_bucket(rt) && is_xhr_bucket(&resource_type))
                                || (rt.eq_ignore_ascii_case("Media")
                                    && resource_type.eq_ignore_ascii_case("TextTrack"))
                        })
                });
            if !matched {
                // Not this client's business: continue untouched, without
                // ever announcing a pause Chrome would not have sent.
                let auto_headers = (!is_response_stage
                    && pats
                        .iter()
                        .any(|p| p.request_stage.eq_ignore_ascii_case("Response")))
                .then(|| {
                    HashMap::from([
                        ("__diting_intercept_response".to_string(), "1".to_string()),
                        ("__diting_headers_unspecified".to_string(), "1".to_string()),
                    ])
                });
                let _ = request.resolver.send(InterceptResolution::Continue {
                    url: None,
                    method: None,
                    headers: auto_headers,
                    body: None,
                });
                continue;
            }
            let request_id = if request.response_status.is_some() {
                auth_job_id(&request.request_id, &mut counter, &mut row_to_job)
            } else {
                fresh_job_id(&request.request_id, &mut counter, &mut row_to_job)
            };
            let engine_row_id = request.request_id.clone();
            let mut paused = json!({
                "requestId": request_id,
                "request": {
                    "url": request.url,
                    "method": request.method,
                    "headers": super::network_events::browser_visible_request_headers(&request.headers),
                },
                "frameId": target,
                "resourceType": fetch_resource_type,
                "requestStage": stage_name,
            });
            if let Some(status) = request.response_status {
                paused["responseStatusCode"] = json!(status);
                if let Some(hdrs) = &request.response_headers {
                    let list: Vec<Value> = hdrs
                        .iter()
                        .map(|(k, v)| json!({ "name": k, "value": v }))
                        .collect();
                    paused["responseHeaders"] = Value::Array(list);
                }
            }
            if let Some(body) = request.post_data.as_ref().filter(|b| !b.is_empty()) {
                use base64::Engine as _;
                let text = String::from_utf8_lossy(body);
                let b64 = base64::engine::general_purpose::STANDARD.encode(body);
                paused["request"]["hasPostData"] = json!(true);
                paused["request"]["postData"] = json!(text);
                paused["request"]["postDataEntries"] = json!([{ "bytes": b64 }]);
            }
            let mut out = Out::default();
            {
                let mut hub = hub.lock().await;
                if !hub.pages.contains_key(&target) {
                    drop(hub);
                    pending.lock().await.remove(&request_id);
                    let _ = request.resolver.send(InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers: None,
                        body: None,
                    });
                    continue;
                }
                let page_extra = hub.pages[&target].extra_headers.clone();
                let merge_extra = |hdrs: &mut HashMap<String, String>| {
                    for (k, v) in &page_extra {
                        if !hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                            hdrs.insert(k.clone(), v.clone());
                        }
                    }
                };
                if !page_extra.is_empty() {
                    if let Some(hdrs) = paused["request"]["headers"].as_object_mut() {
                        for (k, v) in &page_extra {
                            let exists = hdrs.keys().any(|ek| ek.eq_ignore_ascii_case(k));
                            if !exists {
                                hdrs.insert(k.clone(), json!(v));
                            }
                        }
                    }
                }
                let (pfx, next_loader, cur_loader, document_url) = {
                    let page = &hub.pages[&target];
                    let pfx = page.target_id[..page.target_id.len().min(8)].to_string();
                    (pfx, page.loader + 1, page.loader, page.url.clone())
                };
                let network_id = if resource_type == "Document" {
                    format!("{pfx}-ldr{next_loader}")
                } else {
                    engine_row_id.clone()
                };
                if !network_id.is_empty() {
                    let now = super::now_secs();
                    let worker_net_sessions = worker_wid
                        .as_deref()
                        .map(|wid| super::workers::worker_network_sessions(&hub, &target, wid))
                        .unwrap_or_default();
                    let to_worker = !worker_net_sessions.is_empty();
                    let loader = if to_worker {
                        String::new()
                    } else if resource_type == "Document" {
                        network_id.clone()
                    } else {
                        format!("{pfx}-ldr{cur_loader}")
                    };
                    let initiator = match resource_type.as_str() {
                        "Fetch" | "XHR" => {
                            json!({ "type": "script", "stack": { "callFrames": [] } })
                        }
                        _ => json!({ "type": "other" }),
                    };
                    paused["networkId"] = json!(network_id);

                    let net_sessions: Vec<(u64, Option<String>)> = if to_worker {
                        worker_net_sessions.clone()
                    } else {
                        hub.sessions
                            .values()
                            .filter(|slot| slot.on(&target) && (slot.network_on || slot.fetch_on))
                            .map(|slot| (slot.client, hub.level(Some(&slot.id))))
                            .collect()
                    };
                    let extra_net_sessions: Vec<(u64, Option<String>)> = if to_worker {
                        worker_net_sessions
                    } else {
                        hub.sessions
                            .values()
                            .filter(|slot| slot.on(&target) && slot.network_on)
                            .map(|slot| (slot.client, hub.level(Some(&slot.id))))
                            .collect()
                    };

                    let (mut sent_req_hops, mut sent_req_extra_hops, mut sent_resp_extra_hops) = {
                        let page = hub.pages.get_mut(&target).expect("checked above");
                        if page.announced.insert(network_id.clone()) {
                            page.announced_order.push_back(network_id.clone());
                            while page.announced_order.len() > 1024 {
                                if let Some(oldest) = page.announced_order.pop_front() {
                                    page.announced.remove(&oldest);
                                    page.request_extra_announced.remove(&oldest);
                                    page.response_extra_announced.remove(&oldest);
                                    page.announced_req_hops.remove(&oldest);
                                    page.announced_req_extra_hops.remove(&oldest);
                                    page.announced_resp_extra_hops.remove(&oldest);
                                }
                            }
                        }
                        (
                            page.announced_req_hops
                                .get(&network_id)
                                .copied()
                                .unwrap_or(0),
                            page.announced_req_extra_hops
                                .get(&network_id)
                                .copied()
                                .unwrap_or(0),
                            page.announced_resp_extra_hops
                                .get(&network_id)
                                .copied()
                                .unwrap_or(0),
                        )
                    };

                    let prior_hops = &request.redirect_hops;
                    let cur_hop_idx = prior_hops.len();
                    let initial_hop_url = request
                        .initial_url
                        .as_deref()
                        .unwrap_or(request.url.as_str());
                    let build_redirect_resp = |hop_i: usize| -> Option<Value> {
                        if hop_i == 0 {
                            return None;
                        }
                        let prev = &prior_hops[hop_i - 1];
                        let from_url = if hop_i == 1 {
                            initial_hop_url
                        } else {
                            prior_hops[hop_i - 2].url.as_str()
                        };
                        Some(json!({
                            "url": from_url,
                            "status": prev.status,
                            "statusText": "",
                            "headers": super::network_events::headers(&prev.headers),
                            "mimeType": "",
                            "charset": "",
                            "fromDiskCache": false,
                            "fromServiceWorker": false,
                            "fromPrefetchCache": false,
                            "connectionReused": false,
                            "connectionId": 0,
                            "encodedDataLength": 0,
                            "securityState": "unknown",
                        }))
                    };

                    // 1. Emit any unannounced prior redirect hops `0..cur_hop_idx`.
                    for i in 0..cur_hop_idx {
                        let hop_url = if i == 0 {
                            initial_hop_url
                        } else {
                            prior_hops[i - 1].url.as_str()
                        };
                        let hop_method = prior_hops[i].request_method.as_deref().unwrap_or("GET");
                        let mut hop_hdrs =
                            prior_hops[i].request_headers.clone().unwrap_or_default();
                        merge_extra(&mut hop_hdrs);
                        let hop_pd = prior_hops[i].request_post_data.as_deref();

                        if sent_req_hops < i + 1 {
                            let mut req_obj = json!({
                                "url": hop_url,
                                "method": hop_method,
                                "headers": super::network_events::browser_visible_request_headers(&hop_hdrs),
                                "initialPriority": "High",
                                "referrerPolicy": "strict-origin-when-cross-origin",
                                "mixedContentType": "none",
                            });
                            if !hop_method.eq_ignore_ascii_case("GET")
                                && !hop_method.eq_ignore_ascii_case("HEAD")
                            {
                                if let Some(pd) = hop_pd.filter(|s| !s.is_empty()) {
                                    req_obj["hasPostData"] = json!(true);
                                    req_obj["postData"] = json!(pd);
                                }
                            }
                            let redirect_resp = build_redirect_resp(i);
                            let mut wbs = json!({
                                "requestId": network_id,
                                "loaderId": loader,
                                "documentURL": document_url,
                                "request": req_obj,
                                "timestamp": now,
                                "wallTime": now,
                                "initiator": initiator,
                                "redirectHasExtraInfo": redirect_resp.is_some(),
                                "type": resource_type,
                                "hasUserGesture": false,
                            });
                            if !to_worker {
                                wbs["frameId"] = json!(target);
                            }
                            if let Some(rr) = redirect_resp {
                                wbs["redirectResponse"] = rr;
                            }
                            for (client, level) in &net_sessions {
                                deliver(
                                    &hub,
                                    &mut out,
                                    0,
                                    (*client, level.clone()),
                                    "Network.requestWillBeSent",
                                    wbs.clone(),
                                );
                            }
                            sent_req_hops = i + 1;
                        }
                        if !extra_net_sessions.is_empty() && sent_req_extra_hops < i + 1 {
                            let page = &hub.pages[&target];
                            let req_extra = json!({
                                "requestId": network_id,
                                "associatedCookies": super::network_events::associated_cookies_json(&hub, page, hop_url),
                                "headers": super::network_events::extra_request_headers(hop_url, &hop_hdrs, true),
                            });
                            for (client, level) in &extra_net_sessions {
                                deliver(
                                    &hub,
                                    &mut out,
                                    0,
                                    (*client, level.clone()),
                                    "Network.requestWillBeSentExtraInfo",
                                    req_extra.clone(),
                                );
                            }
                            sent_req_extra_hops = i + 1;
                        }
                        if !extra_net_sessions.is_empty() && sent_resp_extra_hops < i + 1 {
                            let resp_extra = json!({
                                "requestId": network_id,
                                "blockedCookies": [],
                                "headers": super::network_events::headers(&prior_hops[i].headers),
                                "statusCode": prior_hops[i].status,
                                "resourceIPAddressSpace": "Local",
                            });
                            for (client, level) in &extra_net_sessions {
                                deliver(
                                    &hub,
                                    &mut out,
                                    0,
                                    (*client, level.clone()),
                                    "Network.responseReceivedExtraInfo",
                                    resp_extra.clone(),
                                );
                            }
                            sent_resp_extra_hops = i + 1;
                        }
                    }

                    // 2. Emit current hop `cur_hop_idx`'s `Network.requestWillBeSent` (and ExtraInfo at Response stage).
                    if sent_req_hops < cur_hop_idx + 1 {
                        let redirect_resp = build_redirect_resp(cur_hop_idx);
                        let mut will_be_sent = json!({
                            "requestId": network_id,
                            "loaderId": loader,
                            "documentURL": document_url,
                            "request": paused["request"].clone(),
                            "timestamp": now,
                            "wallTime": now,
                            "initiator": initiator,
                            "redirectHasExtraInfo": redirect_resp.is_some(),
                            "type": resource_type,
                            "hasUserGesture": false,
                        });
                        if !to_worker {
                            will_be_sent["frameId"] = json!(target);
                        }
                        if let Some(rr) = redirect_resp {
                            will_be_sent["redirectResponse"] = rr;
                        }
                        if let Some(req) = will_be_sent["request"].as_object_mut() {
                            req.insert("initialPriority".to_string(), json!("High"));
                            req.insert(
                                "referrerPolicy".to_string(),
                                json!("strict-origin-when-cross-origin"),
                            );
                            req.insert("mixedContentType".to_string(), json!("none"));
                        }
                        for (client, level) in &net_sessions {
                            deliver(
                                &hub,
                                &mut out,
                                0,
                                (*client, level.clone()),
                                "Network.requestWillBeSent",
                                will_be_sent.clone(),
                            );
                        }
                        sent_req_hops = cur_hop_idx + 1;
                    }

                    if is_response_stage && !extra_net_sessions.is_empty() {
                        let mut cur_hdrs = request.headers.clone();
                        merge_extra(&mut cur_hdrs);
                        if sent_req_extra_hops < cur_hop_idx + 1 {
                            let page = &hub.pages[&target];
                            let req_extra = json!({
                                "requestId": network_id,
                                "associatedCookies": super::network_events::associated_cookies_json(&hub, page, &request.url),
                                "headers": super::network_events::extra_request_headers(&request.url, &cur_hdrs, true),
                            });
                            for (client, level) in &extra_net_sessions {
                                deliver(
                                    &hub,
                                    &mut out,
                                    0,
                                    (*client, level.clone()),
                                    "Network.requestWillBeSentExtraInfo",
                                    req_extra.clone(),
                                );
                            }
                            sent_req_extra_hops = cur_hop_idx + 1;
                        }
                        if sent_resp_extra_hops < cur_hop_idx + 1 {
                            let resp_headers = request
                                .response_headers
                                .as_ref()
                                .map(super::network_events::headers)
                                .unwrap_or_else(|| json!({}));
                            let resp_extra = json!({
                                "requestId": network_id,
                                "blockedCookies": [],
                                "headers": resp_headers,
                                "statusCode": request.response_status.unwrap_or(200),
                                "resourceIPAddressSpace": "Local",
                            });
                            for (client, level) in &extra_net_sessions {
                                deliver(
                                    &hub,
                                    &mut out,
                                    0,
                                    (*client, level.clone()),
                                    "Network.responseReceivedExtraInfo",
                                    resp_extra.clone(),
                                );
                            }
                            sent_resp_extra_hops = cur_hop_idx + 1;
                        }
                    }

                    {
                        let page = hub.pages.get_mut(&target).expect("checked above");
                        page.announced_req_hops
                            .insert(network_id.clone(), sent_req_hops);
                        page.announced_req_extra_hops
                            .insert(network_id.clone(), sent_req_extra_hops);
                        page.announced_resp_extra_hops
                            .insert(network_id.clone(), sent_resp_extra_hops);
                        if sent_req_extra_hops > 0 {
                            page.request_extra_announced.insert(network_id.clone());
                        }
                        if sent_resp_extra_hops > cur_hop_idx {
                            page.response_extra_announced.insert(network_id.clone());
                        }
                    }

                    let fetch_sessions: Vec<(u64, Option<String>)> = hub
                        .sessions
                        .values()
                        .filter(|slot| slot.on(&target) && slot.fetch_on)
                        .map(|slot| (slot.client, hub.level(Some(&slot.id))))
                        .collect();
                    for (client, level) in fetch_sessions {
                        deliver(
                            &hub,
                            &mut out,
                            0,
                            (client, level),
                            "Fetch.requestPaused",
                            paused.clone(),
                        );
                    }
                } else {
                    // No row id to pair with (transport-level pauses do not
                    // pre-mint one): the pause goes out bare and clients that
                    // require correlation auto-continue it — unrouted but
                    // never stuck.
                    let sessions: Vec<(u64, Option<String>)> = hub
                        .sessions
                        .values()
                        .filter(|slot| slot.on(&target) && slot.fetch_on)
                        .map(|slot| (slot.client, hub.level(Some(&slot.id))))
                        .collect();
                    for (client, level) in sessions {
                        deliver(
                            &hub,
                            &mut out,
                            0,
                            (client, level),
                            "Fetch.requestPaused",
                            paused.clone(),
                        );
                    }
                }
            }
            {
                const MAX_PENDING_FETCH: usize = 1024;
                let mut pmap = pending.lock().await;
                if pmap.len() >= MAX_PENDING_FETCH {
                    let _ = request.resolver.send(InterceptResolution::Continue {
                        url: None,
                        method: None,
                        headers: None,
                        body: None,
                    });
                    continue;
                }
                pmap.insert(request_id.clone(), request);
            }
            for (outbox, frame) in out.spill {
                let _ = outbox.send(frame);
            }
        }
    });
}

/// `Fetch.enable`'s `patterns` field: an array of
/// `{urlPattern, requestStage?, resourceType?}` objects. Every declared
/// field is kind-checked; entries that are not objects or lack a string
/// `urlPattern` are `-32602`, as Chrome reads them.
fn patterns(params: &Value) -> Result<Vec<FetchPattern>, Failure> {
    let default_all = || {
        vec![FetchPattern {
            url_pattern: "*".to_string(),
            request_stage: "Request".to_string(),
            resource_type: None,
        }]
    };
    if params.is_null() {
        return Ok(default_all());
    }
    if !params.is_object() {
        return Err(super::params::invalid_params());
    }
    let Some(value) = params.get("patterns") else {
        return Ok(default_all());
    };
    let Some(items) = value.as_array() else {
        return Err(super::params::invalid_params());
    };
    const MAX_FETCH_PATTERNS: usize = 256;
    if items.len() > MAX_FETCH_PATTERNS {
        return Err(super::params::invalid_params());
    }
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(super::params::invalid_params());
        };
        let url_pattern = match obj.get("urlPattern") {
            None => "*".to_string(),
            Some(v) => v
                .as_str()
                .ok_or_else(super::params::invalid_params)?
                .to_string(),
        };
        let request_stage = obj
            .get("requestStage")
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(super::params::invalid_params)
            })
            .transpose()?
            .unwrap_or_else(|| "Request".to_string());
        let resource_type = match obj.get("resourceType") {
            None => None,
            Some(rt) => Some(
                rt.as_str()
                    .ok_or_else(super::params::invalid_params)?
                    .to_string(),
            ),
        };
        out.push(FetchPattern {
            url_pattern,
            request_stage,
            resource_type,
        });
    }
    Ok(out)
}

/// A `{name, value}` header list — `Fetch.continueRequest.headers` and
/// `Fetch.fulfillRequest.responseHeaders` share the shape. `None` when the
/// field was left out; entries of another kind are `-32602`.
fn header_entries(params: &Value) -> Result<Option<HashMap<String, String>>, Failure> {
    let Some(value) = params
        .get("headers")
        .or_else(|| params.get("responseHeaders"))
    else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(super::params::invalid_params());
    };
    const MAX_FETCH_HEADERS: usize = 256;
    if items.len() > MAX_FETCH_HEADERS {
        return Err(super::params::invalid_params());
    }
    let mut map = HashMap::new();
    for item in items {
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(super::params::invalid_params)?;
        let val = item
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(super::params::invalid_params)?;
        super::emulation::check_header(name, val)?;
        map.insert(name.to_string(), val.to_string());
    }
    Ok(Some(map))
}

/// Abort any pending paused Document requests on `target_id` (used by
/// `Page.stopLoading` and same-target navigation supersession so an earlier
/// intercepted `Page.navigate` settles with `net::ERR_ABORTED`).
pub(super) async fn abort_pending_document_requests(hub: &SharedHub, target_id: &str) {
    let pending = {
        let guard = hub.lock().await;
        guard
            .pages
            .get(target_id)
            .and_then(|p| p.fetch.as_ref())
            .map(|slot| slot.pending.clone())
    };
    let Some(pending) = pending else {
        return;
    };
    let aborted: Vec<InterceptedRequest> = {
        let mut map = pending.lock().await;
        let doc_keys: Vec<String> = map
            .iter()
            .filter(|(_, req)| req.resource_type.eq_ignore_ascii_case("Document"))
            .map(|(k, _)| k.clone())
            .collect();
        doc_keys
            .into_iter()
            .filter_map(|k| map.remove(&k))
            .collect()
    };
    for req in aborted {
        let _ = req.resolver.send(InterceptResolution::Fail {
            reason: "Aborted".to_string(),
        });
    }
}

/// Abort every pending paused request (Document and subresources alike) on
/// `target_id` — used by `Page.stopLoading` so paused subresources fail with
/// `net::ERR_ABORTED` (`canceled: true`) and their interception IDs retire.
pub(super) async fn abort_all_pending_requests(hub: &SharedHub, target_id: &str) {
    let pending = {
        let guard = hub.lock().await;
        guard
            .pages
            .get(target_id)
            .and_then(|p| p.fetch.as_ref())
            .map(|slot| slot.pending.clone())
    };
    let Some(pending) = pending else {
        return;
    };
    let aborted: Vec<InterceptedRequest> = {
        let mut map = pending.lock().await;
        map.drain().map(|(_, req)| req).collect()
    };
    for req in aborted {
        let _ = req.resolver.send(InterceptResolution::Fail {
            reason: "Aborted".to_string(),
        });
    }
}

pub(super) async fn abort_pending_document_requests_for_session(
    hub: &SharedHub,
    client: u64,
    session: Option<&str>,
) {
    let Some(sid) = session else {
        return;
    };
    let target_id = {
        let guard = hub.lock().await;
        guard
            .sessions
            .get(sid)
            .filter(|slot| slot.client == client)
            .and_then(|slot| match &slot.attached {
                super::Attached::Page(tid) => Some(tid.clone()),
                _ => None,
            })
    };
    if let Some(tid) = target_id {
        abort_pending_document_requests(hub, &tid).await;
    }
}

/// The base64 `postData` / `body` field, decoded. `None` when absent.
fn post_data(params: &Value) -> Result<Option<Vec<u8>>, Failure> {
    let field = if params.get("postData").is_some() {
        "postData"
    } else {
        "body"
    };
    let Some(value) = params.get(field) else {
        return Ok(None);
    };
    let Some(text) = value.as_str() else {
        return Err(super::params::invalid_params());
    };
    const MAX_FETCH_POST_DATA_BYTES: usize = 16 * 1024 * 1024;
    if text.len() > (MAX_FETCH_POST_DATA_BYTES / 3 + 2) * 4 {
        return Err(super::params::invalid_params());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| super::params::invalid_params())?;
    if decoded.len() > MAX_FETCH_POST_DATA_BYTES {
        return Err(super::params::invalid_params());
    }
    Ok(Some(decoded))
}
