//! CDP DedicatedWorker targets (`type: "worker"`), auto-attached to page
//! sessions that ran `Target.setAutoAttach`.

use serde_json::{json, Value};

use super::params::{invalid, optional_boolean, optional_string, string};
use super::{ack, deliver, new_id, ok, Attached, Failure, Hub, Out, SessionSlot, SharedHub};
use crate::session::{send_command, SessionCommand};

#[derive(Clone)]
pub(super) struct WorkerSlot {
    pub(super) target_id: String,
    pub(super) parent_target: String,
    pub(super) wid: String,
    pub(super) url: String,
    pub(super) context: String,
    pub(super) world_id: i64,
}

pub(super) fn worker_info(w: &WorkerSlot, attached: bool) -> Value {
    json!({
        "targetId": w.target_id,
        "type": "worker",
        "title": w.url,
        "url": w.url,
        "attached": attached,
        "canAccessOpener": false,
        "browserContextId": w.context,
    })
}

fn origin_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Attach `worker_tid` to a single parent page session, emitting
/// `Target.attachedToTarget` on that parent session's level.
pub(super) fn attach_worker_to_session(
    hub: &mut Hub,
    worker_tid: &str,
    parent_sid: &str,
    local: u64,
    out: &mut Out,
) {
    let Some(worker) = hub.workers.get(worker_tid).cloned() else {
        return;
    };
    let Some(parent) = hub.sessions.get(parent_sid).cloned() else {
        return;
    };
    // Avoid attaching the same worker twice on the same parent session.
    let already = hub.sessions.values().any(|s| {
        s.parent.as_deref() == Some(parent_sid)
            && matches!(&s.attached, Attached::Worker(id) if id == worker_tid)
    });
    if already {
        return;
    }
    let mut slot = SessionSlot::new(
        parent.client,
        Attached::Worker(worker_tid.to_string()),
        Some(parent_sid),
        true,
        false,
    );
    slot.flat = parent.page_auto_attach_flatten;
    slot.waiting_for_debugger = parent.page_auto_attach_wait;
    let sid = slot.id.clone();
    hub.sessions.insert(sid.clone(), slot);
    let parent_level = hub.level(Some(parent_sid));
    deliver(
        hub,
        out,
        local,
        (parent.client, parent_level),
        "Target.attachedToTarget",
        json!({
            "sessionId": sid,
            "targetInfo": worker_info(&worker, true),
            "waitingForDebugger": parent.page_auto_attach_wait,
        }),
    );
}

/// Handle `__diting_worker_created` from `media_hook.js`.
pub(super) fn on_worker_created(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params
        .get("wid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let url = params
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if wid.is_empty() || url.is_empty() {
        return;
    }
    let Some(context) = hub.pages.get(parent_target).map(|p| p.context.clone()) else {
        return;
    };
    let worker_tid = new_id().to_uppercase();
    let slot = WorkerSlot {
        target_id: worker_tid.clone(),
        parent_target: parent_target.to_string(),
        wid,
        url,
        context,
        world_id: 1,
    };
    hub.workers.insert(worker_tid.clone(), slot.clone());

    let mut out = Out::default();
    let discoverers: Vec<u64> = hub
        .clients
        .iter()
        .filter(|(_, c)| c.discover)
        .map(|(&cid, _)| cid)
        .collect();
    for cid in discoverers {
        deliver(
            hub,
            &mut out,
            0,
            (cid, None),
            "Target.targetCreated",
            json!({ "targetInfo": worker_info(&slot, false) }),
        );
    }

    let parent_sids: Vec<String> = hub
        .sessions
        .values()
        .filter(|s| {
            matches!(&s.attached, Attached::Page(tid) if tid == parent_target)
                && s.page_auto_attach
                && s.page_auto_attach_worker
        })
        .map(|s| s.id.clone())
        .collect();
    for psid in parent_sids {
        attach_worker_to_session(hub, &worker_tid, &psid, 0, &mut out);
    }

    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
}

/// Handle `__diting_worker_destroyed` from `media_hook.js`.
pub(super) fn on_worker_destroyed(hub: &mut Hub, parent_target: &str, params: &Value) {
    let wid = params.get("wid").and_then(Value::as_str).unwrap_or("");
    if wid.is_empty() {
        return;
    }
    let doomed: Vec<String> = hub
        .workers
        .values()
        .filter(|w| w.parent_target == parent_target && w.wid == wid)
        .map(|w| w.target_id.clone())
        .collect();
    if doomed.is_empty() {
        return;
    }
    let mut out = Out::default();
    destroy_workers(hub, &doomed, 0, &mut out);
    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
}

/// Destroy all workers belonging to `parent_target` (on page navigation or close).
pub(super) fn destroy_page_workers(hub: &mut Hub, parent_target: &str, local: u64, out: &mut Out) {
    let doomed: Vec<String> = hub
        .workers
        .values()
        .filter(|w| w.parent_target == parent_target)
        .map(|w| w.target_id.clone())
        .collect();
    if !doomed.is_empty() {
        destroy_workers(hub, &doomed, local, out);
    }
}

fn destroy_workers(hub: &mut Hub, worker_tids: &[String], local: u64, out: &mut Out) {
    let doomed: std::collections::HashSet<&str> = worker_tids.iter().map(String::as_str).collect();
    let victim_sids: Vec<SessionSlot> = hub
        .sessions
        .values()
        .filter(|s| matches!(&s.attached, Attached::Worker(id) if doomed.contains(id.as_str())))
        .cloned()
        .collect();
    for s in &victim_sids {
        hub.sessions.remove(&s.id);
    }
    for s in &victim_sids {
        let target_id = s.attached.id().to_string();
        let parent_level = s
            .parent
            .as_deref()
            .and_then(|pid| hub.sessions.get(pid).map(|_| hub.level(Some(pid))))
            .unwrap_or(None);
        deliver(
            hub,
            out,
            local,
            (s.client, parent_level),
            "Target.detachedFromTarget",
            json!({
                "sessionId": s.id,
                "targetId": target_id,
            }),
        );
    }
    let discoverers: Vec<u64> = hub
        .clients
        .iter()
        .filter(|(_, c)| c.discover)
        .map(|(&cid, _)| cid)
        .collect();
    for tid in worker_tids {
        if hub.workers.remove(tid).is_some() {
            for &cid in &discoverers {
                deliver(
                    hub,
                    out,
                    local,
                    (cid, None),
                    "Target.targetDestroyed",
                    json!({ "targetId": tid }),
                );
            }
        }
    }
}

/// `Target.setAutoAttach` at a page session level: records worker auto-attach
/// preferences and attaches any already-live workers on this page.
pub(super) async fn page_auto_attach(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let auto_attach = super::params::boolean(params, "autoAttach")?;
    let wait = super::params::boolean(params, "waitForDebuggerOnStart")?;
    let flatten = optional_boolean(params, "flatten")?.unwrap_or(true);
    let allow_worker = super::inspector_extra::filter_allows(params, "worker");
    let mut out = Out::default();
    let mut guard = hub.lock().await;
    let (client, target_id) = match guard.sessions.get_mut(session) {
        Some(slot) => {
            slot.page_auto_attach = auto_attach;
            slot.page_auto_attach_wait = wait;
            slot.page_auto_attach_flatten = flatten;
            slot.page_auto_attach_worker = allow_worker;
            (slot.client, slot.attached.id().to_string())
        }
        None => return Err(Failure::UnknownSession),
    };
    if auto_attach && allow_worker {
        let existing: Vec<String> = guard
            .workers
            .values()
            .filter(|w| w.parent_target == target_id)
            .map(|w| w.target_id.clone())
            .collect();
        for wtid in existing {
            attach_worker_to_session(&mut guard, &wtid, session, client, &mut out);
        }
    }
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// Dispatch CDP commands sent to a worker session (`Attached::Worker`).
pub(super) async fn dispatch(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let on = Some(session);
    match method {
        "Runtime.enable" => {
            let mut out = Out::default();
            let mut guard = hub.lock().await;
            let worker_tid = match guard.sessions.get_mut(session) {
                Some(slot) => {
                    slot.runtime_on = true;
                    slot.attached.id().to_string()
                }
                None => return Err(Failure::UnknownSession),
            };
            if let Some(w) = guard.workers.get(&worker_tid).cloned() {
                let level = guard.level(Some(session));
                deliver(
                    &guard,
                    &mut out,
                    client,
                    (client, level),
                    "Runtime.executionContextCreated",
                    json!({
                        "context": {
                            "id": w.world_id,
                            "origin": origin_of(&w.url),
                            "name": "",
                            "uniqueId": format!("worker-{}-{}", w.target_id, w.world_id),
                            "auxData": {
                                "isDefault": true,
                                "type": "default",
                            },
                        }
                    }),
                );
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Runtime.disable" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.runtime_on = false;
            }
            Ok(ack(id, session))
        }
        "Runtime.runIfWaitingForDebugger" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.waiting_for_debugger = false;
            }
            Ok(ack(id, session))
        }
        "Runtime.evaluate" | "Runtime.callFunctionOn" => {
            eval_worker(hub, client, id, session, method, params).await
        }
        "Runtime.releaseObject"
        | "Runtime.releaseObjectGroup"
        | "Network.enable"
        | "Network.disable"
        | "Log.enable"
        | "Log.disable"
        | "Debugger.enable"
        | "Debugger.disable"
        | "Debugger.setAsyncCallStackDepth"
        | "Target.setAutoAttach"
        | "Page.enable"
        | "Page.disable" => Ok(ack(id, session)),
        "Target.getTargetInfo" => {
            let guard = hub.lock().await;
            let tid = guard
                .sessions
                .get(session)
                .map(|s| s.attached.id().to_string())
                .ok_or(Failure::UnknownSession)?;
            let w = guard
                .workers
                .get(&tid)
                .ok_or_else(|| Failure::from("Worker target gone"))?;
            Ok(Out::from_frames(vec![ok(
                id,
                on,
                json!({ "targetInfo": worker_info(w, true) }),
            )]))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn eval_worker(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let (worker, engine) = {
        let guard = hub.lock().await;
        let tid = guard
            .sessions
            .get(session)
            .map(|s| s.attached.id().to_string())
            .ok_or(Failure::UnknownSession)?;
        let w = guard
            .workers
            .get(&tid)
            .cloned()
            .ok_or_else(|| Failure::from("Worker target gone"))?;
        let eng = guard
            .pages
            .get(&w.parent_target)
            .map(|p| p.engine_session.clone())
            .ok_or_else(|| Failure::from("Worker parent page gone"))?;
        (w, eng)
    };

    let await_promise = optional_boolean(params, "awaitPromise")?.unwrap_or(false);
    let (expr, is_call, args_json) = if method == "Runtime.evaluate" {
        (string(params, "expression")?.to_string(), false, json!([]))
    } else {
        let decl = optional_string(params, "functionDeclaration")?
            .ok_or_else(|| invalid("functionDeclaration required"))?
            .to_string();
        let args: Vec<Value> = params
            .get("arguments")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|a| a.get("value").cloned().unwrap_or(Value::Null))
                    .collect()
            })
            .unwrap_or_default();
        (decl, true, Value::Array(args))
    };

    let wid_lit = serde_json::to_string(&worker.wid).unwrap_or_else(|_| "\"\"".into());
    let expr_lit = serde_json::to_string(&expr).unwrap_or_else(|_| "\"\"".into());
    let args_lit = serde_json::to_string(&args_json).unwrap_or_else(|_| "[]".into());
    let script = format!(
        "globalThis.__diting_worker_eval({wid_lit}, {expr_lit}, {is_call}, {args_lit}, {await_promise})"
    );
    let (outcome, _, _, _) = send_command(&engine, |reply| SessionCommand::EvalRemote {
        script,
        await_promise,
        return_by_value: true,
        timeout_ms: Some(10_000),
        reply,
    })
    .await
    .map_err(|err| super::runtime::engine_failure(super::session_msg(err)))?;

    let payload = outcome.info.value.unwrap_or(Value::Null);
    let mut out = Out::default();

    // Emit worker console calls ONLY on worker sessions with Runtime.enable.
    if let Some(logs) = payload.get("logs").and_then(Value::as_array) {
        if !logs.is_empty() {
            let guard = hub.lock().await;
            let ts = now_secs() * 1000.0;
            let listeners: Vec<(u64, Option<String>)> = guard
                .sessions
                .values()
                .filter(|s| {
                    s.runtime_on
                        && matches!(&s.attached, Attached::Worker(tid) if tid == &worker.target_id)
                })
                .map(|s| (s.client, guard.level(Some(&s.id))))
                .collect();
            for entry in logs {
                let kind = entry.get("type").and_then(Value::as_str).unwrap_or("log");
                let args: Vec<Value> = entry
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().map(js_val_to_remote_object).collect())
                    .unwrap_or_default();
                let ev = json!({
                    "type": kind,
                    "args": args,
                    "executionContextId": worker.world_id,
                    "timestamp": ts,
                });
                for (cid, level) in &listeners {
                    deliver(
                        &guard,
                        &mut out,
                        client,
                        (*cid, level.clone()),
                        "Runtime.consoleAPICalled",
                        ev.clone(),
                    );
                }
            }
        }
    }

    let body = if payload.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Error");
        json!({
            "result": {
                "type": "object",
                "subtype": "error",
                "className": "Error",
                "description": msg,
            },
            "exceptionDetails": {
                "exceptionId": 1,
                "text": "Uncaught",
                "lineNumber": 0,
                "columnNumber": 0,
                "exception": {
                    "type": "object",
                    "subtype": "error",
                    "className": "Error",
                    "description": msg,
                },
            },
        })
    } else if payload.get("isUndefined").and_then(Value::as_bool) == Some(true) {
        json!({ "result": { "type": "undefined" } })
    } else {
        let v = payload.get("value").cloned().unwrap_or(Value::Null);
        json!({ "result": js_val_to_remote_object(&v) })
    };

    out.frames.push(ok(id, Some(session), body));
    Ok(out)
}

fn js_val_to_remote_object(v: &Value) -> Value {
    match v {
        Value::Null => json!({ "type": "object", "subtype": "null", "value": null }),
        Value::Bool(b) => json!({ "type": "boolean", "value": b }),
        Value::Number(n) => json!({ "type": "number", "value": n, "description": n.to_string() }),
        Value::String(s) => json!({ "type": "string", "value": s }),
        Value::Array(_) | Value::Object(_) => json!({
            "type": "object",
            "value": v,
        }),
    }
}
