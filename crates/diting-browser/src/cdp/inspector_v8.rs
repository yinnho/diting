//! Native V8 Inspector CDP bridge (`Debugger.*`, `Profiler.*`,
//! `Runtime.setAsyncCallStackDepth`) and `Tracing.*` (`Tracing.start`/`end`).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::params::optional_string;
use super::{ack, ok, page_of, page_of_mut, session_msg, to_sessions, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

static CALL_ID: AtomicI32 = AtomicI32::new(1);

pub(super) fn is_handled(method: &str) -> bool {
    method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || method.starts_with("Tracing.")
        || method == "Runtime.setAsyncCallStackDepth"
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

/// Ensure the page's live V8 isolate has an attached `V8Inspector` and a
/// notification forwarder task streaming `Debugger.*`/`Profiler.*` events.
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
    let (engine, target_id, existing) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (
            page.engine_session.clone(),
            page.target_id.clone(),
            page.v8_inspector.clone(),
        )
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
        if let Ok(page) = page_of_mut(&mut guard, session) {
            page.v8_inspector = Some((pause_tx.clone(), paused.clone()));
        }
    }
    let hub_clone = hub.clone();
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
                if !guard.pages.contains_key(&target_id) {
                    break;
                }
                to_sessions(
                    &guard,
                    &mut out,
                    0,
                    &target_id,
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

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    if method.starts_with("Tracing.") {
        return handle_tracing(hub, id, session, method, params).await;
    }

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

async fn handle_tracing(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let on = Some(session);
    match method {
        "Tracing.start" => {
            let transfer_mode = optional_string(params, "transferMode")?
                .unwrap_or("ReportEvents")
                .to_string();
            let mut guard = hub.lock().await;
            let page = page_of_mut(&mut guard, session)?;
            page.tracing_started_us = Some(now_us());
            page.tracing_transfer_mode = transfer_mode;
            Ok(ack(id, session))
        }
        "Tracing.end" => {
            let (started_us, transfer_mode, url, target_id, local, streams) = {
                let mut guard = hub.lock().await;
                let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
                let page = page_of_mut(&mut guard, session)?;
                let started = page.tracing_started_us.take().unwrap_or_else(now_us);
                let mode = page.tracing_transfer_mode.clone();
                (
                    started,
                    mode,
                    page.url.clone(),
                    page.target_id.clone(),
                    local,
                    page.io_streams.clone(),
                )
            };
            let end_us = now_us().max(started_us + 1);
            let events = vec![
                json!({
                    "cat": "__metadata",
                    "name": "process_name",
                    "ph": "M",
                    "pid": 1,
                    "tid": 0,
                    "ts": 0,
                    "args": { "name": "Browser" }
                }),
                json!({
                    "cat": "__metadata",
                    "name": "thread_name",
                    "ph": "M",
                    "pid": 1,
                    "tid": 1,
                    "ts": 0,
                    "args": { "name": "CrRendererMain" }
                }),
                json!({
                    "cat": "disabled-by-default-devtools.timeline",
                    "name": "TracingStartedInBrowser",
                    "ph": "I",
                    "pid": 1,
                    "tid": 1,
                    "ts": started_us,
                    "args": { "data": { "frameTreeNodeId": 1, "frames": [{ "frame": target_id, "url": url }] } }
                }),
                json!({
                    "cat": "devtools.timeline",
                    "name": "RunTask",
                    "ph": "X",
                    "pid": 1,
                    "tid": 1,
                    "ts": started_us,
                    "dur": end_us - started_us,
                    "args": {}
                }),
            ];
            let mut out = Out::from_frames(vec![ok(id, on, json!({}))]);
            if transfer_mode == "ReturnAsStream" {
                let payload = json!({ "traceEvents": events }).to_string().into_bytes();
                let handle = super::fetch::register_io_stream(&streams, payload).await;
                let guard = hub.lock().await;
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |_| true,
                    "Tracing.tracingComplete",
                    || json!({ "dataLossOccurred": false, "stream": handle }),
                );
            } else {
                let guard = hub.lock().await;
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |_| true,
                    "Tracing.dataCollected",
                    || json!({ "value": events }),
                );
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |_| true,
                    "Tracing.tracingComplete",
                    || json!({ "dataLossOccurred": false }),
                );
            }
            Ok(out)
        }
        "Tracing.getCategories" => Ok(Out::from_frames(vec![ok(
            id,
            on,
            json!({ "categories": ["__metadata", "devtools.timeline", "v8.execute", "blink.user_timing"] }),
        )])),
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}
