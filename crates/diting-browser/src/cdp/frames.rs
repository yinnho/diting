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
/// main-frame non-driver isolated world on `page`.
pub(super) fn isolated_world_id(page: &PageSlot, params: &Value) -> Option<i64> {
    let ctx_id = params
        .get("contextId")
        .or_else(|| params.get("executionContextId"))
        .and_then(Value::as_i64)?;
    page.worlds.iter().find_map(|w| {
        if w.id == ctx_id && w.frame_id.is_none() {
            let name = w.name.as_deref()?;
            if name.starts_with("__playwright") || name.starts_with("__puppeteer") {
                return None;
            }
            Some(w.id)
        } else {
            None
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

fn ensure_child_worlds(page: &mut PageSlot, fid: &str) -> Vec<Value> {
    let mut created = Vec::new();
    if !page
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
        });
        if let Some(w) = page.worlds.last() {
            created.push(context_of(page, w));
        }
    }
    let mut world_names: Vec<String> = Vec::new();
    for (_, _, wn) in &page.init_worlds {
        if !world_names.contains(wn) {
            world_names.push(wn.clone());
        }
    }
    for w in &page.worlds {
        if w.frame_id.is_none() {
            if let Some(ref wn) = w.name {
                if !wn.is_empty() && !world_names.contains(wn) {
                    world_names.push(wn.clone());
                }
            }
        }
    }
    for wn in world_names {
        if !page
            .worlds
            .iter()
            .any(|w| w.frame_id.as_deref() == Some(fid) && w.name.as_deref() == Some(wn.as_str()))
        {
            let ctx_id = page.next_ctx;
            page.next_ctx += 1;
            page.worlds.push(World {
                id: ctx_id,
                name: Some(wn),
                frame_id: Some(fid.to_string()),
            });
            if let Some(w) = page.worlds.last() {
                created.push(context_of(page, w));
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
            let mut created_ctxs: Vec<Value> = Vec::new();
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
                for ctx_val in created_ctxs {
                    to_sessions(
                        hub,
                        out,
                        local,
                        target_id,
                        |slot| slot.runtime_on,
                        "Runtime.executionContextCreated",
                        || ctx_val.clone(),
                    );
                }
            }
        }
        "navigated" => {
            let mut newly_attached = false;
            let mut destroyed_ids: Vec<i64> = Vec::new();
            let (frame_val, ctx_vals) = {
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
                let ctx_vals = ensure_child_worlds(page, fid);
                (child_frame_object(&frame_clone), ctx_vals)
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
            for ctx_val in ctx_vals {
                to_sessions(
                    hub,
                    out,
                    local,
                    target_id,
                    |slot| slot.runtime_on,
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
                super::navigation::emit_deferred_load(hub, target_id, local, out);
            }
        }
        _ => {}
    }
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
                 (function(window, document, self, location, frames, parent, top, frameElement, globalThis){{\
                     eval(__inits[__ii][1]);\
                 }}).call(__w, __w, __d, __w, __w.location, __w, __w.parent || globalThis, globalThis, __f, __w);\
             }} catch (__ie) {{}}\
         }}"
    )
}

/// Wrap a `Runtime.evaluate` expression so it runs in the lexical scope of
/// child iframe `frame_id` (`window`, `document`, `self`, `location`, `frames`,
/// `parent`, `top`, `frameElement`, `globalThis`). Uses direct `eval(...)` so
/// closures created by Playwright's `UtilityScript` also capture the child
/// frame's `document`/`window`.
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
            var __f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({fid_lit});\
            if (!__f) throw new Error('Execution context was destroyed');\
            if (!__f._iframeDoc || !__f._iframeWin) {{ try {{ void __f.contentDocument; }} catch (__e) {{}} try {{ void __f.contentWindow; }} catch (__e) {{}} }}\
            var __d = __f._iframeDoc || __f.contentDocument;\
            var __w = __f._iframeWin || __f.contentWindow;\
            if (!__w || !__d) throw new Error('Execution context was destroyed');\
            __w.__diting_frame_id = {fid_lit};\
            {prelude}\
            return (function(window, document, self, location, frames, parent, top, frameElement, globalThis){{\
                return eval({script_lit});\
            }}).call(__w, __w, __d, __w, __w.location, __w, __w.parent || globalThis, globalThis, __f, __w);\
        }})()"
    )
}

/// Wrap a `Runtime.callFunctionOn` `functionDeclaration` so it runs in the
/// lexical scope of child iframe `frame_id`.
pub(super) fn wrap_call_on_for_frame(
    frame_id: &str,
    declaration: &str,
    init_scripts: &[(String, String)],
) -> String {
    let fid_lit = serde_json::to_string(frame_id).unwrap_or_else(|_| "\"\"".into());
    let prelude = child_init_prelude(init_scripts);
    format!(
        "function(){{\
            var __f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({fid_lit});\
            if (!__f) throw new Error('Execution context was destroyed');\
            if (!__f._iframeDoc || !__f._iframeWin) {{ try {{ void __f.contentDocument; }} catch (__e) {{}} try {{ void __f.contentWindow; }} catch (__e) {{}} }}\
            var __d = __f._iframeDoc || __f.contentDocument;\
            var __w = __f._iframeWin || __f.contentWindow;\
            if (!__w || !__d) throw new Error('Execution context was destroyed');\
            __w.__diting_frame_id = {fid_lit};\
            {prelude}\
            var __fn = (function(window, document, self, location, frames, parent, top, frameElement, globalThis){{\
                return ({declaration});\
            }}).call(__w, __w, __d, __w, __w.location, __w, __w.parent || globalThis, globalThis, __f, __w);\
            return __fn.apply(this === globalThis ? __w : this, arguments);\
        }}"
    )
}

const ISOLATED_WORLD_HELPER: &str = "var __gw = globalThis.__diting_iso_worlds || (globalThis.__diting_iso_worlds = Object.create(null));\
    var __getIso = function(id) {\
        if (__gw[id]) return __gw[id];\
        var bag = Object.create(null);\
        var bound = Object.create(null);\
        var bi = globalThis.__diting_builtins;\
        var isAllowed = function(p) {\
            if (globalThis.__diting_bindings && globalThis.__diting_bindings[p]) return true;\
            return bi ? bi.has(p) : (p in globalThis);\
        };\
        var proxy;\
        proxy = new Proxy(bag, {\
            has: function(t, p) {\
                if (p === Symbol.unscopables || p === 'eval') return false;\
                if (p === 'window' || p === 'self' || p === 'globalThis') return true;\
                if (Object.prototype.hasOwnProperty.call(t, p)) return true;\
                return isAllowed(p);\
            },\
            get: function(t, p) {\
                if (p === 'window' || p === 'self' || p === 'globalThis') return proxy;\
                if (Object.prototype.hasOwnProperty.call(t, p)) return t[p];\
                if (!isAllowed(p)) return undefined;\
                var v = Reflect.get(globalThis, p, globalThis);\
                if (typeof v === 'function' && !('prototype' in v)) {\
                    return bound[p] || (bound[p] = v.bind(globalThis));\
                }\
                return v;\
            },\
            set: function(t, p, v) { t[p] = v; return true; },\
            deleteProperty: function(t, p) { delete t[p]; return true; },\
            defineProperty: function(t, p, d) { return Reflect.defineProperty(t, p, d); },\
            getOwnPropertyDescriptor: function(t, p) {\
                if (Object.prototype.hasOwnProperty.call(t, p)) return Object.getOwnPropertyDescriptor(t, p);\
                if (!isAllowed(p)) return undefined;\
                return Object.getOwnPropertyDescriptor(globalThis, p);\
            }\
        });\
        __gw[id] = proxy;\
        return proxy;\
    };";

/// Wrap a `Runtime.evaluate` expression for a main-frame isolated world so
/// user-defined globals stay strictly separated from the main world while
/// standard DOM/JS builtins delegate cleanly.
pub(super) fn wrap_eval_for_isolated_world(world_id: i64, script: &str) -> String {
    let script_lit = serde_json::to_string(script).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{\
            {ISOLATED_WORLD_HELPER}\
            var __iso = __getIso({world_id});\
            return (function(window, self, globalThis){{\
                with (__iso) {{ return eval({script_lit}); }}\
            }}).call(__iso, __iso, __iso, __iso);\
        }})()"
    )
}

/// Wrap a `Runtime.callFunctionOn` declaration for a main-frame isolated world.
pub(super) fn wrap_call_on_for_isolated_world(world_id: i64, declaration: &str) -> String {
    format!(
        "function(){{\
            {ISOLATED_WORLD_HELPER}\
            var __iso = __getIso({world_id});\
            var __fn = (function(window, self, globalThis){{\
                with (__iso) {{ return ({declaration}); }}\
            }}).call(__iso, __iso, __iso, __iso);\
            return __fn.apply(this === globalThis ? __iso : this, arguments);\
        }}"
    )
}
