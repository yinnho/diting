//! Child iframe tracking, `Page.getFrameTree` child hierarchy, lifecycle
//! events (`Page.frameAttached` / `frameNavigated` / `frameDetached`), child
//! execution contexts, and frame-scoped evaluation wrappers.

use serde_json::{json, Value};

use super::{
    frame_of, page_of, page_of_mut, security_origin, to_sessions, unique_id, Failure, Hub, Out,
    PageSlot, SharedHub, World,
};
use crate::session::{send_command, SessionCommand};

/// Build a `Runtime.executionContextCreated` payload for either the main
/// frame or a child iframe world.
pub(super) fn context_of(page: &PageSlot, world: &World) -> Value {
    let is_default = world.name.is_none();
    let (fid, url) = match &world.frame_id {
        Some(child_id) => {
            let child_url = page
                .child_frames
                .iter()
                .find(|f| f.id == *child_id)
                .map(|f| f.url.as_str())
                .unwrap_or("about:blank");
            (child_id.as_str(), child_url)
        }
        None => (page.target_id.as_str(), page.url.as_str()),
    };
    json!({
        "context": {
            "id": world.id,
            "origin": security_origin(url),
            "name": world.name.clone().unwrap_or_default(),
            "uniqueId": unique_id(world.id),
            "auxData": {
                "isDefault": is_default,
                "type": if is_default { "default" } else { "isolated" },
                "frameId": fid,
            }
        }
    })
}

/// Look up whether a requested `contextId` / `executionContextId` belongs to a
/// child iframe world on `page`.
pub(super) fn world_frame_id(page: &PageSlot, params: &Value) -> Option<String> {
    let ctx_id = params
        .get("contextId")
        .or_else(|| params.get("executionContextId"))
        .and_then(Value::as_i64)?;
    page.worlds
        .iter()
        .find(|w| w.id == ctx_id)
        .and_then(|w| w.frame_id.clone())
}

/// Hidden console prefix emitted by `iframe_registry.js` on iframe
/// attach / navigate / detach. Intercepted in `page_side.rs` so it never
/// surfaces as a user `Runtime.consoleAPICalled` event.
pub(super) const FRAME_EVENT_PREFIX: &str = "\x00__diting_frame__:";

#[derive(Clone, Debug)]
pub(super) struct ChildFrame {
    pub id: String,
    pub parent_id: String,
    pub url: String,
    pub name: String,
    pub loader: u64,
}

fn origin_of(url: &str) -> String {
    if url.is_empty() || url == "about:blank" || url == "about:srcdoc" {
        return "://".to_string();
    }
    url::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "://".to_string())
}

pub(super) fn child_frame_object(f: &ChildFrame) -> Value {
    json!({
        "id": f.id,
        "parentId": f.parent_id,
        "loaderId": format!("{}-ldr{}", f.id, f.loader),
        "name": f.name,
        "url": f.url,
        "domainAndRegistry": "",
        "securityOrigin": origin_of(&f.url),
        "mimeType": "text/html",
        "adFrameStatus": { "adFrameType": "none" },
        "secureContextType": "Secure",
        "crossOriginIsolatedContextType": "NotIsolated",
        "gatedAPIFeatures": [],
    })
}

fn build_children(parent_id: &str, all: &[ChildFrame], depth: usize) -> Vec<Value> {
    if depth > 12 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in all {
        if f.parent_id != parent_id {
            continue;
        }
        let kids = build_children(&f.id, all, depth + 1);
        let mut node = json!({ "frame": child_frame_object(f) });
        if !kids.is_empty() {
            node["childFrames"] = Value::Array(kids);
        }
        out.push(node);
    }
    out
}

/// `Page.getFrameTree` response payload, including live `childFrames` when
/// any iframes are attached.
pub(super) fn frame_tree_value(page: &PageSlot) -> Value {
    let mut root = json!({ "frame": frame_of(page) });
    let kids = build_children(&page.target_id, &page.child_frames, 0);
    if !kids.is_empty() {
        root["childFrames"] = Value::Array(kids);
    }
    json!({ "frameTree": root })
}

/// `Page.getFrameTree` handler: if no child frames were recorded yet on a
/// loaded page (e.g. a static iframe created during `Target.createTarget`
/// before the push subscriber attached), pull the live list from JS once.
pub(super) async fn get_frame_tree(hub: SharedHub, session: &str) -> Result<Value, Failure> {
    let probe = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        if page.child_frames.is_empty() && page.url != "about:blank" {
            Some((page.engine_session.clone(), page.target_id.clone()))
        } else {
            return Ok(frame_tree_value(page));
        }
    };
    if let Some((engine, target_id)) = probe {
        if let Ok(val) = send_command(&engine, |reply| SessionCommand::Eval {
            script: "(function(){ return typeof globalThis.__diting_listFrames === 'function' ? globalThis.__diting_listFrames() : []; })()".to_string(),
            timeout_ms: Some(1500),
            reply,
        })
        .await
        {
            if let Some(arr) = val.as_array() {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    for item in arr {
                        let Some(fid) = item.get("frameId").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        if page.child_frames.iter().any(|f| f.id == fid) {
                            continue;
                        }
                        let raw_parent = item.get("parentFrameId").and_then(Value::as_str).unwrap_or("");
                        let parent_id = if raw_parent.is_empty() {
                            target_id.clone()
                        } else {
                            raw_parent.to_string()
                        };
                        page.child_frames.push(ChildFrame {
                            id: fid.to_string(),
                            parent_id,
                            url: item.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string(),
                            name: item.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                            loader: 1,
                        });
                    }
                }
            }
        }
    }
    let guard = hub.lock().await;
    Ok(frame_tree_value(page_of(&guard, session)?))
}

/// Process a `FRAME_EVENT_PREFIX` notification from JS (`attached` |
/// `navigated` | `detached`), updating `page.child_frames` + `page.worlds`
/// and emitting the corresponding CDP `Page.*` and `Runtime.*` events.
pub(super) fn handle_frame_event(
    hub: &mut Hub,
    local: u64,
    target_id: &str,
    payload: &Value,
    out: &mut Out,
) {
    let Some(kind) = payload.get("kind").and_then(Value::as_str) else {
        return;
    };
    let Some(fid) = payload
        .get("frameId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let raw_parent = payload
        .get("parentFrameId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let parent_id = if raw_parent.is_empty() {
        target_id.to_string()
    } else {
        raw_parent.to_string()
    };
    let url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("about:blank")
        .to_string();
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match kind {
        "attached" => {
            let mut newly_attached = false;
            if let Some(page) = hub.pages.get_mut(target_id) {
                if !page.child_frames.iter().any(|f| f.id == fid) {
                    page.child_frames.push(ChildFrame {
                        id: fid.to_string(),
                        parent_id: parent_id.clone(),
                        url,
                        name,
                        loader: 1,
                    });
                    newly_attached = true;
                }
            }
            if newly_attached {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.page_on,
                    "Page.frameAttached",
                    || json!({ "frameId": fid, "parentFrameId": parent_id }),
                );
            }
        }
        "navigated" => {
            let mut newly_attached = false;
            let mut destroyed_ids: Vec<i64> = Vec::new();
            let (frame_val, ctx_val) = {
                let Some(page) = hub.pages.get_mut(target_id) else {
                    return;
                };
                let frame_clone =
                    if let Some(existing) = page.child_frames.iter_mut().find(|f| f.id == fid) {
                        existing.parent_id = parent_id.clone();
                        existing.url = url;
                        existing.name = name;
                        existing.loader += 1;
                        existing.clone()
                    } else {
                        let cf = ChildFrame {
                            id: fid.to_string(),
                            parent_id: parent_id.clone(),
                            url,
                            name,
                            loader: 1,
                        };
                        page.child_frames.push(cf.clone());
                        newly_attached = true;
                        cf
                    };
                // Replace any previous worlds belonging to this child frame.
                page.worlds.retain(|w| {
                    if w.frame_id.as_deref() == Some(fid) {
                        destroyed_ids.push(w.id);
                        false
                    } else {
                        true
                    }
                });
                let ctx_id = page.next_ctx;
                page.next_ctx += 1;
                page.worlds.push(World {
                    id: ctx_id,
                    name: None,
                    frame_id: Some(fid.to_string()),
                });
                let ctx_val = page
                    .worlds
                    .last()
                    .map(|w| context_of(page, w))
                    .unwrap_or_default();
                (child_frame_object(&frame_clone), ctx_val)
            };
            if newly_attached {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.page_on,
                    "Page.frameAttached",
                    || json!({ "frameId": fid, "parentFrameId": parent_id }),
                );
            }
            for dead in destroyed_ids {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.runtime_on,
                    "Runtime.executionContextDestroyed",
                    || json!({ "executionContextId": dead }),
                );
            }
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.page_on,
                "Page.frameNavigated",
                || json!({ "frame": frame_val, "type": "Navigation" }),
            );
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.runtime_on,
                "Runtime.executionContextCreated",
                || ctx_val.clone(),
            );
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.page_on,
                "Page.frameStoppedLoading",
                || json!({ "frameId": fid }),
            );
        }
        "detached" => {
            let mut removed = false;
            let mut destroyed_ids: Vec<i64> = Vec::new();
            if let Some(page) = hub.pages.get_mut(target_id) {
                let before = page.child_frames.len();
                page.child_frames.retain(|f| f.id != fid);
                removed = page.child_frames.len() < before;
                page.worlds.retain(|w| {
                    if w.frame_id.as_deref() == Some(fid) {
                        destroyed_ids.push(w.id);
                        false
                    } else {
                        true
                    }
                });
            }
            for dead in destroyed_ids {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.runtime_on,
                    "Runtime.executionContextDestroyed",
                    || json!({ "executionContextId": dead }),
                );
            }
            if removed {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.page_on,
                    "Page.frameDetached",
                    || json!({ "frameId": fid, "reason": "remove" }),
                );
            }
        }
        _ => {}
    }
}

/// Wrap a `Runtime.evaluate` expression so it runs in the lexical scope of
/// child iframe `frame_id` (`window`, `document`, `self`, `location`, `frames`,
/// `parent`, `top`, `frameElement`, `globalThis`). Uses direct `eval(...)` so
/// closures created by Playwright's `UtilityScript` also capture the child
/// frame's `document`/`window`.
pub(super) fn wrap_eval_for_frame(frame_id: &str, script: &str) -> String {
    let fid_lit = serde_json::to_string(frame_id).unwrap_or_else(|_| "\"\"".into());
    let script_lit = serde_json::to_string(script).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{\
            var __f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({fid_lit});\
            if (!__f || !__f._iframeWin || !__f._iframeDoc) throw new Error('Execution context was destroyed');\
            var __w = __f._iframeWin, __d = __f._iframeDoc;\
            return (function(window, document, self, location, frames, parent, top, frameElement, globalThis){{\
                return eval({script_lit});\
            }}).call(__w, __w, __d, __w, __w.location, __w, __w.parent || globalThis, globalThis, __f, __w);\
        }})()"
    )
}

/// Wrap a `Runtime.callFunctionOn` `functionDeclaration` so it runs in the
/// lexical scope of child iframe `frame_id`.
pub(super) fn wrap_call_on_for_frame(frame_id: &str, declaration: &str) -> String {
    let fid_lit = serde_json::to_string(frame_id).unwrap_or_else(|_| "\"\"".into());
    format!(
        "function(){{\
            var __f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({fid_lit});\
            if (!__f || !__f._iframeWin || !__f._iframeDoc) throw new Error('Execution context was destroyed');\
            var __w = __f._iframeWin, __d = __f._iframeDoc;\
            var __fn = (function(window, document, self, location, frames, parent, top, frameElement, globalThis){{\
                return ({declaration});\
            }}).call(__w, __w, __d, __w, __w.location, __w, __w.parent || globalThis, globalThis, __f, __w);\
            return __fn.apply(this === globalThis ? __w : this, arguments);\
        }}"
    )
}
