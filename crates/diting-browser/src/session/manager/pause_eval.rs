//! Paused-V8 Inspector evaluation bypass and FIFO enqueue signaling for the
//! CDP command lane.
//!
//! When V8 is synchronously parked inside `run_message_loop_on_pause`, the
//! session actor thread is blocked pumping `InspectorCommand` messages rather
//! than its `SessionCommand` channel. Routing read/mutation `Eval` and
//! `EvalRemote` helpers through the live `V8InspectorSession` via
//! `Runtime.evaluate` lets `DOM.*`, `CSS.*`, `Accessibility.*`, and paused
//! page-mutation commands complete in-place without resuming the outer script.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use diting::diting_js::runtime::{EvalOutcome, ExceptionInfo, RemoteObjectInfo};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::super::commands::{InspectorHandle, SessionCommand};
use super::super::state::SessionError;

static PAUSE_EVAL_CALL_ID: AtomicI32 = AtomicI32::new(100_000);

type PauseEntry = (InspectorHandle, Arc<AtomicBool>);
static PAUSE_HANDLES: LazyLock<RwLock<HashMap<String, PauseEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

tokio::task_local! {
    /// Optional one-shot signal fired by [`super::send_command`] immediately
    /// after a command is enqueued onto the session actor's FIFO channel.
    /// Used by the CDP `SocketDispatcher` so `awaitPromise: true` evaluations
    /// hand off the lane only after their `SessionCommand` is strictly ordered
    /// ahead of any subsequent command.
    pub(crate) static ENQUEUED_SIGNAL: Mutex<Option<oneshot::Sender<()>>>;
}

pub(crate) fn notify_enqueued() {
    let _ = ENQUEUED_SIGNAL.try_with(|cell| {
        if let Ok(mut guard) = cell.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(());
            }
        }
    });
}

pub(crate) fn register_pause_handle(engine_session: &str, handle: InspectorHandle) {
    if let Ok(mut map) = PAUSE_HANDLES.write() {
        map.insert(
            engine_session.to_string(),
            (handle, Arc::new(AtomicBool::new(false))),
        );
    }
}

pub(crate) fn set_normal_paused(engine_session: &str, active: bool) {
    if let Ok(map) = PAUSE_HANDLES.read() {
        if let Some((_, normal)) = map.get(engine_session) {
            normal.store(active, Ordering::SeqCst);
        }
    }
}

pub(crate) fn clear_pause_handle(engine_session: &str) {
    let removed = PAUSE_HANDLES
        .write()
        .ok()
        .and_then(|mut map| map.remove(engine_session));
    if let Some(((tx, paused), normal)) = removed {
        normal.store(false, Ordering::SeqCst);
        if paused.load(Ordering::SeqCst) {
            for method in ["Debugger.disable", "Debugger.resume"] {
                let call_id = PAUSE_EVAL_CALL_ID.fetch_add(1, Ordering::Relaxed);
                let wire = json!({ "id": call_id, "method": method, "params": {} }).to_string();
                let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
                let _ = tx.send(diting::diting_js::InspectorCommand {
                    call_id,
                    message: wire,
                    reply: reply_tx,
                });
            }
        }
    }
}

fn active_pause_tx(
    engine_session: &str,
) -> Option<std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>> {
    let guard = PAUSE_HANDLES.read().ok()?;
    let ((tx, paused), normal) = guard.get(engine_session)?;
    if paused.load(Ordering::SeqCst) && normal.load(Ordering::SeqCst) {
        Some(tx.clone())
    } else {
        None
    }
}

fn dispatch_pause_eval_blocking(
    tx: &std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
    script: &str,
) -> Result<Value, String> {
    let call_id = PAUSE_EVAL_CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": script,
            "contextId": 1,
            "returnByValue": true,
            "silent": true,
        }
    })
    .to_string();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    tx.send(diting::diting_js::InspectorCommand {
        call_id,
        message: wire,
        reply: reply_tx,
    })
    .map_err(|_| "V8 Inspector pause channel closed".to_string())?;
    let raw = reply_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "V8 Inspector paused eval timeout".to_string())?;
    serde_json::from_str::<Value>(&raw).map_err(|e| format!("Invalid V8 Inspector JSON: {e}"))
}

fn outcome_from_inspector_eval(parsed: &Value) -> Result<EvalOutcome, String> {
    if let Some(err) = parsed.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("V8 Inspector error");
        return Err(msg.to_string());
    }
    let result = parsed.get("result").cloned().unwrap_or_else(|| json!({}));
    let remote = result.get("result").cloned().unwrap_or_else(|| json!({}));
    let js_type = remote
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_string();
    let subtype = remote
        .get("subtype")
        .and_then(Value::as_str)
        .map(str::to_string);
    let class_name = remote
        .get("className")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = remote
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let unserializable_value = remote
        .get("unserializableValue")
        .and_then(Value::as_str)
        .map(str::to_string);
    let value = if js_type == "undefined" {
        None
    } else if remote.get("value").is_some() {
        remote.get("value").cloned()
    } else if subtype.as_deref() == Some("null") {
        Some(Value::Null)
    } else {
        None
    };
    let exception = result.get("exceptionDetails").map(|ex| {
        let desc = ex
            .pointer("/exception/description")
            .and_then(Value::as_str)
            .or_else(|| ex.get("text").and_then(Value::as_str))
            .unwrap_or("Uncaught")
            .to_string();
        ExceptionInfo {
            in_promise: false,
            description: desc,
            frames: Vec::new(),
            is_error: true,
        }
    });
    Ok(EvalOutcome {
        info: RemoteObjectInfo {
            js_type,
            subtype,
            class_name,
            description,
            object_id: None,
            value,
            unserializable_value,
        },
        exception,
    })
}

/// If `session_id` is currently parked inside V8's pause message loop and
/// `cmd` is a synchronous `Eval` or `EvalRemote` (`await_promise == false`),
/// execute it directly through the pause channel and return `None`.
/// Otherwise return `Some(cmd)` so the caller sends it down the normal channel.
pub(crate) fn try_handle_paused(session_id: &str, cmd: SessionCommand) -> Option<SessionCommand> {
    let Some(tx) = active_pause_tx(session_id) else {
        return Some(cmd);
    };
    match cmd {
        SessionCommand::Eval { script, reply, .. } => {
            tokio::task::spawn_blocking(move || {
                let res = dispatch_pause_eval_blocking(&tx, &script).and_then(|parsed| {
                    let outcome = outcome_from_inspector_eval(&parsed)?;
                    if let Some(ex) = outcome.exception {
                        return Err(ex.description);
                    }
                    Ok(outcome.info.value.unwrap_or(Value::Null))
                });
                let _ = reply.send(res.map_err(SessionError::Eval));
            });
            None
        }
        SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: true,
            reply,
            ..
        } => {
            tokio::task::spawn_blocking(move || {
                let res = dispatch_pause_eval_blocking(&tx, &script)
                    .and_then(|parsed| outcome_from_inspector_eval(&parsed))
                    .map(|outcome| (outcome, None, Vec::new(), false));
                let _ = reply.send(res);
            });
            None
        }
        SessionCommand::CallOn { args, reply }
            if args.object_id.is_none() && args.by_value && !args.await_promise =>
        {
            let arg_lits: Vec<String> = args
                .arguments
                .iter()
                .map(|a| {
                    a.get("value")
                        .and_then(|v| serde_json::to_string(v).ok())
                        .unwrap_or_else(|| "undefined".to_string())
                })
                .collect();
            let script = format!(
                "({}).apply(globalThis, [{}])",
                args.declaration,
                arg_lits.join(",")
            );
            tokio::task::spawn_blocking(move || {
                let res = dispatch_pause_eval_blocking(&tx, &script)
                    .and_then(|parsed| outcome_from_inspector_eval(&parsed))
                    .map(|outcome| (outcome, None, Vec::new(), false));
                let _ = reply.send(res);
            });
            None
        }
        other => Some(other),
    }
}
