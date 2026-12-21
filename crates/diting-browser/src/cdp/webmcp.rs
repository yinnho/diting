//! The `WebMCP` domain: a DevTools view of the page's WebMCP tool registry.
//!
//! The registry lives in the page realm (`diting_runtime`'s WebMCP helper);
//! it announces every registry change and invocation step as a console-drain
//! event (`WebMCP.toolsAdded`, `toolsRemoved`, `toolInvoked`, `toolResponded`)
//! that [`super::page_side`] routes to the sessions that ran `WebMCP.enable`.
//! This module owns the commands: `enable` replays the tools already
//! registered, `invokeTool` starts an invocation through the page's own
//! `executeTool` path and answers its id, `cancelInvocation` aborts one.

use serde_json::{json, Value};

use super::params::{invalid_params, optional_string, string};
use super::{event, ok, page_of, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "WebMCP.enable" | "WebMCP.disable" | "WebMCP.invokeTool" | "WebMCP.cancelInvocation"
    )
}

/// The page-side entry point is a hidden global; a page that predates the
/// WebMCP install (or has no runtime) simply has no tools.
const HANDLE: &str = "globalThis.__diting_webmcp";

/// The top frame is named by the empty string inside the page; the bridge
/// names it by the target id.
pub(super) fn name_frames(params: &mut Value, target: &str) {
    fix(params, target);
    if let Some(tools) = params.get_mut("tools").and_then(Value::as_array_mut) {
        for tool in tools {
            fix(tool, target);
        }
    }
}

fn fix(value: &mut Value, target: &str) {
    if let Some(slot) = value.get_mut("frameId") {
        if slot.as_str() == Some("") {
            *slot = json!(target);
        }
    }
}

async fn eval(hub: &SharedHub, session: &str, script: String) -> Result<Value, Failure> {
    let engine = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };
    send_command(&engine, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(5000),
        reply,
    })
    .await
    .map_err(|err| Failure::from(super::session_msg(err)))
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let on = Some(session);
    match method {
        "WebMCP.enable" => {
            let (target, already) = {
                let mut guard = hub.lock().await;
                let target = page_of(&guard, session)?.target_id.clone();
                let slot = guard
                    .sessions
                    .get_mut(session)
                    .ok_or(Failure::UnknownSession)?;
                let prev = slot.webmcp_on;
                slot.webmcp_on = true;
                (target, prev)
            };
            let mut out = Out::default();
            if !already {
                let script = format!("(function(){{var h={HANDLE};return h?h.tools():[];}})()");
                if let Ok(Value::Array(tools)) = eval(&hub, session, script).await {
                    if !tools.is_empty() {
                        let mut added = json!({ "tools": tools });
                        name_frames(&mut added, &target);
                        out.frames.push(event(on, "WebMCP.toolsAdded", added));
                    }
                }
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "WebMCP.disable" => {
            let mut guard = hub.lock().await;
            if let Some(slot) = guard.sessions.get_mut(session) {
                slot.webmcp_on = false;
            }
            Ok(super::ack(id, session))
        }
        "WebMCP.invokeTool" => {
            const MAX_WEBMCP_ID_BYTES: usize = 256;
            const MAX_WEBMCP_INPUT_BYTES: usize = 2 * 1024 * 1024;
            let frame = string(params, "frameId")?;
            let tool = string(params, "toolName")?;
            if frame.len() > MAX_WEBMCP_ID_BYTES || tool.len() > MAX_WEBMCP_ID_BYTES {
                return Err(invalid_params());
            }
            let input = match params.get("input") {
                None | Some(Value::Null) => json!({}),
                Some(v) if v.is_object() => v.clone(),
                Some(_) => return Err(invalid_params()),
            };
            let input_json = serde_json::to_string(&input).map_err(|_| invalid_params())?;
            if input_json.len() > MAX_WEBMCP_INPUT_BYTES {
                return Err(invalid_params());
            }
            let target = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.target_id.clone()
            };
            let frame = if frame == target { "" } else { frame };
            let script = format!(
                "(function(){{var h={HANDLE};if(!h)return{{error:'WebMCP is not available'}};\
                 try{{return{{id:h.invoke({},{},{})}};}}catch(e){{return{{error:String(e&&e.message||e)}};}}}})()",
                json!(frame),
                json!(tool),
                input_json
            );
            let res = eval(&hub, session, script).await?;
            if let Some(err) = res.get("error").and_then(Value::as_str) {
                return Err(Failure::from(err));
            }
            let invocation = res.get("id").cloned().unwrap_or(Value::Null);
            Ok(Out::from_frames(vec![ok(
                id,
                on,
                json!({ "invocationId": invocation }),
            )]))
        }
        "WebMCP.cancelInvocation" => {
            const MAX_WEBMCP_ID_BYTES: usize = 256;
            let invocation = string(params, "invocationId")?;
            if invocation.len() > MAX_WEBMCP_ID_BYTES {
                return Err(invalid_params());
            }
            let script = format!(
                "(function(){{var h={HANDLE};return !!(h&&h.cancel({}));}})()",
                json!(invocation)
            );
            let res = eval(&hub, session, script).await?;
            if res.as_bool() != Some(true) {
                return Err(Failure::from("No such invocation"));
            }
            Ok(super::ack(id, session))
        }
        _ => {
            let _ = optional_string(params, "x");
            Err(Failure::NotFound(method.to_string()))
        }
    }
}

/// Flushes initial declarative `<form toolname>` tools that have not yet been
/// announced to CDP sessions that already had `WebMCP.enable` active prior to
/// a `Page.navigate`.
pub(super) async fn sync_after_navigation(
    hub: &SharedHub,
    engine: &str,
    local: u64,
    target_id: &str,
    out: &mut Out,
) {
    let script = format!("(function(){{var h={HANDLE};return h?h.flushUnannounced():[];}})()");
    let Ok(Value::Array(tools)) = send_command(engine, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(2000),
        reply,
    })
    .await
    else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let mut added = json!({ "tools": tools });
    name_frames(&mut added, target_id);
    let guard = hub.lock().await;
    super::to_sessions(
        &guard,
        out,
        local,
        target_id,
        |slot| slot.webmcp_on,
        "WebMCP.toolsAdded",
        || added.clone(),
    );
}
