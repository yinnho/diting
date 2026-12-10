//! Native V8 Inspector CDP bridge (`Debugger.*`, `Profiler.*`,
//! `Runtime.{setAsyncCallStackDepth,terminateExecution,compileScript,runScript}`,
//! `Performance.getMetrics`, and `Page.crash`).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::hub::PauseKind;
use super::{
    ack, deliver, now_secs, ok, page_of, session_msg, to_sessions, Failure, Out, SharedHub,
};
use crate::session::{send_command, SessionCommand};

static CALL_ID: AtomicI32 = AtomicI32::new(1);

pub(super) fn is_handled(method: &str) -> bool {
    method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || matches!(
            method,
            "Runtime.setAsyncCallStackDepth"
                | "Runtime.terminateExecution"
                | "Runtime.compileScript"
                | "Runtime.runScript"
                | "Performance.getMetrics"
                | "Page.crash"
        )
}

fn is_io_interruptible(method: &str) -> bool {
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
    crate::session::pause_eval::register_pause_handle(&engine, (pause_tx.clone(), paused.clone()));
    let (pause_kind, paused_notify, resumed_notify) = {
        let mut guard = hub.lock().await;
        if let Some(page) = guard.pages.get_mut(target_id) {
            page.v8_inspector = Some((pause_tx.clone(), paused.clone()));
            (
                Some(page.pause_kind.clone()),
                Some(page.paused_notify.clone()),
                Some(page.resumed_notify.clone()),
            )
        } else {
            (None, None, None)
        }
    };
    // Enable V8 Inspector's Runtime domain once so `Runtime.compileScript` /
    // `Runtime.runScript` know the default execution context (notifications
    // starting with `Runtime.` are ignored by the forwarder below).
    let rt_call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
    let rt_wire = json!({
        "id": rt_call_id,
        "method": "Runtime.enable",
        "params": {},
    })
    .to_string();
    let _ = send_command(&engine, |reply| SessionCommand::V8Inspector {
        call_id: rt_call_id,
        message: rt_wire,
        reply,
    })
    .await;

    let hub_clone = hub.clone();
    let tid = target_id.to_string();
    let engine_fwd = engine.clone();
    let pause_tx_fwd = pause_tx.clone();
    tokio::spawn(async move {
        let mut suppress_next_resumed = false;
        let mut internal_eval_scripts: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        while let Some(raw) = notif_rx.recv().await {
            let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(method) = parsed.get("method").and_then(Value::as_str) else {
                continue;
            };
            let params = parsed.get("params").cloned().unwrap_or_else(|| json!({}));
            if method == "Debugger.scriptParsed" {
                let caller_url = params
                    .pointer("/stackTrace/callFrames/0/url")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if caller_url == "<eval>" {
                    if let Some(sid) = params.get("scriptId").and_then(Value::as_str) {
                        internal_eval_scripts.insert(sid.to_string());
                    }
                }
            }
            // `diting_js` evaluates `Runtime.evaluate` inside small internal
            // helper scripts (`<eval>`, `<eval-remote>`, `<readMeta>`,
            // `<release>`, `<host-wait>`, etc.) and its `<eval>` preflight.
            // Under `beforeScriptExecution` instrumentation breakpoints, V8
            // pauses on those internal scripts as well as the user script;
            // auto-resume them so clients observe only the user script pause.
            let data_url = params
                .pointer("/data/url")
                .and_then(Value::as_str)
                .unwrap_or("");
            let data_sid = params
                .pointer("/data/scriptId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let is_internal_script = (data_url.starts_with('<') && data_url.ends_with('>'))
                || (!data_sid.is_empty() && internal_eval_scripts.contains(data_sid));
            if method == "Debugger.paused"
                && params.get("reason").and_then(Value::as_str) == Some("instrumentation")
                && is_internal_script
            {
                suppress_next_resumed = true;
                let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
                let wire = json!({
                    "id": call_id,
                    "method": "Debugger.resume",
                    "params": {},
                })
                .to_string();
                let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
                let _ = pause_tx_fwd.send(diting::diting_js::InspectorCommand {
                    call_id,
                    message: wire,
                    reply: reply_tx,
                });
                continue;
            }
            if method == "Debugger.resumed" && suppress_next_resumed {
                suppress_next_resumed = false;
                continue;
            }
            if method == "Debugger.paused" {
                let kind =
                    if params.get("reason").and_then(Value::as_str) == Some("instrumentation") {
                        PauseKind::Instrumentation
                    } else {
                        PauseKind::Normal
                    };
                crate::session::pause_eval::set_normal_paused(
                    &engine_fwd,
                    kind == PauseKind::Normal,
                );
                if let Some(pk) = &pause_kind {
                    if let Ok(mut g) = pk.lock() {
                        *g = Some(kind);
                    }
                }
            } else if method == "Debugger.resumed" {
                crate::session::pause_eval::set_normal_paused(&engine_fwd, false);
                if let Some(pk) = &pause_kind {
                    if let Ok(mut g) = pk.lock() {
                        *g = None;
                    }
                }
            }
            let mut out = Out::default();
            let page_alive = {
                let guard = hub_clone.lock().await;
                if !guard.pages.contains_key(&tid) {
                    false
                } else {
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
                    true
                }
            };
            if !page_alive {
                // Target is closing while V8 may still hit a residual
                // breakpoint during shutdown (e.g. `<host-wait>` under
                // `beforeScriptExecution`): auto-resume so the actor thread
                // exits `run_message_loop_on_pause` and processes `Close`.
                if method == "Debugger.paused" {
                    let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
                    let wire = json!({
                        "id": call_id,
                        "method": "Debugger.resume",
                        "params": {},
                    })
                    .to_string();
                    let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
                    let _ = pause_tx_fwd.send(diting::diting_js::InspectorCommand {
                        call_id,
                        message: wire,
                        reply: reply_tx,
                    });
                }
                continue;
            }
            for (outbox, frame) in out.spill {
                let _ = outbox.send(frame);
            }
            if method == "Debugger.paused" {
                if let Some(n) = &paused_notify {
                    n.notify_waiters();
                }
            } else if method == "Debugger.resumed" {
                if let Some(n) = &resumed_notify {
                    n.notify_waiters();
                }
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

async fn handle_terminate_execution(
    hub: &SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let engine = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };
    crate::session::pause_eval::terminate_execution(&engine);
    Ok(ack(id, session))
}

async fn handle_performance_metrics(
    hub: &SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let (perf_enabled, frames_count) = {
        let guard = hub.lock().await;
        let enabled = guard
            .sessions
            .get(session)
            .map(|s| s.perf_enabled)
            .ok_or(Failure::UnknownSession)?;
        let frames = page_of(&guard, session)
            .map(|p| (p.child_frames.len() + 1) as f64)
            .unwrap_or(1.0);
        (enabled, frames)
    };
    if !perf_enabled {
        return Ok(Out::from_frames(vec![ok(
            id,
            Some(session),
            json!({ "metrics": [] }),
        )]));
    }
    let metrics = json!([
        { "name": "Timestamp", "value": now_secs() },
        { "name": "Documents", "value": 1.0 },
        { "name": "Frames", "value": frames_count },
        { "name": "JSEventListeners", "value": 0.0 },
        { "name": "Nodes", "value": 1.0 },
        { "name": "LayoutCount", "value": 1.0 },
        { "name": "RecalcStyleCount", "value": 1.0 },
        { "name": "LayoutDuration", "value": 0.0 },
        { "name": "RecalcStyleDuration", "value": 0.0 },
        { "name": "ScriptDuration", "value": 0.0 },
        { "name": "TaskDuration", "value": 0.0 },
        { "name": "JSHeapUsedSize", "value": 0.0 },
        { "name": "JSHeapTotalSize", "value": 0.0 }
    ]);
    Ok(Out::from_frames(vec![ok(
        id,
        Some(session),
        json!({ "metrics": metrics }),
    )]))
}

async fn handle_page_crash(hub: &SharedHub, id: &Value, session: &str) -> Result<Out, Failure> {
    let mut out = Out::default();
    let engine = {
        let mut guard = hub.lock().await;
        let client = guard
            .sessions
            .get(session)
            .map(|s| s.client)
            .ok_or(Failure::UnknownSession)?;
        let (target_id, engine) = {
            let page = page_of(&guard, session)?;
            (page.target_id.clone(), page.engine_session.clone())
        };
        let watchers: Vec<u64> = guard
            .clients
            .iter()
            .filter(|(_, slot)| slot.discover)
            .map(|(cid, _)| *cid)
            .collect();
        for watcher in watchers {
            deliver(
                &guard,
                &mut out,
                client,
                (watcher, None),
                "Target.targetCrashed",
                json!({
                    "targetId": target_id,
                    "status": "crashed",
                    "errorCode": 1,
                }),
            );
        }
        to_sessions(
            &guard,
            &mut out,
            client,
            &target_id,
            |_| true,
            "Inspector.targetCrashed",
            || json!({}),
        );
        crate::session::pause_eval::terminate_execution(&engine);
        crate::session::pause_eval::clear_pause_handle(&engine);
        crate::session::pause_eval::clear_isolate_handle(&engine);
        let _ = guard.close_pages(&[target_id], client, &mut out);
        engine
    };
    tokio::spawn(async move {
        crate::session::close_session_and_wait(&engine).await;
    });
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

async fn dispatch_interrupt_or_fallback(
    hub: &SharedHub,
    session: &str,
    engine: &str,
    paused: &Arc<std::sync::atomic::AtomicBool>,
    call_id: i32,
    wire: String,
) -> Result<String, Failure> {
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let queued = crate::session::pause_eval::dispatch_inspector_interrupt(
        engine,
        diting::diting_js::InspectorCommand {
            call_id,
            message: wire.clone(),
            reply: reply_tx,
        },
    );
    if queued.is_ok() {
        let engine_owned = engine.to_string();
        let paused_clone = paused.clone();
        let hub_clone = hub.clone();
        let session_owned = session.to_string();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match reply_rx.try_recv() {
                Ok(raw) => return Ok(raw),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(Failure::Refused(
                        "Inspected target navigated or closed".to_string(),
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if !crate::session::pause_eval::is_active_js(&engine_owned)
                && !paused_clone.load(Ordering::SeqCst)
                && crate::session::pause_eval::take_queued_interrupt(&engine_owned, call_id)
                    .is_some()
            {
                break;
            }
            if Instant::now() >= deadline {
                let _ = crate::session::pause_eval::take_queued_interrupt(&engine_owned, call_id);
                return Err(Failure::Refused(
                    "Inspected target navigated or closed".to_string(),
                ));
            }
            {
                let guard = hub_clone.lock().await;
                if !guard.sessions.contains_key(&session_owned) {
                    let _ =
                        crate::session::pause_eval::take_queued_interrupt(&engine_owned, call_id);
                    return Err(Failure::UnknownSession);
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    send_command(engine, |reply| SessionCommand::V8Inspector {
        call_id,
        message: wire,
        reply,
    })
    .await
    .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Runtime.terminateExecution" => return handle_terminate_execution(&hub, id, session).await,
        "Performance.getMetrics" => return handle_performance_metrics(&hub, id, session).await,
        "Page.crash" => return handle_page_crash(&hub, id, session).await,
        _ => {}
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
    let mut eff_params = params.clone();
    if matches!(method, "Runtime.compileScript" | "Runtime.runScript") {
        if let Some(obj) = eff_params.as_object_mut() {
            // V8 Inspector only registers context group 1 (id 1); map absent or
            // page-world executionContextId to 1 so native compilation/execution
            // succeeds without `ensureDefaultContextInGroup`.
            obj.insert("executionContextId".to_string(), json!(1));
        }
    }
    let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": method,
        "params": eff_params,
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
            .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))?;
        tokio::task::spawn_blocking(move || reply_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .map_err(|_| Failure::from("V8 Inspector pause wait failed"))?
            .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))?
    } else if is_io_interruptible(method) && crate::session::pause_eval::is_active_js(&engine) {
        dispatch_interrupt_or_fallback(&hub, session, &engine, &paused, call_id, wire).await?
    } else {
        send_command(&engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: wire,
            reply,
        })
        .await
        .map_err(|err| {
            let msg = session_msg(err);
            if msg.contains("closed") || msg.contains("not found") || msg.contains("died") {
                Failure::Refused("Inspected target navigated or closed".to_string())
            } else {
                Failure::from(msg)
            }
        })?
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
