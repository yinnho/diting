//! Native V8 Inspector CDP bridge (`Debugger.*`, `Profiler.*`,
//! `Runtime.{setAsyncCallStackDepth,terminateExecution,compileScript,runScript}`,
//! and `Page.crash`).

use std::collections::HashSet;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::hub::PauseKind;
use super::{ack, deliver, ok, page_of, session_msg, to_sessions, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

static CALL_ID: AtomicI32 = AtomicI32::new(1);

fn frame_for_session(session_key: &str, payload: &str) -> String {
    format!("\x00S:{session_key}\n{payload}")
}

fn split_session_frame(raw: &str) -> (Option<&str>, &str) {
    if let Some(rest) = raw.strip_prefix("\x00S:") {
        if let Some((sid, body)) = rest.split_once('\n') {
            return (Some(sid), body);
        }
    }
    (None, raw)
}

pub(super) fn is_handled(method: &str) -> bool {
    method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || matches!(
            method,
            "Runtime.setAsyncCallStackDepth"
                | "Runtime.terminateExecution"
                | "Runtime.compileScript"
                | "Runtime.runScript"
                | "Page.crash"
        )
}

fn is_io_interruptible(method: &str) -> bool {
    method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || method == "Runtime.setAsyncCallStackDepth"
}

/// Ensure the page's live V8 isolate has an attached `V8Inspector` and a
/// notification forwarder task streaming `Debugger.*`/`Profiler.*` (and
/// pre-pause `DOM.*`) events.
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
    let (notif_tx, mut notif_rx) = mpsc::channel::<String>(2048);
    let sink: diting::diting_js::NotificationSink = Arc::new(move |msg| {
        if let Err(mpsc::error::TrySendError::Full(_)) = notif_tx.try_send(msg) {
            tracing::warn!("v8 inspector notification queue full; dropping notification");
        }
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
    // Enable V8 Inspector's default session once so paused `Runtime.evaluate`
    // in `pause_eval.rs` can address default execution context 1.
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
        const MAX_INTERNAL_EVAL_SCRIPTS: usize = 4096;
        let mut suppress_resumed_sids: HashSet<String> = HashSet::new();
        let mut internal_eval_scripts: HashSet<String> = HashSet::new();
        let mut internal_eval_order: std::collections::VecDeque<String> =
            std::collections::VecDeque::new();
        while let Some(raw) = notif_rx.recv().await {
            let (target_sid, json_text) = split_session_frame(&raw);
            let Ok(parsed) = serde_json::from_str::<Value>(json_text) else {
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
                if matches!(caller_url, "<eval>" | "<eval-script>") {
                    if let Some(sid) = params.get("scriptId").and_then(Value::as_str) {
                        if internal_eval_scripts.insert(sid.to_string()) {
                            internal_eval_order.push_back(sid.to_string());
                            while internal_eval_order.len() > MAX_INTERNAL_EVAL_SCRIPTS {
                                if let Some(old) = internal_eval_order.pop_front() {
                                    internal_eval_scripts.remove(&old);
                                }
                            }
                        }
                    }
                }
            }
            let sid_key = target_sid.unwrap_or("default").to_string();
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
                if suppress_resumed_sids.len() >= 4096 {
                    suppress_resumed_sids.clear();
                }
                suppress_resumed_sids.insert(sid_key.clone());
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
                    message: frame_for_session(&sid_key, &wire),
                    reply: reply_tx,
                });
                continue;
            }
            if method == "Debugger.resumed" && suppress_resumed_sids.remove(&sid_key) {
                continue;
            }
            if method == "Debugger.paused" {
                let incoming =
                    if params.get("reason").and_then(Value::as_str) == Some("instrumentation") {
                        PauseKind::Instrumentation
                    } else {
                        PauseKind::Normal
                    };
                let eff_kind = if let Some(pk) = &pause_kind {
                    if let Ok(mut g) = pk.lock() {
                        let next = match *g {
                            Some(PauseKind::Instrumentation) => PauseKind::Instrumentation,
                            _ => incoming,
                        };
                        *g = Some(next);
                        next
                    } else {
                        incoming
                    }
                } else {
                    incoming
                };
                crate::session::pause_eval::set_normal_paused(
                    &engine_fwd,
                    eff_kind == PauseKind::Normal,
                );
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
                } else if let Some(only_sid) = target_sid {
                    if let Some(slot) = guard.sessions.get(only_sid) {
                        let wants = slot.on(&tid)
                            && if method.starts_with("Debugger.") {
                                slot.debugger_on
                            } else if method.starts_with("Profiler.") {
                                slot.profiler_on
                            } else if method.starts_with("DOM.") {
                                slot.dom_on
                            } else {
                                false
                            };
                        if wants {
                            deliver(
                                &guard,
                                &mut out,
                                0,
                                (slot.client, guard.level(Some(&slot.id))),
                                method,
                                params.clone(),
                            );
                        }
                    }
                    true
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
                            } else if method.starts_with("DOM.") {
                                slot.dom_on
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
                        message: frame_for_session(&sid_key, &wire),
                        reply: reply_tx,
                    });
                }
                continue;
            }
            super::hub::drain_spill(out.spill);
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

async fn send_session_raw(
    engine: &str,
    pause_tx: &std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
    paused: &Arc<std::sync::atomic::AtomicBool>,
    session_key: &str,
    method: &str,
    params: Value,
) -> Option<Value> {
    let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": method,
        "params": params,
    })
    .to_string();
    let framed = frame_for_session(session_key, &wire);
    let raw_reply = if paused.load(Ordering::SeqCst) {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        pause_tx
            .send(diting::diting_js::InspectorCommand {
                call_id,
                message: framed,
                reply: reply_tx,
            })
            .ok()?;
        tokio::task::spawn_blocking(move || reply_rx.recv_timeout(Duration::from_secs(5)))
            .await
            .ok()?
            .ok()?
    } else {
        send_command(engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: framed,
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

/// Internal helper for `Tracing` CPU profiling to drive V8's `Profiler.*` on a
/// dedicated `"__trace__"` `V8InspectorSession` isolated from client sessions.
pub(super) async fn call_target_raw(
    hub: &SharedHub,
    target_id: &str,
    method: &str,
    params: Value,
) -> Option<Value> {
    let (engine, pause_tx, paused) = ensure_attached_target(hub, target_id).await.ok()?;
    send_session_raw(&engine, &pause_tx, &paused, "__trace__", method, params).await
}

/// Disconnect detached CDP sessions' `V8InspectorSession` instances on `engine`.
pub(super) async fn disconnect_sessions(
    engine: &str,
    inspector: Option<&crate::session::InspectorHandle>,
    sessions: &[String],
) {
    if sessions.is_empty() {
        return;
    }
    for sid in sessions {
        let call_id = CALL_ID.fetch_add(1, Ordering::Relaxed);
        let framed = frame_for_session(sid, "__DISCONNECT__");
        if let Some((pause_tx, paused)) = inspector {
            if paused.load(Ordering::SeqCst) {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                if pause_tx
                    .send(diting::diting_js::InspectorCommand {
                        call_id,
                        message: framed,
                        reply: reply_tx,
                    })
                    .is_ok()
                {
                    let _ = tokio::task::spawn_blocking(move || {
                        reply_rx.recv_timeout(Duration::from_secs(2))
                    })
                    .await;
                }
                continue;
            }
        }
        // Runaway JS parks the session actor, so a queued command would never
        // run and the detach reply would hang: use the V8 interrupt IO lane.
        if crate::session::pause_eval::is_active_js(engine) {
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let queued = crate::session::pause_eval::dispatch_inspector_interrupt(
                engine,
                diting::diting_js::InspectorCommand {
                    call_id,
                    message: framed.clone(),
                    reply: reply_tx,
                },
            );
            if queued.is_ok() {
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    match reply_rx.try_recv() {
                        Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                    if !crate::session::pause_eval::is_active_js(engine) {
                        if crate::session::pause_eval::take_queued_interrupt(engine, call_id)
                            .is_some()
                        {
                            let _ = send_command(engine, |reply| SessionCommand::V8Inspector {
                                call_id,
                                message: framed.clone(),
                                reply,
                            })
                            .await;
                        }
                        break;
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                continue;
            }
        }
        let _ = send_command(engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: framed,
            reply,
        })
        .await;
    }
}

/// Restore per-session `Debugger.enable` and `Profiler` (`setSamplingInterval`,
/// `enable`, `start`) state onto a replacement isolate committed by navigation.
pub(super) async fn restore_after_navigation(hub: &SharedHub, target_id: &str) {
    let to_restore: Vec<(String, bool, bool, Option<i64>, bool)> = {
        let guard = hub.lock().await;
        let mut slots: Vec<_> = guard
            .sessions
            .values()
            .filter(|s| {
                s.on(target_id)
                    && (s.debugger_on
                        || s.profiler_on
                        || s.profiler_sampling_interval.is_some()
                        || s.profiler_recording)
            })
            .collect();
        slots.sort_by(|a, b| {
            a.attach_seq
                .cmp(&b.attach_seq)
                .then_with(|| a.id.cmp(&b.id))
        });
        slots
            .into_iter()
            .map(|s| {
                (
                    s.id.clone(),
                    s.debugger_on,
                    s.profiler_on,
                    s.profiler_sampling_interval,
                    s.profiler_recording,
                )
            })
            .collect()
    };
    if to_restore.is_empty() {
        return;
    }
    let Ok((engine, pause_tx, paused)) = ensure_attached_target(hub, target_id).await else {
        return;
    };
    for (sid, dbg_on, prof_on, interval_opt, recording) in to_restore {
        if dbg_on {
            let _ = send_session_raw(
                &engine,
                &pause_tx,
                &paused,
                &sid,
                "Debugger.enable",
                json!({}),
            )
            .await;
        }
        if let Some(interval) = interval_opt {
            let _ = send_session_raw(
                &engine,
                &pause_tx,
                &paused,
                &sid,
                "Profiler.setSamplingInterval",
                json!({ "interval": interval }),
            )
            .await;
        }
        if prof_on {
            let _ = send_session_raw(
                &engine,
                &pause_tx,
                &paused,
                &sid,
                "Profiler.enable",
                json!({}),
            )
            .await;
        }
        if recording {
            let _ = send_session_raw(
                &engine,
                &pause_tx,
                &paused,
                &sid,
                "Profiler.start",
                json!({}),
            )
            .await;
        }
    }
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
    framed_wire: String,
) -> Result<String, Failure> {
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let queued = crate::session::pause_eval::dispatch_inspector_interrupt(
        engine,
        diting::diting_js::InspectorCommand {
            call_id,
            message: framed_wire.clone(),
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
        message: framed_wire,
        reply,
    })
    .await
    .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))
}

#[optimize(size)]
pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Runtime.terminateExecution" => return handle_terminate_execution(&hub, id, session).await,
        "Page.crash" => return handle_page_crash(&hub, id, session).await,
        _ => {}
    }

    // Track per-session domain enablement BEFORE dispatching `enable` so
    // synchronous notifications emitted during `Debugger.enable` (e.g.
    // `Debugger.scriptParsed`) are delivered immediately to this session.
    let (prev_dbg, prev_prof, target_id) = {
        let mut guard = hub.lock().await;
        let tid = page_of(&guard, session)?.target_id.clone();
        let (pd, pp) = if let Some(slot) = guard.sessions.get_mut(session) {
            let pd = slot.debugger_on;
            let pp = slot.profiler_on;
            match method {
                "Debugger.enable" => slot.debugger_on = true,
                "Profiler.enable" => slot.profiler_on = true,
                _ => {}
            }
            (pd, pp)
        } else {
            (false, false)
        };
        (pd, pp, tid)
    };

    let (engine, pause_tx, paused) = ensure_attached(&hub, session).await?;
    let mut eff_params = params.clone();
    if matches!(method, "Runtime.compileScript" | "Runtime.runScript") {
        if let Some(obj) = eff_params.as_object_mut() {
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
    let framed_wire = frame_for_session(session, &wire);

    let raw_reply = if paused.load(Ordering::SeqCst) {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        pause_tx
            .send(diting::diting_js::InspectorCommand {
                call_id,
                message: framed_wire,
                reply: reply_tx,
            })
            .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))?;
        tokio::task::spawn_blocking(move || reply_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .map_err(|_| Failure::from("V8 Inspector pause wait failed"))?
            .map_err(|_| Failure::Refused("Inspected target navigated or closed".to_string()))?
    } else if is_io_interruptible(method) && crate::session::pause_eval::is_active_js(&engine) {
        dispatch_interrupt_or_fallback(&hub, session, &engine, &paused, call_id, framed_wire)
            .await?
    } else {
        send_command(&engine, |reply| SessionCommand::V8Inspector {
            call_id,
            message: framed_wire,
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
        if matches!(method, "Debugger.enable" | "Profiler.enable") {
            let mut guard = hub.lock().await;
            if let Some(slot) = guard.sessions.get_mut(session) {
                if method == "Debugger.enable" {
                    slot.debugger_on = prev_dbg;
                } else {
                    slot.profiler_on = prev_prof;
                }
            }
        }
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

    let mut need_dom_dbg_sync = false;
    {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            match method {
                "Debugger.enable" => {
                    slot.debugger_on = true;
                    need_dom_dbg_sync = !slot.dom_breakpoints.is_empty()
                        || !slot.event_breakpoints.is_empty()
                        || !slot.xhr_breakpoints.is_empty();
                }
                "Debugger.disable" => {
                    slot.debugger_on = false;
                    need_dom_dbg_sync = !slot.dom_breakpoints.is_empty()
                        || !slot.event_breakpoints.is_empty()
                        || !slot.xhr_breakpoints.is_empty();
                }
                "Profiler.enable" => slot.profiler_on = true,
                "Profiler.disable" => {
                    slot.profiler_on = false;
                    slot.profiler_recording = false;
                }
                "Profiler.setSamplingInterval" => {
                    if let Some(iv) = params.get("interval").and_then(Value::as_i64) {
                        slot.profiler_sampling_interval = Some(iv);
                    }
                }
                "Profiler.start" => slot.profiler_recording = true,
                "Profiler.stop" => slot.profiler_recording = false,
                _ => {}
            }
        }
    }
    if need_dom_dbg_sync {
        super::dom_debugger::sync_target(&hub, &target_id).await;
    }

    let result = parsed.get("result").cloned().unwrap_or_else(|| json!({}));
    Ok(Out::from_frames(vec![ok(id, Some(session), result)]))
}
