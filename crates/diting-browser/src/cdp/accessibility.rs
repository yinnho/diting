//! `Accessibility.*` CDP domain (`enable`, `disable`, `getFullAXTree`,
//! `getRootAXNode`, `getPartialAXTree`, `queryAXTree`).
//!
//! Thin protocol shell delegating directly to the native Rust V8 WAI-ARIA
//! engine in `diting_js::runtime::a11y` (Wave L2 — zero JS compilation, shared
//! with `/snapshot` and `/state`).

use diting::diting_js::runtime::{AxRequest, AxResponse, AxTarget, AX_NO_DOM_HELPER};
use serde_json::{json, Value};

use super::params::{optional_boolean, optional_integer, optional_string};
use super::runtime::{engine_failure, install_dom_helper, EITHER};
use super::{ok, page_of_mut, session_msg, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "Accessibility.enable"
            | "Accessibility.disable"
            | "Accessibility.getFullAXTree"
            | "Accessibility.getRootAXNode"
            | "Accessibility.getPartialAXTree"
            | "Accessibility.queryAXTree"
    )
}

async fn run_ax(engine: &str, req: AxRequest) -> Result<AxResponse, Failure> {
    let first = send_command(engine, |reply| SessionCommand::Accessibility {
        req: Box::new(req.clone()),
        reply,
    })
    .await;

    match first {
        Ok(resp) => Ok(resp),
        Err(err) => {
            let msg = session_msg(err);
            if msg == AX_NO_DOM_HELPER {
                install_dom_helper(engine).await.map_err(engine_failure)?;
                send_command(engine, |reply| SessionCommand::Accessibility {
                    req: Box::new(req),
                    reply,
                })
                .await
                .map_err(|e| engine_failure(session_msg(e)))
            } else {
                Err(engine_failure(msg))
            }
        }
    }
}

fn parse_node_target(params: &Value, session_id: Option<String>) -> Result<AxTarget, Failure> {
    let node_id = optional_integer(params, "nodeId")?;
    let backend_node_id = optional_integer(params, "backendNodeId")?;
    let object_id = optional_string(params, "objectId")?.map(str::to_string);
    let specified = usize::from(node_id.is_some())
        + usize::from(backend_node_id.is_some())
        + usize::from(object_id.is_some());
    if specified > 1 {
        return Err(Failure::Invalid(
            "Only one of nodeId, backendNodeId, or objectId may be specified".to_string(),
        ));
    }
    if let Some(nid) = node_id {
        if nid <= 0 {
            return Err(Failure::from("Could not find node with given id"));
        }
        return Ok(AxTarget::Node {
            node_id: Some(nid),
            backend_node_id: None,
            object_id: None,
            session_id,
        });
    }
    if let Some(bid) = backend_node_id {
        if bid <= 0 {
            return Err(Failure::from("No node found for given backend id"));
        }
        return Ok(AxTarget::Node {
            node_id: None,
            backend_node_id: Some(bid),
            object_id: None,
            session_id: None,
        });
    }
    if let Some(oid) = object_id {
        return Ok(AxTarget::Node {
            node_id: None,
            backend_node_id: None,
            object_id: Some(oid),
            session_id: None,
        });
    }
    Err(Failure::from(EITHER))
}

pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    if matches!(method, "Accessibility.enable" | "Accessibility.disable") {
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    let (engine, frame_id, dom_next, sid_key) = {
        let mut guard = hub.lock().await;
        let dom_gen = guard.sessions.get(session).map(|s| s.dom_gen).unwrap_or(1);
        let page = page_of_mut(&mut guard, session)?;
        (
            page.engine_session.clone(),
            page.target_id.clone(),
            page.dom_next,
            format!("{session}:{dom_gen}"),
        )
    };

    let (req, root_only) = match method {
        "Accessibility.getFullAXTree" | "Accessibility.getRootAXNode" => {
            let root_only = method == "Accessibility.getRootAXNode";
            let depth = if root_only {
                Some(1)
            } else {
                optional_integer(params, "depth")?
            };
            let req_frame = optional_string(params, "frameId")?;
            let eff_frame = req_frame.unwrap_or(&frame_id).to_string();
            let child_frame_id = req_frame.filter(|f| *f != frame_id).map(str::to_string);
            (
                AxRequest {
                    target: AxTarget::Document { child_frame_id },
                    frame_id: eff_frame,
                    depth,
                    dom_next,
                    query: None,
                    require_cdp_dom: true,
                },
                root_only,
            )
        }
        "Accessibility.getPartialAXTree" => {
            let fetch_relatives = optional_boolean(params, "fetchRelatives")?.unwrap_or(true);
            let target = parse_node_target(params, Some(sid_key))?;
            (
                AxRequest {
                    target,
                    frame_id,
                    depth: Some(if fetch_relatives { -1 } else { 0 }),
                    dom_next,
                    query: None,
                    require_cdp_dom: true,
                },
                false,
            )
        }
        "Accessibility.queryAXTree" => {
            let want_name = optional_string(params, "accessibleName")?.map(str::to_string);
            let want_role = optional_string(params, "role")?.map(str::to_string);
            let has_target = params.get("nodeId").is_some()
                || params.get("backendNodeId").is_some()
                || params.get("objectId").is_some();
            let target = if has_target {
                parse_node_target(params, Some(sid_key))?
            } else {
                AxTarget::Document {
                    child_frame_id: None,
                }
            };
            (
                AxRequest {
                    target,
                    frame_id,
                    depth: Some(-1),
                    dom_next,
                    query: Some((want_name, want_role)),
                    require_cdp_dom: true,
                },
                false,
            )
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };

    let resp = run_ax(&engine, req).await?;
    {
        let mut guard = hub.lock().await;
        if let Ok(page) = page_of_mut(&mut guard, session) {
            if resp.dom_next > page.dom_next {
                page.dom_next = resp.dom_next;
            }
        }
    }
    let result = if root_only {
        json!({ "node": resp.nodes.into_iter().next().unwrap_or(Value::Null) })
    } else {
        json!({ "nodes": resp.nodes })
    };
    Ok(Out::from_frames(vec![ok(id, Some(session), result)]))
}
