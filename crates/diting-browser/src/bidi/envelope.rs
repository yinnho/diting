//! W3C WebDriver BiDi JSON-RPC wire envelope, typed error codes, and
//! per-context FIFO command scheduler.
//!
//! Mirrors `cdp/envelope.rs`: commands targeting the same browsing context
//! preserve strict FIFO order on their own Tokio lane, while pause-resolving
//! and lifecycle commands (`network.continue*`, `network.provideResponse`,
//! `network.failRequest`, `browsingContext.handleUserPrompt`, `session.*`,
//! `browser.close`) run on an `Immediate` fast-lane so they can never deadlock
//! behind an in-flight navigation or evaluation.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use tokio::sync::{RwLock, Semaphore, mpsc};

use super::hub::BidiHub;

/// Maximum JS safe integer (`2^53 - 1`), the upper bound of W3C BiDi `js-uint`.
const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_IMMEDIATE_DISPATCHES: usize = 64;
const LANE_QUEUE_CAPACITY: usize = 1024;
const MAX_LANES_PER_SOCKET: usize = 512;

/// Structured W3C WebDriver BiDi protocol error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BidiError {
    pub error: &'static str,
    pub message: String,
}

impl BidiError {
    pub(crate) fn new(error: &'static str, msg: impl Into<String>) -> Self {
        Self {
            error,
            message: msg.into(),
        }
    }

    pub(crate) fn invalid_argument(msg: impl Into<String>) -> Self {
        Self::new("invalid argument", msg)
    }

    pub(crate) fn invalid_session_id(msg: impl Into<String>) -> Self {
        Self::new("invalid session id", msg)
    }

    pub(crate) fn no_such_frame(msg: impl Into<String>) -> Self {
        Self::new("no such frame", msg)
    }

    pub(crate) fn no_such_node(msg: impl Into<String>) -> Self {
        Self::new("no such node", msg)
    }

    pub(crate) fn no_such_handle(msg: impl Into<String>) -> Self {
        Self::new("no such handle", msg)
    }

    pub(crate) fn no_such_script(msg: impl Into<String>) -> Self {
        Self::new("no such script", msg)
    }

    pub(crate) fn no_such_intercept(msg: impl Into<String>) -> Self {
        Self::new("no such intercept", msg)
    }

    pub(crate) fn no_such_request(msg: impl Into<String>) -> Self {
        Self::new("no such request", msg)
    }

    pub(crate) fn no_such_user_context(msg: impl Into<String>) -> Self {
        Self::new("no such user context", msg)
    }

    pub(crate) fn no_such_alert(msg: impl Into<String>) -> Self {
        Self::new("no such alert", msg)
    }

    pub(crate) fn no_such_history_entry(msg: impl Into<String>) -> Self {
        Self::new("no such history entry", msg)
    }

    pub(crate) fn unsupported_operation(msg: impl Into<String>) -> Self {
        Self::new("unsupported operation", msg)
    }

    pub(crate) fn unknown_command(msg: impl Into<String>) -> Self {
        Self::new("unknown command", msg)
    }

    pub(crate) fn unknown_error(msg: impl Into<String>) -> Self {
        Self::new("unknown error", msg)
    }

    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    pub(crate) fn unable_to_capture_screen(msg: impl Into<String>) -> Self {
        Self::new("unable to capture screen", msg)
    }

    pub(crate) fn unable_to_set_cookie(msg: impl Into<String>) -> Self {
        Self::new("unable to set cookie", msg)
    }

    pub(crate) fn unable_to_set_file_input(msg: impl Into<String>) -> Self {
        Self::new("unable to set file input", msg)
    }

    #[allow(dead_code)] // Reserved W3C BiDi standard error constructor.
    pub(crate) fn unable_to_close_driver(msg: impl Into<String>) -> Self {
        Self::new("unable to close driver", msg)
    }

    pub(crate) fn session_not_created(msg: impl Into<String>) -> Self {
        Self::new("session not created", msg)
    }

    pub(crate) fn invalid_selector(msg: impl Into<String>) -> Self {
        Self::new("invalid selector", msg)
    }

    pub(crate) fn move_target_out_of_bounds(msg: impl Into<String>) -> Self {
        Self::new("move target out of bounds", msg)
    }

    pub(crate) fn from_session_err(err: crate::session::SessionError) -> Self {
        let msg = match err {
            crate::session::SessionError::NotFound(m)
            | crate::session::SessionError::Expired(m)
            | crate::session::SessionError::ThreadDied(m)
            | crate::session::SessionError::Command(m)
            | crate::session::SessionError::Eval(m)
            | crate::session::SessionError::Dormant(m) => m,
        };
        Self::unknown_error(msg)
    }
}

/// A parsed incoming W3C WebDriver BiDi command frame.
#[derive(Debug, Clone)]
pub(crate) struct BidiFrame {
    pub id: u64,
    pub method: String,
    pub params: Value,
}

/// Outbound frames produced by handling one command frame on a BiDi socket.
#[derive(Default, Debug)]
pub(crate) struct BidiOut {
    pub frames: Vec<String>,
    pub close_socket: bool,
}

impl BidiOut {
    pub(crate) fn from_frame(frame: String) -> Self {
        Self {
            frames: vec![frame],
            close_socket: false,
        }
    }

    pub(crate) fn closing(frame: String) -> Self {
        Self {
            frames: vec![frame],
            close_socket: true,
        }
    }
}

/// Serialize a W3C BiDi success response frame.
pub(crate) fn ok_frame(id: u64, result: Value) -> String {
    json!({
        "type": "success",
        "id": id,
        "result": result,
    })
    .to_string()
}

/// Serialize a W3C BiDi error response frame (`id` is `null` when absent/unparseable).
pub(crate) fn err_frame(id: Option<u64>, err: &BidiError) -> String {
    let id_val = match id {
        Some(n) => Value::from(n),
        None => Value::Null,
    };
    json!({
        "type": "error",
        "id": id_val,
        "error": err.error,
        "message": err.message,
    })
    .to_string()
}

/// Serialize a W3C BiDi event frame.
pub(crate) fn event_frame(method: &str, params: Value) -> String {
    json!({
        "type": "event",
        "method": method,
        "params": params,
    })
    .to_string()
}

fn parse_js_uint(val: &Value) -> Option<u64> {
    if let Some(n) = val.as_u64() {
        return (n <= MAX_SAFE_JS_UINT).then_some(n);
    }
    None
}

/// Parse an incoming text WebSocket frame as a W3C BiDi command.
/// Returns a pre-serialized W3C BiDi `type: "error"` JSON frame on failure.
pub(crate) fn parse_frame(text: &str) -> Result<BidiFrame, String> {
    let parsed: Value = serde_json::from_str(text).map_err(|_| {
        err_frame(
            None,
            &BidiError::invalid_argument("message is not valid JSON"),
        )
    })?;
    let Some(obj) = parsed.as_object() else {
        return Err(err_frame(
            None,
            &BidiError::invalid_argument("message must be a JSON object"),
        ));
    };
    let Some(id_val) = obj.get("id") else {
        return Err(err_frame(
            None,
            &BidiError::invalid_argument("missing integer 'id' property"),
        ));
    };
    let Some(id) = parse_js_uint(id_val) else {
        return Err(err_frame(
            None,
            &BidiError::invalid_argument("'id' must be a non-negative safe integer"),
        ));
    };
    let Some(method) = obj
        .get("method")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(err_frame(
            Some(id),
            &BidiError::invalid_argument("'method' must be a non-empty string"),
        ));
    };
    let params = match obj.get("params") {
        None => json!({}),
        Some(v) if v.is_object() => v.clone(),
        Some(_) => {
            return Err(err_frame(
                Some(id),
                &BidiError::invalid_argument("'params' must be a JSON object"),
            ));
        }
    };
    Ok(BidiFrame {
        id,
        method: method.to_string(),
        params,
    })
}

/// Scheduling lane classification for a BiDi command frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BidiDispatchLane {
    /// Serialized FIFO per browsing context (or session-global when no context).
    Context,
    /// Concurrent fast-lane so pause-resolvers and session control never stall
    /// behind an in-flight navigation or evaluation.
    Immediate,
}

/// Classify a raw JSON frame into `(lane_context_key, dispatch_lane)`.
pub(crate) fn routing_hint(text: &str) -> (Option<String>, BidiDispatchLane) {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return (None, BidiDispatchLane::Immediate);
    };
    let method = val.get("method").and_then(Value::as_str).unwrap_or("");
    let immediate = matches!(
        method,
        "session.status"
            | "session.subscribe"
            | "session.unsubscribe"
            | "session.end"
            | "network.continueRequest"
            | "network.continueResponse"
            | "network.provideResponse"
            | "network.failRequest"
            | "network.continueWithAuth"
            | "browsingContext.handleUserPrompt"
            | "browsingContext.close"
            | "browser.close"
    );
    if immediate {
        return (None, BidiDispatchLane::Immediate);
    }
    let ctx_key = val
        .get("params")
        .and_then(|p| {
            p.get("context")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    p.get("target")
                        .and_then(|t| t.get("context"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                })
        })
        .map(str::to_string);
    (ctx_key, BidiDispatchLane::Context)
}

struct LaneEntry {
    tx: mpsc::Sender<String>,
    in_nav: Arc<AtomicBool>,
}

struct NavFlagGuard(Option<Arc<AtomicBool>>);
impl Drop for NavFlagGuard {
    fn drop(&mut self) {
        if let Some(flag) = self.0.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

fn is_nav_command(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("method").and_then(Value::as_str).map(str::to_string))
        .is_some_and(|m| {
            matches!(
                m.as_str(),
                "browsingContext.navigate" | "browsingContext.reload"
            )
        })
}

/// Per-WebSocket BiDi command dispatcher: preserves FIFO order per browsing
/// context while fast-laning pause resolvers, session control commands, and
/// superseding navigations (so a second `navigate`/`reload` aborts an in-flight one).
pub(crate) struct BidiSocketDispatcher {
    lanes: HashMap<Option<String>, LaneEntry>,
    immediate_sem: Arc<Semaphore>,
}

impl Default for BidiSocketDispatcher {
    fn default() -> Self {
        Self {
            lanes: HashMap::new(),
            immediate_sem: Arc::new(Semaphore::new(MAX_IMMEDIATE_DISPATCHES)),
        }
    }
}

impl BidiSocketDispatcher {
    pub(crate) fn submit(
        &mut self,
        hub: BidiHub,
        client_id: u64,
        socket_sid: Arc<RwLock<Option<String>>>,
        outbox: mpsc::UnboundedSender<String>,
        results_tx: mpsc::Sender<BidiOut>,
        text: String,
    ) {
        let (lane, kind) = routing_hint(&text);
        let superseding_nav = kind == BidiDispatchLane::Context
            && is_nav_command(&text)
            && self
                .lanes
                .get(&lane)
                .is_some_and(|e| !e.tx.is_closed() && e.in_nav.load(Ordering::Acquire));
        if kind == BidiDispatchLane::Immediate || superseding_nav {
            let sem = self.immediate_sem.clone();
            tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return;
                };
                let out = super::dispatch(hub, client_id, socket_sid, outbox, &text).await;
                let _ = results_tx.send(out).await;
            });
            return;
        }
        self.lanes.retain(|_, entry| !entry.tx.is_closed());
        if !self.lanes.contains_key(&lane) && self.lanes.len() >= MAX_LANES_PER_SOCKET {
            let _ = results_tx.try_send(lane_overflow_error(&text));
            return;
        }
        let lane_key = lane.clone();
        let results_tx_lane = results_tx.clone();
        let entry = self.lanes.entry(lane).or_insert_with(|| {
            let (tx, mut rx) = mpsc::channel::<String>(LANE_QUEUE_CAPACITY);
            let in_nav = Arc::new(AtomicBool::new(false));
            let in_nav_worker = Arc::clone(&in_nav);
            tokio::spawn(async move {
                loop {
                    let frame =
                        match tokio::time::timeout(std::time::Duration::from_secs(15), rx.recv())
                            .await
                        {
                            Ok(Some(item)) => item,
                            Ok(None) => break,
                            Err(_) => {
                                if let Some(ctx_id) = lane_key.as_deref() {
                                    let cur_sid = socket_sid.read().await.clone();
                                    let alive = if let Some(sid) = cur_sid {
                                        let g = hub.lock().await;
                                        g.sessions
                                            .get(&sid)
                                            .is_some_and(|s| s.contexts.contains_key(ctx_id))
                                    } else {
                                        false
                                    };
                                    if !alive {
                                        break;
                                    }
                                }
                                continue;
                            }
                        };
                    let _nav_guard = if is_nav_command(&frame) {
                        in_nav_worker.store(true, Ordering::Release);
                        NavFlagGuard(Some(Arc::clone(&in_nav_worker)))
                    } else {
                        NavFlagGuard(None)
                    };
                    let out = super::dispatch(
                        hub.clone(),
                        client_id,
                        socket_sid.clone(),
                        outbox.clone(),
                        &frame,
                    )
                    .await;
                    drop(_nav_guard);
                    if results_tx_lane.send(out).await.is_err() {
                        break;
                    }
                }
            });
            LaneEntry { tx, in_nav }
        });
        if let Err(mpsc::error::TrySendError::Full(dropped)) = entry.tx.try_send(text) {
            let _ = results_tx.try_send(lane_overflow_error(&dropped));
        }
    }
}

fn lane_overflow_error(text: &str) -> BidiOut {
    let id = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("id").and_then(parse_js_uint));
    BidiOut::from_frame(err_frame(
        id,
        &BidiError::unknown_error("too many concurrent WebDriver BiDi command lanes"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_frame_valid_and_invalid_cases() {
        let f = parse_frame(r#"{"id":1,"method":"session.status","params":{}}"#).unwrap();
        assert_eq!(f.id, 1);
        assert_eq!(f.method, "session.status");
        assert!(f.params.is_object());

        // Missing params defaults to empty object.
        let f2 = parse_frame(r#"{"id":0,"method":"session.status"}"#).unwrap();
        assert_eq!(f2.id, 0);
        assert_eq!(f2.params, json!({}));

        // Bad JSON -> id: null, invalid argument.
        let err_json: Value = serde_json::from_str(&parse_frame("not json").unwrap_err()).unwrap();
        assert_eq!(err_json["type"], "error");
        assert_eq!(err_json["id"], Value::Null);
        assert_eq!(err_json["error"], "invalid argument");

        // Negative id -> invalid argument, id: null.
        let err_neg: Value = serde_json::from_str(
            &parse_frame(r#"{"id":-1,"method":"session.status"}"#).unwrap_err(),
        )
        .unwrap();
        assert_eq!(err_neg["error"], "invalid argument");
        assert_eq!(err_neg["id"], Value::Null);

        // Non-object params -> invalid argument, carries id.
        let err_p: Value = serde_json::from_str(
            &parse_frame(r#"{"id":7,"method":"session.status","params":[1,2]}"#).unwrap_err(),
        )
        .unwrap();
        assert_eq!(err_p["id"], 7);
        assert_eq!(err_p["error"], "invalid argument");
    }

    #[test]
    fn routing_hint_fast_lanes_pause_resolvers_and_routes_contexts() {
        assert_eq!(
            routing_hint(
                r#"{"id":1,"method":"network.continueRequest","params":{"request":"r1"}}"#
            ),
            (None, BidiDispatchLane::Immediate)
        );
        assert_eq!(
            routing_hint(
                r#"{"id":2,"method":"browsingContext.handleUserPrompt","params":{"context":"c1","accept":true}}"#
            ),
            (None, BidiDispatchLane::Immediate)
        );
        assert_eq!(
            routing_hint(r#"{"id":5,"method":"browsingContext.close","params":{"context":"c1"}}"#),
            (None, BidiDispatchLane::Immediate)
        );
        assert_eq!(
            routing_hint(
                r#"{"id":3,"method":"browsingContext.navigate","params":{"context":"c1","url":"https://example.com"}}"#
            ),
            (Some("c1".into()), BidiDispatchLane::Context)
        );
        assert_eq!(
            routing_hint(
                r#"{"id":4,"method":"script.evaluate","params":{"target":{"context":"c2"},"expression":"1+1"}}"#
            ),
            (Some("c2".into()), BidiDispatchLane::Context)
        );
    }
}
