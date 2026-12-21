//! How the bridge reads a frame off the socket: the way Chrome reads it
//! (Chrome 158, measured with raw-CDP probes). A frame that is not JSON is
//! `-32700`, one that is no object is `-32600` `Message must be an object`.
//! Then its keys are checked in the order they were written, and the first
//! that is wrong answers; the rest are not looked at:
//!
//! | Key | What is wrong with it | Answer (`-32600`) |
//! |---|---|---|
//! | `id` | not a whole number that fits an `int32_t` | `Message must have integer 'id' property` |
//! | `sessionId` | not a string | `Message may have string 'sessionId' property` |
//! | `method` | not a string | `Message must have string 'method' property` |
//! | `params` | none of object, array, `null` | `Message may have object 'params' property` |
//! | any other | there | `Message has property other than 'id', 'method', 'sessionId', 'params'` |
//!
//! The answer carries the `id` when the walk had already read it: a wrong
//! key written before the `id` sends the answer back without one, and so
//! does a wrong `id`. An empty `method` passes the walk and is named once
//! every key was found right; an empty `sessionId` names the root level, as
//! none does.
//!
//! After the walk a frame with no `id` at all is answered `Message must
//! have integer 'id' property`, without one. It is not a notification here,
//! as it is not in Chrome: it is answered. An `id` comes back spelled as a
//! whole number (`2.0` as `2`).
//!
//! A frame that is not JSON is answered in this bridge's own words.
//! Chrome's are its parser's (`JSON: invalid token at position 0` and the
//! like), and no client reads them. Chrome's parser also refuses a key
//! written twice (`-32700`); this one keeps the last and answers the frame.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use serde::de::{Deserializer as _, MapAccess};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Semaphore};

use super::{params, Out, SharedHub};

const MAX_IMMEDIATE_DISPATCHES: usize = 64;
const LANE_QUEUE_CAPACITY: usize = 1024;

/// Per-socket command scheduler: preserves strict FIFO arrival order per
/// `sessionId` (so pipelined `mouseMoved -> mousePressed -> mouseReleased` and
/// `keyDown -> char -> keyUp` sequences never reorder across Tokio worker
/// threads), while fast-laning pause-resolution and close commands so an
/// in-flight `Fetch.requestPaused` or `Page.javascriptDialogOpening` never
/// deadlocks.
pub(super) struct SocketDispatcher {
    lanes: HashMap<Option<String>, mpsc::Sender<(String, bool)>>,
    io_lanes: HashMap<Option<String>, mpsc::Sender<String>>,
    immediate_sem: Arc<Semaphore>,
}

impl Default for SocketDispatcher {
    fn default() -> Self {
        Self {
            lanes: HashMap::new(),
            io_lanes: HashMap::new(),
            immediate_sem: Arc::new(Semaphore::new(MAX_IMMEDIATE_DISPATCHES)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DispatchLane {
    Main,
    Io,
    Immediate,
}

impl SocketDispatcher {
    pub(super) fn submit(
        &mut self,
        hub: SharedHub,
        client: u64,
        home: Option<String>,
        results_tx: mpsc::Sender<Out>,
        text: String,
    ) {
        let (lane, kind, spawn_inline, is_nav_supersede) = routing_hint(&text);
        if is_nav_supersede {
            let h = hub.clone();
            let s = lane.clone().or_else(|| home.clone());
            tokio::spawn(async move {
                super::fetch::abort_pending_document_requests_for_session(&h, client, s.as_deref())
                    .await;
            });
        }
        if kind == DispatchLane::Immediate {
            let sem = self.immediate_sem.clone();
            tokio::spawn(async move {
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return,
                };
                let out = super::dispatch(hub, client, home.as_deref(), &text).await;
                let _ = results_tx.send(out).await;
            });
            return;
        }
        if kind == DispatchLane::Io {
            self.io_lanes.retain(|_, tx| !tx.is_closed());
            const MAX_IO_LANES_PER_SOCKET: usize = 512;
            if !self.io_lanes.contains_key(&lane) && self.io_lanes.len() >= MAX_IO_LANES_PER_SOCKET
            {
                let _ = results_tx.try_send(lane_overflow_error(&text));
                return;
            }
            let lane_key = lane.clone();
            let results_tx_lane = results_tx.clone();
            let tx = self.io_lanes.entry(lane).or_insert_with(|| {
                let (tx, mut rx) = mpsc::channel::<String>(LANE_QUEUE_CAPACITY);
                tokio::spawn(async move {
                    loop {
                        let frame = match tokio::time::timeout(
                            std::time::Duration::from_secs(15),
                            rx.recv(),
                        )
                        .await
                        {
                            Ok(Some(item)) => item,
                            Ok(None) => break,
                            Err(_) => {
                                if let Some(sid) = lane_key.as_deref() {
                                    if !hub.lock().await.sessions.contains_key(sid) {
                                        break;
                                    }
                                }
                                continue;
                            }
                        };
                        let out =
                            super::dispatch(hub.clone(), client, home.as_deref(), &frame).await;
                        if results_tx_lane.send(out).await.is_err() {
                            break;
                        }
                    }
                });
                tx
            });
            if let Err(mpsc::error::TrySendError::Full(dropped)) = tx.try_send(text) {
                let _ = results_tx.try_send(lane_overflow_error(&dropped));
            }
            return;
        }
        self.lanes.retain(|_, tx| !tx.is_closed());
        const MAX_LANES_PER_SOCKET: usize = 512;
        if !self.lanes.contains_key(&lane) && self.lanes.len() >= MAX_LANES_PER_SOCKET {
            // Reject overflow instead of spawning unbounded per-frame tasks when
            // a hostile client floods distinct sessionIds.
            let _ = results_tx.try_send(lane_overflow_error(&text));
            return;
        }
        let lane_key = lane.clone();
        let results_tx_lane = results_tx.clone();
        let tx = self.lanes.entry(lane).or_insert_with(|| {
            let (tx, mut rx) = mpsc::channel::<(String, bool)>(LANE_QUEUE_CAPACITY);
            tokio::spawn(async move {
                loop {
                    let next =
                        match tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
                            .await
                        {
                            Ok(Some(item)) => item,
                            Ok(None) => break,
                            Err(_) => {
                                if let Some(sid) = lane_key.as_deref() {
                                    if !hub.lock().await.sessions.contains_key(sid) {
                                        break;
                                    }
                                }
                                continue;
                            }
                        };
                    let (frame, inline) = next;
                    if inline {
                        let h = hub.clone();
                        let h_home = home.clone();
                        let rtx = results_tx_lane.clone();
                        let (enq_tx, enq_rx) = tokio::sync::oneshot::channel();
                        tokio::spawn(crate::session::pause_eval::ENQUEUED_SIGNAL.scope(
                            std::sync::Mutex::new(Some(enq_tx)),
                            async move {
                                let out =
                                    super::dispatch(h, client, h_home.as_deref(), &frame).await;
                                let _ = rtx.send(out).await;
                            },
                        ));
                        let _ = enq_rx.await;
                    } else {
                        let session_lookup = lane_key.as_deref().or(home.as_deref());
                        let pause_notify = if let Some(sid) = session_lookup {
                            let guard = hub.lock().await;
                            super::page_of(&guard, sid)
                                .ok()
                                .map(|p| p.paused_notify.clone())
                        } else {
                            None
                        };
                        if let Some(notify) = pause_notify {
                            let h = hub.clone();
                            let h_home = home.clone();
                            let mut fut = Box::pin(async move {
                                super::dispatch(h, client, h_home.as_deref(), &frame).await
                            });
                            let paused_sig = notify.notified();
                            tokio::pin!(paused_sig);
                            tokio::select! {
                                biased;
                                out = &mut fut => {
                                    if results_tx_lane.send(out).await.is_err() {
                                        break;
                                    }
                                }
                                () = &mut paused_sig => {
                                    let rtx = results_tx_lane.clone();
                                    tokio::spawn(async move {
                                        let out = fut.await;
                                        let _ = rtx.send(out).await;
                                    });
                                }
                            }
                        } else {
                            let out =
                                super::dispatch(hub.clone(), client, home.as_deref(), &frame).await;
                            if results_tx_lane.send(out).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            tx
        });
        if let Err(mpsc::error::TrySendError::Full((dropped, _))) =
            tx.try_send((text, spawn_inline))
        {
            let _ = results_tx.try_send(lane_overflow_error(&dropped));
        }
    }
}

fn lane_overflow_error(text: &str) -> Out {
    let parsed = serde_json::from_str::<Value>(text).ok();
    let id = parsed
        .as_ref()
        .and_then(|v| v.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let session = parsed
        .as_ref()
        .and_then(|v| v.get("sessionId"))
        .and_then(Value::as_str);
    Out::from_frames(vec![fail(
        &id,
        session,
        -32000,
        "Too many concurrent CDP session lanes",
    )])
}

fn routing_hint(text: &str) -> (Option<String>, DispatchLane, bool, bool) {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return (None, DispatchLane::Main, false, false);
    };
    let session = val
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let method = val.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("Tracing.") {
        return (
            Some("__tracing__".to_string()),
            DispatchLane::Main,
            false,
            false,
        );
    }
    let spawn_inline = method == "Runtime.awaitPromise"
        || (matches!(method, "Runtime.evaluate" | "Runtime.callFunctionOn")
            && val
                .get("params")
                .and_then(|p| p.get("awaitPromise"))
                .and_then(Value::as_bool)
                == Some(true));
    let is_nav_supersede = matches!(method, "Page.navigate" | "Page.reload");
    let immediate = matches!(
        method,
        "Fetch.continueRequest"
            | "Fetch.continueResponse"
            | "Fetch.continueWithAuth"
            | "Fetch.getResponseBody"
            | "Fetch.takeResponseBodyAsStream"
            | "Fetch.fulfillRequest"
            | "Fetch.failRequest"
            | "Fetch.disable"
            | "IO.read"
            | "IO.close"
            | "Page.handleJavaScriptDialog"
            | "Page.close"
            | "Page.stopLoading"
            | "Page.crash"
            | "Target.closeTarget"
            | "Target.disposeBrowserContext"
            | "Target.detachFromTarget"
            | "Browser.close"
            | "Browser.cancelDownload"
    );
    let io_lane = method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || matches!(
            method,
            "Runtime.setAsyncCallStackDepth"
                | "Runtime.terminateExecution"
                | "Performance.getMetrics"
                | "Emulation.setScriptExecutionDisabled"
        );
    let kind = if immediate {
        DispatchLane::Immediate
    } else if io_lane {
        DispatchLane::Io
    } else {
        DispatchLane::Main
    };
    (session, kind, spawn_inline, is_nav_supersede)
}

/// A frame as read.
pub(super) struct Frame {
    pub(super) id: Value,
    pub(super) session: Option<String>,
    pub(super) method: String,
    /// `{}` when left out. A `null` or an array is passed on: a command
    /// that reads a parameter refuses it, one that reads none takes it.
    pub(super) params: Value,
}

const INVALID_REQUEST: i64 = -32600;

pub(super) fn read(text: &str) -> Result<Frame, Out> {
    let refused = |id: Option<&Value>, message: &str| Out::from_frames(vec![refusal(id, message)]);
    let entries = entries(text).map_err(|message| match message {
        Some(message) => refused(None, message),
        None => not_json(),
    })?;
    let mut id = None;
    let mut session = None;
    let mut method = None;
    let mut params = None;
    for (key, value) in entries {
        match key.as_str() {
            "id" => match params::int32(&value) {
                Some(number) => id = Some(Value::from(number)),
                None => {
                    return Err(refused(None, "Message must have integer 'id' property"));
                }
            },
            "sessionId" => {
                let Value::String(named) = value else {
                    return Err(refused(
                        id.as_ref(),
                        "Message may have string 'sessionId' property",
                    ));
                };
                session = (!named.is_empty()).then_some(named);
            }
            "method" => {
                if !value.is_string() {
                    return Err(refused(
                        id.as_ref(),
                        "Message must have string 'method' property",
                    ));
                }
                method = Some(value);
            }
            "params" => match value {
                Value::Object(_) | Value::Array(_) | Value::Null => params = Some(value),
                _ => {
                    return Err(refused(
                        id.as_ref(),
                        "Message may have object 'params' property",
                    ));
                }
            },
            _ => {
                return Err(refused(
                    id.as_ref(),
                    "Message has property other than 'id', 'method', 'sessionId', 'params'",
                ));
            }
        }
    }
    let Some(id) = id else {
        return Err(refused(None, "Message must have integer 'id' property"));
    };
    let Some(method) = method.and_then(|method| match method.as_str() {
        // An empty one is as good as none.
        Some("") | None => None,
        named => named.map(str::to_string),
    }) else {
        return Err(refused(
            Some(&id),
            "Message must have string 'method' property",
        ));
    };
    Ok(Frame {
        id,
        session,
        method,
        params: params.unwrap_or_else(|| json!({})),
    })
}

fn not_json() -> Out {
    Out::from_frames(vec![
        json!({ "error": { "code": -32700, "message": "Message is not valid JSON" } }).to_string(),
    ])
}

/// A `-32600`, with the `id` when the frame had a usable one — and with no
/// `sessionId`, as Chrome's.
fn refusal(id: Option<&Value>, message: &str) -> String {
    match id {
        Some(id) => json!({
            "id": id,
            "error": { "code": INVALID_REQUEST, "message": message },
        })
        .to_string(),
        None => json!({ "error": { "code": INVALID_REQUEST, "message": message } }).to_string(),
    }
}

/// The keys and values of the frame, in the order they were written: that
/// is the order they are checked in. `Err(None)` for what is not JSON,
/// `Err(Some(message))` for what is no object.
fn entries(text: &str) -> Result<Vec<(String, Value)>, Option<&'static str>> {
    let mut parser = serde_json::Deserializer::from_str(text);
    let entries = parser
        .deserialize_any(Written(Vec::new()))
        .map_err(|error| match error.classify() {
            serde_json::error::Category::Data => Some("Message must be an object"),
            _ => None,
        })?;
    parser.end().map_err(|_| None)?;
    Ok(entries.0)
}

/// A JSON object as a list of its entries. [`serde_json::Map`] would sort
/// them, or keep the order only under a feature some other crate decides.
struct Written(Vec<(String, Value)>);

impl<'de> serde::de::Visitor<'de> for Written {
    type Value = Written;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Written, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(Written(entries))
    }
}

/// The session a frame names: the one it was written for, unless that is a
/// page websocket's root level, whose frames carry no `sessionId`.
fn framed(session: Option<&str>) -> Option<&str> {
    session.filter(|session| !session.starts_with(super::HOME_PREFIX))
}

pub(in crate::cdp) fn ok(id: &Value, session: Option<&str>, result: Value) -> String {
    let mut body = json!({ "id": id, "result": result });
    if let Some(session) = framed(session) {
        body["sessionId"] = json!(session);
    }
    body.to_string()
}

pub(in crate::cdp) fn fail(id: &Value, session: Option<&str>, code: i64, message: &str) -> String {
    let mut body = json!({
        "id": id,
        "error": { "code": code, "message": message }
    });
    if let Some(session) = framed(session) {
        body["sessionId"] = json!(session);
    }
    body.to_string()
}

pub(in crate::cdp) fn event(session: Option<&str>, method: &str, params: Value) -> String {
    let mut body = json!({ "method": method, "params": params });
    if let Some(session) = framed(session) {
        body["sessionId"] = json!(session);
    }
    body.to_string()
}

pub(in crate::cdp) fn session_msg(err: crate::session::SessionError) -> String {
    match err {
        crate::session::SessionError::NotFound(msg)
        | crate::session::SessionError::Expired(msg)
        | crate::session::SessionError::ThreadDied(msg)
        | crate::session::SessionError::Command(msg)
        | crate::session::SessionError::Eval(msg)
        | crate::session::SessionError::Dormant(msg) => msg,
    }
}
