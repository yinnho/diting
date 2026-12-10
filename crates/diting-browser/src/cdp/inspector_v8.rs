//! Native V8 Inspector CDP bridge (`Debugger.*`, `Profiler.*`,
//! `Runtime.setAsyncCallStackDepth`).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::{ok, page_of, session_msg, to_sessions, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

static CALL_ID: AtomicI32 = AtomicI32::new(1);

pub(super) fn is_handled(method: &str) -> bool {
    method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || method == "Runtime.setAsyncCallStackDepth"
}

/// Ensure the page's live V8 isolate has an attached `V8Inspector` and a
/// notification forwarder task streaming `Debugger.*`/`Profiler.*` events.
async fn ensure_attached_target(
    hub: &SharedHub,
    target_id: &str,
) -> Result<
    (
        String,
        std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
        Arc<std::sync::atomic::AtomicBool>,
    ),
    Failure,
> {
    let (engine, existing) = {
        let guard = hub.lock().await;
        let page = guard
            .pages
            .get(target_id)
            .ok_or_else(|| Failure::from(format!("no such target {target_id}")))?;
        (page.engine_session.clone(), page.v8_inspector.clone())
    };
    if let Some((tx, paused)) = existing {
        return Ok((engine, tx, paused));
    }
    let (notif_tx, mut notif_rx) = mpsc::unbounded_channel::<String>();
    let sink: diting::diting_js::NotificationSink = Arc::new(move |msg| {
        let _ = notif_tx.send(msg);
    });
    let (pause_tx, paused) = send_command(&engine, |reply| SessionCommand::AttachInspector {
        sink,
        reply,
    })
    .await
    .map_err(|err| Failure::from(session_msg(err)))?;
    {
        let mut guard = hub.lock().await;
        if let Some(page) = guard.pages.get_mut(target_id) {
            page.v8_inspector = Some((pause_tx.clone(), paused.clone()));
        }
    }
    let hub_clone = hub.clone();
    let tid = target_id.to_string();
    tokio::spawn(async move {
        while let Some(raw) = notif_rx.recv().await {
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(method) = parsed.get("method").and_then(Value::as_str) else {
                continue;
            };
            let params = parsed.get("params").cloned().unwrap_or_else(|| json!({}));
            let mut out = Out::default();
            {
                let guard = hub_clone.lock().await;
                if !guard.pages.contains_key(&tid) {
                    break;
                }
                to_sessions(
                    &guard,
                    &mut out,
                    0,
                    &tid,
                    |slot| {
                        if method.starts_with("Debugger.") {
                            slot.debugger_on
                        } else if method.starts_with("Profiler.") {
                            slot.profiler_on
                        } else {
                            false
                        }
                    },
                    method,
                    || params.clone(),
                );
            }
            for (outbox, frame) in out.spill {
                let _ = outbox.send(frame);
            }
        }
    });
    Ok((engine, pause_tx, paused))
}

async fn ensure_attached(
    hub: &SharedHub,
    session: &str,
) -> Result<
    (
        String,
        std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
        Arc<std::sync::atomic::AtomicBool>,
    ),
    Failure,
> {
    let target_id = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.target_id.clone()
    };
    ensure_attached_target(hub, &target_id).await
}

/// Internal helper for `Tracing` CPU profiling to drive V8's `Profiler.*` on a
/// page target without requiring a client session to have enabled `Profiler`.
pub(super) async fn call_target_raw(
    hub: &SharedHub,
    target_id: &str,
    method: &str,
    params: Value,
) -> Option<Value> {
    let (engine, pause_tx, paused) = ensure_attached_target(hub, target_id).await.ok()?;
    let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": method,
        "params": params,
    })
    .to_string();
    let raw_reply = if paused.load(Ordering::SeqCst) {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        pause_tx
            .send(diting::diting_js::InspectorCommand {
                call_id,
                message: wire,
                reply: reply_tx,
            })
            .ok()?;
        tokio::task::spawn_blocking(move || reply_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .ok()?
            .ok()?
    } else {
        send_command(&engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: wire,
            reply,
        })
        .await
        .ok()?
    };
    let parsed: Value = serde_json::from_str(&raw_reply).ok()?;
    if parsed.get("error").is_some() {
        return None;
    }
    Some(parsed.get("result").cloned().unwrap_or_else(|| json!({})))
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // Track per-session domain enablement BEFORE dispatching so synchronous
    // notifications emitted during `Debugger.enable` (e.g. `Debugger.scriptParsed`)
    // are delivered to this session.
    {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            match method {
                "Debugger.enable" => slot.debugger_on = true,
                "Debugger.disable" => slot.debugger_on = false,
                "Profiler.enable" => slot.profiler_on = true,
                "Profiler.disable" => slot.profiler_on = false,
                _ => {}
            }
        }
    }

    let (engine, pause_tx, paused) = ensure_attached(&hub, session).await?;
    let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": method,
        "params": params,
    })
    .to_string();

    let raw_reply = if paused.load(Ordering::SeqCst) {
        // V8 is synchronously parked inside `run_message_loop_on_pause` on the
        // session actor thread — deliver directly through the pause channel!
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        pause_tx
            .send(diting::diting_js::InspectorCommand {
                call_id,
                message: wire,
                reply: reply_tx,
            })
            .map_err(|_| Failure::from("V8 Inspector pause channel closed"))?;
        tokio::task::spawn_blocking(move || reply_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .map_err(|_| Failure::from("V8 Inspector pause wait failed"))?
            .map_err(|_| Failure::from("V8 Inspector paused response timeout"))?
    } else {
        send_command(&engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: wire,
            reply,
        })
        .await
        .map_err(|err| Failure::from(session_msg(err)))?
    };

    let parsed: Value = serde_json::from_str(&raw_reply)
        .map_err(|err| Failure::Internal(format!("Invalid V8 Inspector JSON: {err}")))?;
    if let Some(err) = parsed.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("V8 Inspector error")
            .to_string();
        return Err(match code {
            -32601 => Failure::NotFound(msg),
            -32602 => Failure::Invalid(msg),
            _ => Failure::Refused(msg),
        });
    }
    let result = parsed.get("result").cloned().unwrap_or_else(|| json!({}));
    Ok(Out::from_frames(vec![ok(id, Some(session), result)]))
}
