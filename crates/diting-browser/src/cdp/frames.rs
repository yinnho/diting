//! Child iframe tracking, `Page.getFrameTree` child hierarchy, lifecycle
//! events (`Page.frameAttached` / `frameNavigated` / `frameDetached`), child
//! execution contexts, and frame-scoped evaluation wrappers.

use serde_json::{json, Value};

use super::params::{invalid, kinds, optional_string, string, Kind};
use super::{
    frame_of, local_of, ok, page_of, page_of_mut, security_origin, to_sessions, unique_id, Failure,
    Hub, Out, PageSlot, SharedHub, World,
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

/// Resolved execution metadata for a non-driver CDP isolated world.
#[derive(Clone, Debug)]
pub(super) struct IsoWorldExec {
    pub id: i64,
    pub scripts: Vec<(String, String)>,
    pub bindings: Vec<String>,
    pub nonce: String,
}

fn resolve_world_id(page: &PageSlot, params: &Value, include_object_id: bool) -> Option<i64> {
    if let Some(cid) = params
        .get("contextId")
        .or_else(|| params.get("executionContextId"))
        .and_then(Value::as_i64)
    {
        return Some(cid);
    }
    if let Some(ucid) = params.get("uniqueContextId").and_then(Value::as_str) {
        if let Some(w) = page.worlds.iter().find(|w| super::unique_id(w.id) == ucid) {
            return Some(w.id);
        }
    }
    if include_object_id {
        if let Some(oid) = params.get("objectId").and_then(Value::as_str) {
            if let Some(&wid) = page.object_worlds.get(oid) {
                return Some(wid);
            }
        }
    }
    None
}

/// Resolve the numeric executionContextId from `contextId`, `executionContextId`,
/// or `uniqueContextId` for console/event attribution.
pub(super) fn resolved_context_id(page: &PageSlot, params: &Value) -> Option<i64> {
    resolve_world_id(page, params, false).filter(|id| *id > 0)
}

/// Look up whether a requested `contextId` / `executionContextId` / `uniqueContextId`
/// / `objectId` belongs to a non-driver isolated world (main frame or child iframe).
pub(super) fn isolated_world_info(page: &PageSlot, params: &Value) -> Option<IsoWorldExec> {
    let ctx_id = resolve_world_id(page, params, true)?;
    let w = page.worlds.iter().find(|w| w.id == ctx_id)?;
    let name = w.name.as_deref()?;
    let scripts: Vec<(String, String)> = page
        .init_world_scripts
        .iter()
        .filter(|(owner, _, wn, _)| {
            wn == name
                && match &w.owner_session {
                    Some(os) => os == owner,
                    None => true,
                }
        })
        .map(|(owner, lid, _, src)| (format!("{owner}:{lid}"), src.clone()))
        .collect();
    let bindings: Vec<String> = page
        .bindings
        .iter()
        .filter_map(|(bname, (cid, wn))| {
            let matches_id = cid.is_some_and(|id| id == w.id);
            let matches_name = cid.is_none() && wn.as_deref() == Some(name);
            (matches_id || matches_name).then(|| bname.clone())
        })
        .collect();
    Some(IsoWorldExec {
        id: w.id,
        scripts,
        bindings,
        nonce: page.binding_nonce.clone(),
    })
}

/// Look up whether a requested `contextId` / `executionContextId` / `uniqueContextId`
/// belongs to a child iframe world on `page`.
pub(super) fn world_frame_id(page: &PageSlot, params: &Value) -> Option<String> {
    let ctx_id = resolve_world_id(page, params, false)?;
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
    super::url_origin(url).unwrap_or_else(|| "://".to_string())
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

const MAX_CHILD_FRAMES_PER_PAGE: usize = 256;
const MAX_WORLDS_PER_PAGE: usize = 512;
const MAX_WORLD_NAME_BYTES: usize = 256;

fn build_children<'a>(
    parent_id: &'a str,
    all: &'a [ChildFrame],
    depth: usize,
    visited: &mut std::collections::HashSet<&'a str>,
) -> Vec<Value> {
    if depth > 12 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in all {
        if f.parent_id != parent_id || !visited.insert(f.id.as_str()) {
            continue;
        }
        let kids = build_children(&f.id, all, depth + 1, visited);
        visited.remove(f.id.as_str());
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
    let mut visited = std::collections::HashSet::new();
    visited.insert(page.target_id.as_str());
    let kids = build_children(&page.target_id, &page.child_frames, 0, &mut visited);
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
        let debugger_active = page.v8_inspector.is_some()
            || guard
                .sessions
                .values()
                .any(|s| s.on(&page.target_id) && s.debugger_on);
        if page.child_frames.is_empty() && page.url != "about:blank" && !debugger_active {
            Some((page.engine_session.clone(), page.target_id.clone()))
        } else {
            return Ok(frame_tree_value(page));
        }
    };
    if let Some((engine, target_id)) = probe {
        if let Ok(val) = send_command(&engine, |reply| SessionCommand::EvalPrivileged {
            script: "(function(){ var c = globalThis.__diting_cdp; return c && typeof c.listFrames === 'function' ? c.listFrames() : []; })()".to_string(),
            timeout_ms: Some(1500),
            reply,
        })
        .await
        {
            if let Some(arr) = val.as_array() {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    for item in arr {
                        if page.child_frames.len() >= MAX_CHILD_FRAMES_PER_PAGE {
                            break;
                        }
                        let Some(fid) = item.get("frameId").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        if fid == target_id || page.child_frames.iter().any(|f| f.id == fid) {
                            continue;
                        }
                        let raw_parent = item.get("parentFrameId").and_then(Value::as_str).unwrap_or("");
                        let parent_id = if raw_parent.is_empty() || raw_parent == fid {
                            target_id.clone()
                        } else {
                            raw_parent.to_string()
                        };
                        let is_new_fid = fid.to_string();
                        page.child_frames.push(ChildFrame {
                            id: is_new_fid.clone(),
                            parent_id,
                            url: item.get("url").and_then(Value::as_str).unwrap_or("about:blank").to_string(),
                            name: item.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                            loader: 1,
                        });
                        let _ = ensure_child_worlds(page, &is_new_fid);
                    }
                }
            }
        }
    }
    let guard = hub.lock().await;
    Ok(frame_tree_value(page_of(&guard, session)?))
}

fn ensure_child_worlds(page: &mut PageSlot, fid: &str) -> Vec<(Option<String>, Value)> {
    let mut created = Vec::new();
    if page.worlds.len() < MAX_WORLDS_PER_PAGE
        && !page
            .worlds
            .iter()
            .any(|w| w.frame_id.as_deref() == Some(fid) && w.name.is_none())
    {
        let ctx_id = page.next_ctx;
        page.next_ctx += 1;
        page.worlds.push(World {
            id: ctx_id,
            name: None,
            frame_id: Some(fid.to_string()),
            owner_session: None,
        });
        if let Some(w) = page.worlds.last() {
            created.push((None, context_of(page, w)));
        }
    }
    let mut world_specs: Vec<(Option<String>, String)> = Vec::new();
    for (owner, _, wn) in &page.init_worlds {
        let spec = (Some(owner.clone()), wn.clone());
        if !world_specs.contains(&spec) {
            world_specs.push(spec);
        }
    }
    for w in &page.worlds {
        if w.frame_id.is_none() {
            if let Some(ref wn) = w.name {
                if !wn.is_empty() {
                    let spec = (w.owner_session.clone(), wn.clone());
                    if !world_specs.contains(&spec) {
                        world_specs.push(spec);
                    }
                }
            }
        }
    }
    for (owner_sess, wn) in world_specs {
        if page.worlds.len() >= MAX_WORLDS_PER_PAGE {
            break;
        }
        if !page.worlds.iter().any(|w| {
            w.frame_id.as_deref() == Some(fid)
                && w.name.as_deref() == Some(wn.as_str())
                && w.owner_session == owner_sess
        }) {
            let ctx_id = page.next_ctx;
            page.next_ctx += 1;
            page.worlds.push(World {
                id: ctx_id,
                name: Some(wn),
                frame_id: Some(fid.to_string()),
                owner_session: owner_sess.clone(),
            });
            if let Some(w) = page.worlds.last() {
                created.push((owner_sess, context_of(page, w)));
            }
        }
    }
    created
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
    if fid == target_id {
        return;
    }
    let raw_parent = payload
        .get("parentFrameId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let parent_id = if raw_parent.is_empty() || raw_parent == fid {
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
            let mut created_ctxs: Vec<(Option<String>, Value)> = Vec::new();
            if let Some(page) = hub.pages.get_mut(target_id) {
                if page.child_frames.len() < MAX_CHILD_FRAMES_PER_PAGE
                    && !page.child_frames.iter().any(|f| f.id == fid)
                {
                    page.child_frames.push(ChildFrame {
                        id: fid.to_string(),
                        parent_id: parent_id.clone(),
                        url,
                        name,
                        loader: 1,
                    });
                    newly_attached = true;
                    created_ctxs = ensure_child_worlds(page, fid);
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
                for (owner_sess, ctx_val) in created_ctxs {
                    to_sessions(
                        hub,
                        out,
                        local,
                        target_id,
                        |slot| {
                            slot.runtime_on
                                && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                        },
                        "Runtime.executionContextCreated",
                        || ctx_val.clone(),
                    );
                }
            }
        }
        "navigated" => {
            let mut newly_attached = false;
            let mut destroyed: Vec<(i64, Option<String>)> = Vec::new();
            let mut dispose_iso: Vec<i64> = Vec::new();
            let (engine_sess, frame_val, ctx_vals) = {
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
                        if page.child_frames.len() >= MAX_CHILD_FRAMES_PER_PAGE {
                            return;
                        }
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
                        destroyed.push((w.id, w.owner_session.clone()));
                        if w.name.is_some() {
                            dispose_iso.push(w.id);
                        }
                        false
                    } else {
                        true
                    }
                });
                page.object_frames.retain(|_, f| f != fid);
                if !destroyed.is_empty() {
                    page.object_worlds
                        .retain(|_, wid| !destroyed.iter().any(|(d, _)| d == wid));
                }
                let ctx_vals = ensure_child_worlds(page, fid);
                (
                    page.engine_session.clone(),
                    child_frame_object(&frame_clone),
                    ctx_vals,
                )
            };
            spawn_dispose_iso_worlds(engine_sess, dispose_iso);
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
            for (dead, owner_sess) in destroyed {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| {
                        slot.runtime_on
                            && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                    },
                    "Runtime.executionContextDestroyed",
                    || json!({ "executionContextId": dead, "executionContextUniqueId": super::unique_id(dead) }),
                );
            }
            let started_url = frame_val
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let started_loader = frame_val
                .get("loaderId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.page_on,
                "Page.frameStartedNavigating",
                || {
                    json!({
                        "frameId": fid,
                        "url": started_url,
                        "loaderId": started_loader,
                        "navigationType": "differentDocument",
                    })
                },
            );
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.page_on,
                "Page.frameNavigated",
                || json!({ "frame": frame_val, "type": "Navigation" }),
            );
            for (owner_sess, ctx_val) in ctx_vals {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| {
                        slot.runtime_on
                            && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                    },
                    "Runtime.executionContextCreated",
                    || ctx_val.clone(),
                );
            }
            let ts = super::now_secs();
            for stage in ["DOMContentLoaded", "load"] {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.page_on && slot.lifecycle_on,
                    "Page.lifecycleEvent",
                    || {
                        json!({
                            "frameId": fid,
                            "loaderId": started_loader,
                            "name": stage,
                            "timestamp": ts,
                        })
                    },
                );
            }
            to_sessions(
                hub,
                out,
                local,
                target_id,
                |slot| slot.page_on,
                "Page.frameStoppedLoading",
                || json!({ "frameId": fid }),
            );
            super::navigation::emit_deferred_load(hub, target_id, local, out);
        }
        "detached" => {
            fn collect_subtree(
                root: &str,
                frames: &[ChildFrame],
                visited: &mut std::collections::HashSet<String>,
                acc: &mut Vec<String>,
                depth: usize,
            ) {
                if depth >= 64 || !visited.insert(root.to_string()) {
                    return;
                }
                for child in frames {
                    if child.parent_id == root && !visited.contains(child.id.as_str()) {
                        collect_subtree(&child.id, frames, visited, acc, depth + 1);
                    }
                }
                if frames.iter().any(|f| f.id == root) {
                    acc.push(root.to_string());
                }
            }
            let mut detached_fids: Vec<String> = Vec::new();
            let mut destroyed: Vec<(i64, Option<String>)> = Vec::new();
            let mut dispose_iso: Vec<i64> = Vec::new();
            let mut engine_sess = None;
            if let Some(page) = hub.pages.get_mut(target_id) {
                let mut visited = std::collections::HashSet::new();
                collect_subtree(fid, &page.child_frames, &mut visited, &mut detached_fids, 0);
                if !detached_fids.is_empty() {
                    engine_sess = Some(page.engine_session.clone());
                    page.child_frames
                        .retain(|f| !detached_fids.iter().any(|d| d == &f.id));
                    page.worlds.retain(|w| {
                        if w.frame_id
                            .as_deref()
                            .is_some_and(|wf| detached_fids.iter().any(|d| d == wf))
                        {
                            destroyed.push((w.id, w.owner_session.clone()));
                            if w.name.is_some() {
                                dispose_iso.push(w.id);
                            }
                            false
                        } else {
                            true
                        }
                    });
                    page.object_frames
                        .retain(|_, f| !detached_fids.iter().any(|d| d == f));
                    if !destroyed.is_empty() {
                        page.object_worlds
                            .retain(|_, wid| !destroyed.iter().any(|(d, _)| d == wid));
                    }
                }
            }
            if let Some(eng) = engine_sess {
                spawn_dispose_iso_worlds(eng, dispose_iso);
            }
            for (dead, owner_sess) in destroyed {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| {
                        slot.runtime_on
                            && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                    },
                    "Runtime.executionContextDestroyed",
                    || json!({ "executionContextId": dead, "executionContextUniqueId": super::unique_id(dead) }),
                );
            }
            if !detached_fids.is_empty() {
                for dfid in &detached_fids {
                    to_sessions(
                        hub,
                        out,
                        local,
                        target_id,
                        |slot| slot.page_on,
                        "Page.frameDetached",
                        || json!({ "frameId": dfid, "reason": "remove" }),
                    );
                }
                super::navigation::emit_deferred_load(hub, target_id, local, out);
            }
        }
        _ => {}
    }
}

fn spawn_dispose_iso_worlds(engine: String, wids: Vec<i64>) {
    if wids.is_empty() {
        return;
    }
    let ids_lit = serde_json::to_string(&wids).unwrap_or_else(|_| "[]".into());
    let js = format!(
        "(function(){{\
            var __c = globalThis.__diting_cdp;\
            var __gw = __c && __c.iso_worlds;\
            var __wm = globalThis.__diting_iso_inits;\
            var __ids = {ids_lit};\
            for (var i = 0; i < __ids.length; i++) {{\
                var wid = __ids[i];\
                if (__c && typeof __c.disposeIsolatedWorld === 'function') {{\
                    try {{ __c.disposeIsolatedWorld(wid); }} catch (e) {{}}\
                }}\
                if (__gw) {{ try {{ delete __gw[wid]; }} catch (e) {{}} }}\
                if (__wm) {{ try {{ delete __wm[wid]; }} catch (e) {{}} }}\
            }}\
        }})()"
    );
    tokio::spawn(async move {
        let _ = crate::session::send_command(&engine, |reply| {
            crate::session::SessionCommand::EvalRemotePrivileged {
                script: js,
                await_promise: false,
                return_by_value: true,
                timeout_ms: Some(1500),
                reply,
            }
        })
        .await;
    });
}

fn child_init_prelude(init_scripts: &[(String, String)]) -> String {
    if init_scripts.is_empty() {
        return String::new();
    }
    let list: Vec<Value> = init_scripts
        .iter()
        .map(|(id, src)| json!([id, src]))
        .collect();
    let lit = serde_json::to_string(&list).unwrap_or_else(|_| "[]".into());
    format!(
        "var __inits = {lit};\
         var __done = __w.__diting_frame_inits || (__w.__diting_frame_inits = Object.create(null));\
         for (var __ii = 0; __ii < __inits.length; __ii++) {{\
             var __ik = __inits[__ii][0];\
             if (__done[__ik]) continue;\
             __done[__ik] = true;\
             try {{\
                 __c.evalInFrame(__w, __inits[__ii][1]);\
             }} catch (__ie) {{}}\
         }}"
    )
}

/// Wrap a `Runtime.evaluate` expression so it runs in the real child
/// `v8::Context` of child iframe `frame_id`.
pub(super) fn wrap_eval_for_frame(
    frame_id: &str,
    script: &str,
    init_scripts: &[(String, String)],
) -> String {
    let fid_lit = serde_json::to_string(frame_id).unwrap_or_else(|_| "\"\"".into());
    let script_lit = serde_json::to_string(script).unwrap_or_else(|_| "\"\"".into());
    let prelude = child_init_prelude(init_scripts);
    format!(
        "(function(){{\
            var __c = globalThis.__diting_cdp; var __f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
            if (!__f) throw new Error('Execution context was destroyed');\
            var __h = __c && __c.iframeHandles ? __c.iframeHandles(__f, true) : null;\
            var __d = (__h && __h.doc) || __f.contentDocument;\
            var __w = (__h && __h.win) || __f.contentWindow;\
            if (!__w || !__d) throw new Error('Execution context was destroyed');\
            __w.__diting_frame_id = {fid_lit};\
            {prelude}\
            var __prevWin = globalThis.__diting_current_win;\
            globalThis.__diting_current_win = __w;\
            try {{\
                return __c.evalInFrame(__w, {script_lit});\
            }} finally {{\
                globalThis.__diting_current_win = __prevWin;\
            }}\
        }})()"
    )
}

/// Wrap a `Runtime.callFunctionOn` `functionDeclaration` so it runs in the
/// real child `v8::Context` of child iframe `frame_id`.
pub(super) fn wrap_call_on_for_frame(
    frame_id: &str,
    declaration: &str,
    init_scripts: &[(String, String)],
) -> String {
    let fid_lit = serde_json::to_string(frame_id).unwrap_or_else(|_| "\"\"".into());
    let decl_lit = serde_json::to_string(declaration).unwrap_or_else(|_| "\"\"".into());
    let prelude = child_init_prelude(init_scripts);
    format!(
        "function(){{\
            var __c = globalThis.__diting_cdp; var __f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
            if (!__f) throw new Error('Execution context was destroyed');\
            var __h = __c && __c.iframeHandles ? __c.iframeHandles(__f, true) : null;\
            var __d = (__h && __h.doc) || __f.contentDocument;\
            var __w = (__h && __h.win) || __f.contentWindow;\
            if (!__w || !__d) throw new Error('Execution context was destroyed');\
            __w.__diting_frame_id = {fid_lit};\
            {prelude}\
            var __prevWin = globalThis.__diting_current_win;\
            globalThis.__diting_current_win = __w;\
            try {{\
                return __c.callInFrame(__w, {decl_lit}, this, arguments);\
            }} finally {{\
                globalThis.__diting_current_win = __prevWin;\
            }}\
        }}"
    )
}

pub(super) const ISOLATED_WORLD_HELPER: &str = "var __cdp = globalThis.__diting_cdp;\
    var __gw = __cdp.iso_worlds || (__cdp.iso_worlds = Object.create(null));\
    var __getIsoProto = function(id, hostWin) {\
        if (__gw[id]) return __gw[id];\
        var hw = hostWin || globalThis;\
        var isMain = (hw === globalThis);\
        var bag = Object.create(null);\
        var bound = Object.create(null);\
        var bi = (__cdp && __cdp.isoBuiltins) || globalThis.__diting_builtins;\
        var cw = isMain ? (__cdp && __cdp.isoCleanWin) : null;\
        var inNamed = false;\
        var isAllowed = function(p) {\
            if (typeof p !== 'string') return false;\
            if (p.indexOf('__diting') === 0) return false;\
            if (globalThis.__diting_bindings && globalThis.__diting_bindings[p]) return true;\
            return bi ? bi.has(p) : (p in hw);\
        };\
        var findDesc = function(obj, p) {\
            var cur = obj;\
            while (cur && cur !== Object.prototype) {\
                var d = Object.getOwnPropertyDescriptor(cur, p);\
                if (d) return d;\
                cur = Object.getPrototypeOf(cur);\
            }\
            return undefined;\
        };\
        var namedEl = function(t, p) {\
            if (inNamed || typeof p !== 'string' || !p || p.charCodeAt(0) === 95) return null;\
            var d = Object.prototype.hasOwnProperty.call(t, 'document') ? t.document : null;\
            if (!d || typeof d.getElementById !== 'function') return null;\
            inNamed = true;\
            try {\
                var el = d.getElementById(p);\
                return el || null;\
            } catch (e) { return null; } finally { inNamed = false; }\
        };\
        var wrapFn = function(p, v) {\
            if (typeof v === 'function' && !('prototype' in v) && !(p.length > 0 && p.charCodeAt(0) >= 65 && p.charCodeAt(0) <= 90)) {\
                return bound[p] || (bound[p] = v.bind(hw));\
            }\
            return v;\
        };\
        var protoProxy = new Proxy(bag, {\
            has: function(t, p) {\
                if (Object.prototype.hasOwnProperty.call(t, p)) return true;\
                if (typeof p === 'symbol') return (p in t);\
                if (isAllowed(p)) return true;\
                if (p in t) return true;\
                return namedEl(t, p) !== null;\
            },\
            get: function(t, p, receiver) {\
                if (Object.prototype.hasOwnProperty.call(t, p)) return t[p];\
                if (typeof p === 'symbol') return Reflect.get(t, p, receiver);\
                if (isAllowed(p)) {\
                    if (cw && Object.prototype.hasOwnProperty.call(cw, p)) {\
                        var cd = cw[p];\
                        if (cd.get) return cd.get.call(hw);\
                        return wrapFn(p, cd.value);\
                    }\
                    return wrapFn(p, Reflect.get(hw, p, hw));\
                }\
                if (p in t) return Reflect.get(t, p, receiver);\
                var nel = namedEl(t, p);\
                return nel !== null ? nel : undefined;\
            },\
            set: function(t, p, v, receiver) {\
                if (receiver && receiver !== protoProxy) {\
                    if (p === 'location' || p === 'name' || p === 'status') {\
                        var cd = cw && Object.prototype.hasOwnProperty.call(cw, p) ? cw[p] : findDesc(hw, p);\
                        if (cd && typeof cd.set === 'function') {\
                            cd.set.call(hw, v);\
                            return true;\
                        }\
                    }\
                    return Reflect.defineProperty(receiver, p, { value: v, writable: true, enumerable: true, configurable: true });\
                }\
                t[p] = v;\
                return true;\
            },\
            deleteProperty: function(t, p) {\
                delete t[p];\
                return true;\
            },\
            getOwnPropertyDescriptor: function(t, p) {\
                if (Object.prototype.hasOwnProperty.call(t, p)) return Object.getOwnPropertyDescriptor(t, p);\
                if (typeof p !== 'string' || !isAllowed(p)) return undefined;\
                var d = (cw && Object.prototype.hasOwnProperty.call(cw, p)) ? cw[p] : findDesc(hw, p);\
                if (!d) return undefined;\
                var val = d.get ? d.get.call(hw) : wrapFn(p, 'value' in d ? d.value : Reflect.get(hw, p, hw));\
                return { value: val, writable: true, enumerable: !!d.enumerable, configurable: true };\
            },\
            ownKeys: function(t) {\
                var out = Reflect.ownKeys(t);\
                if (bi) {\
                    var seen = new Set(out);\
                    bi.forEach(function(k) { if (!seen.has(k)) { seen.add(k); out.push(k); } });\
                }\
                return out;\
            }\
        });\
        bag.__hostWin = hw;\
        __gw[id] = protoProxy;\
        delete bag.__hostWin;\
        return protoProxy;\
    };";

fn iso_world_bindings_prelude(bindings: &[String], nonce: &str) -> String {
    if bindings.is_empty() {
        return String::new();
    }
    let list_lit = serde_json::to_string(bindings).unwrap_or_else(|_| "[]".into());
    let nonce_lit = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".into());
    format!(
        "if (__c && typeof __c.mintBinding === 'function') {{\
             var __wb = {list_lit};\
             for (var __bi = 0; __bi < __wb.length; __bi++) {{\
                 var __bn = __wb[__bi];\
                 if (!Object.prototype.hasOwnProperty.call(__isoProto, __bn)) {{\
                     var __bf = __c.mintBinding(__bn, {nonce_lit});\
                     if (typeof __bf === 'function') __isoProto[__bn] = __bf;\
                 }}\
             }}\
         }}"
    )
}

fn iso_world_init_prelude(world_id: i64, world_scripts: &[(String, String)]) -> String {
    if world_scripts.is_empty() {
        return String::new();
    }
    let list: Vec<Value> = world_scripts
        .iter()
        .map(|(id, src)| json!([id, src]))
        .collect();
    let lit = serde_json::to_string(&list).unwrap_or_else(|_| "[]".into());
    format!(
        "var __wdMap = globalThis.__diting_iso_inits || (globalThis.__diting_iso_inits = Object.create(null));\
         var __wd = __wdMap[{world_id}] || (__wdMap[{world_id}] = Object.create(null));\
         var __ws = {lit};\
         for (var __wi = 0; __wi < __ws.length; __wi++) {{\
             var __wk = __ws[__wi][0];\
             if (__wd[__wk]) continue;\
             __wd[__wk] = true;\
             try {{\
                 __c.evalIsolatedWorld({world_id}, __isoDoc, __isoProto, __ws[__wi][1]);\
             }} catch (__we) {{}}\
         }}"
    )
}

/// Wrap a `Runtime.evaluate` expression for an isolated world (main frame or
/// child iframe) backed by a real `BARE_CONTEXT_SNAPSHOT_INDEX` child
/// `v8::Context` so user globals and ES prototypes stay strictly isolated per
/// `(session, frame, worldName)` without `with(__iso)`.
pub(super) fn wrap_eval_for_isolated_world(
    frame_id: Option<&str>,
    iso: &IsoWorldExec,
    script: &str,
) -> String {
    let world_id = iso.id;
    let script_lit = serde_json::to_string(script).unwrap_or_else(|_| "\"\"".into());
    let bind_prelude = iso_world_bindings_prelude(&iso.bindings, &iso.nonce);
    let prelude = iso_world_init_prelude(world_id, &iso.scripts);
    if let Some(fid) = frame_id {
        let fid_lit = serde_json::to_string(fid).unwrap_or_else(|_| "\"\"".into());
        return format!(
            "(function(){{\
                var __c = globalThis.__diting_cdp; var __f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
                if (!__f) throw new Error('Execution context was destroyed');\
                var __h = __c && __c.iframeHandles ? __c.iframeHandles(__f, true) : null;\
                var __d = (__h && __h.doc) || __f.contentDocument;\
                var __w = (__h && __h.win) || __f.contentWindow;\
                if (!__w || !__d) throw new Error('Execution context was destroyed');\
                {ISOLATED_WORLD_HELPER}\
                var __isoProto = __getIsoProto({world_id}, __w);\
                var __isoDoc = __isoProto.document || __d;\
                {bind_prelude}\
                {prelude}\
                var __prevWin = globalThis.__diting_current_win;\
                var __prevIso = globalThis.__diting_current_iso_world;\
                globalThis.__diting_current_win = __w;\
                globalThis.__diting_current_iso_world = {world_id};\
                try {{\
                    return __c.evalIsolatedWorld({world_id}, __isoDoc, __isoProto, {script_lit});\
                }} finally {{\
                    globalThis.__diting_current_win = __prevWin;\
                    globalThis.__diting_current_iso_world = __prevIso;\
                }}\
            }})()"
        );
    }
    format!(
        "(function(){{\
            var __c = globalThis.__diting_cdp;\
            {ISOLATED_WORLD_HELPER}\
            var __isoProto = __getIsoProto({world_id}, globalThis);\
            var __isoDoc = null;\
            {bind_prelude}\
            {prelude}\
            var __prevIso = globalThis.__diting_current_iso_world;\
            globalThis.__diting_current_iso_world = {world_id};\
            try {{\
                return __c.evalIsolatedWorld({world_id}, __isoDoc, __isoProto, {script_lit});\
            }} finally {{\
                globalThis.__diting_current_iso_world = __prevIso;\
            }}\
        }})()"
    )
}

/// Wrap a `Runtime.callFunctionOn` declaration for an isolated world (main
/// frame or child iframe) backed by a real `BARE_CONTEXT_SNAPSHOT_INDEX` child
/// `v8::Context`.
pub(super) fn wrap_call_on_for_isolated_world(
    frame_id: Option<&str>,
    iso: &IsoWorldExec,
    declaration: &str,
) -> String {
    let world_id = iso.id;
    let decl_lit = serde_json::to_string(declaration).unwrap_or_else(|_| "\"\"".into());
    let bind_prelude = iso_world_bindings_prelude(&iso.bindings, &iso.nonce);
    let prelude = iso_world_init_prelude(world_id, &iso.scripts);
    if let Some(fid) = frame_id {
        let fid_lit = serde_json::to_string(fid).unwrap_or_else(|_| "\"\"".into());
        return format!(
            "function(){{\
                var __c = globalThis.__diting_cdp; var __f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
                if (!__f) throw new Error('Execution context was destroyed');\
                var __h = __c && __c.iframeHandles ? __c.iframeHandles(__f, true) : null;\
                var __d = (__h && __h.doc) || __f.contentDocument;\
                var __w = (__h && __h.win) || __f.contentWindow;\
                if (!__w || !__d) throw new Error('Execution context was destroyed');\
                {ISOLATED_WORLD_HELPER}\
                var __isoProto = __getIsoProto({world_id}, __w);\
                var __isoDoc = __isoProto.document || __d;\
                {bind_prelude}\
                {prelude}\
                var __prevWin = globalThis.__diting_current_win;\
                var __prevIso = globalThis.__diting_current_iso_world;\
                globalThis.__diting_current_win = __w;\
                globalThis.__diting_current_iso_world = {world_id};\
                try {{\
                    return __c.callIsolatedWorld({world_id}, __isoDoc, __isoProto, {decl_lit}, this, arguments);\
                }} finally {{\
                    globalThis.__diting_current_win = __prevWin;\
                    globalThis.__diting_current_iso_world = __prevIso;\
                }}\
            }}"
        );
    }
    format!(
        "function(){{\
            var __c = globalThis.__diting_cdp;\
            {ISOLATED_WORLD_HELPER}\
            var __isoProto = __getIsoProto({world_id}, globalThis);\
            var __isoDoc = null;\
            {bind_prelude}\
            {prelude}\
            var __prevIso = globalThis.__diting_current_iso_world;\
            globalThis.__diting_current_iso_world = {world_id};\
            try {{\
                return __c.callIsolatedWorld({world_id}, __isoDoc, __isoProto, {decl_lit}, this, arguments);\
            }} finally {{\
                globalThis.__diting_current_iso_world = __prevIso;\
            }}\
        }}"
    )
}

/// `Page.createIsolatedWorld`: session-scoped isolated world creation (or reuse
/// for the same `(session, frameId, worldName)`).
pub(super) async fn create_world(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let frame = string(params, "frameId")?;
    let name = optional_string(params, "worldName")?
        .unwrap_or("")
        .to_string();
    if name.len() > MAX_WORLD_NAME_BYTES {
        return Err(invalid("worldName exceeds maximum length"));
    }
    kinds(params, &[("grantUniveralAccess", Kind::Bool)])?;
    let mut hub = hub.lock().await;
    let local = local_of(&hub, session);
    let (ctx, created_new) = {
        let page = page_of_mut(&mut hub, session)?;
        let is_main = page.target_id == frame;
        let is_child = !is_main && page.child_frames.iter().any(|f| f.id == frame);
        if !is_main && !is_child {
            return Err(invalid("No frame for given id found"));
        }
        let target_fid = is_child.then(|| frame.to_string());
        let existing = page.worlds.iter().find(|w| {
            w.frame_id == target_fid
                && w.name.as_deref() == Some(name.as_str())
                && w.owner_session.as_deref() == Some(session)
        });
        if let Some(w) = existing {
            (w.id, false)
        } else {
            if page.worlds.len() >= MAX_WORLDS_PER_PAGE {
                return Err(Failure::from("Maximum isolated worlds reached"));
            }
            let ctx = page.next_ctx;
            page.next_ctx += 1;
            page.worlds.push(World {
                id: ctx,
                name: Some(name),
                frame_id: target_fid,
                owner_session: Some(session.to_string()),
            });
            (ctx, true)
        }
    };
    let mut out = Out::default();
    if created_new {
        let page = page_of(&hub, session)?;
        if let Some(params) = page.worlds.last().map(|world| context_of(page, world)) {
            to_sessions(
                &hub,
                &mut out,
                local,
                &page.target_id,
                |slot| slot.runtime_on && slot.id == session,
                "Runtime.executionContextCreated",
                || params.clone(),
            );
        }
    }
    out.frames
        .push(ok(id, Some(session), json!({ "executionContextId": ctx })));
    Ok(out)
}

/// New context ids for the worlds after a navigation, preserving names and
/// session ownership.
pub(super) fn renew_worlds(page: &mut PageSlot) {
    page.child_frames.clear();
    page.object_groups.clear();
    page.object_frames.clear();
    page.object_worlds.clear();
    page.worlds.retain(|world| world.frame_id.is_none());
    for world in &mut page.worlds {
        world.id = page.next_ctx;
        page.next_ctx += 1;
    }
    let init_worlds: Vec<(String, String)> = page
        .init_worlds
        .iter()
        .map(|(owner, _, w)| (owner.clone(), w.clone()))
        .collect();
    for (owner, wn) in init_worlds {
        if page.worlds.len() >= MAX_WORLDS_PER_PAGE {
            break;
        }
        if !page.worlds.iter().any(|w| {
            w.frame_id.is_none()
                && w.name.as_deref() == Some(wn.as_str())
                && w.owner_session.as_deref() == Some(owner.as_str())
        }) {
            let id = page.next_ctx;
            page.next_ctx += 1;
            page.worlds.push(World {
                id,
                name: Some(wn),
                frame_id: None,
                owner_session: Some(owner),
            });
        }
    }
}

#[cfg(test)]
mod round58_frame_tests {
    use super::*;

    #[test]
    fn round62_wrap_call_on_escapes_declaration_against_wrapper_breakout() {
        let hostile = "function(){}})(); globalThis.escaped = 1; //";
        let frame_js = wrap_call_on_for_frame("f1", hostile, &[]);
        let iso_exec = |id| IsoWorldExec {
            id,
            scripts: Vec::new(),
            bindings: Vec::new(),
            nonce: String::new(),
        };
        let iso_js = wrap_call_on_for_isolated_world(None, &iso_exec(2), hostile);
        let iso_child_js = wrap_call_on_for_isolated_world(Some("f1"), &iso_exec(3), hostile);
        for js in [&frame_js, &iso_js, &iso_child_js] {
            assert!(
                js.contains("__c.callInFrame(") || js.contains("__c.callIsolatedWorld("),
                "must compile declaration via native child-context bridge"
            );
            assert!(
                !js.contains("with (__iso)"),
                "isolated world must run in real child v8::Context without with(__iso)"
            );
            assert!(
                !js.contains("return (function(){}})();"),
                "raw declaration must not be spliced outside string literal"
            );
        }
    }

    #[test]
    fn build_children_breaks_cyclic_parent_graphs() {
        let frames = vec![
            ChildFrame {
                id: "f1".into(),
                parent_id: "root".into(),
                url: "about:blank".into(),
                name: String::new(),
                loader: 1,
            },
            ChildFrame {
                id: "f2".into(),
                parent_id: "f1".into(),
                url: "about:blank".into(),
                name: String::new(),
                loader: 1,
            },
            // Cycle back to f1 and self-parent f3.
            ChildFrame {
                id: "f1".into(),
                parent_id: "f2".into(),
                url: "about:blank".into(),
                name: String::new(),
                loader: 1,
            },
            ChildFrame {
                id: "f3".into(),
                parent_id: "f3".into(),
                url: "about:blank".into(),
                name: String::new(),
                loader: 1,
            },
        ];
        let mut visited = std::collections::HashSet::new();
        visited.insert("root");
        let kids = build_children("root", &frames, 0, &mut visited);
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0]["frame"]["id"], "f1");
        let grandkids = kids[0]["childFrames"].as_array().unwrap();
        assert_eq!(grandkids.len(), 1);
        assert_eq!(grandkids[0]["frame"]["id"], "f2");
        // Cycle back to f1 must be stopped by `visited`.
        assert!(grandkids[0].get("childFrames").is_none());
    }
}
