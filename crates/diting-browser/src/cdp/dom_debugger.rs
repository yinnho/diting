//! `DOMDebugger` CDP domain: `getEventListeners`, `setDOMBreakpoint`,
//! `removeDOMBreakpoint`, `setEventListenerBreakpoint`,
//! `removeEventListenerBreakpoint`, `setXHRBreakpoint`, and
//! `removeXHRBreakpoint`.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use super::params::{integer, optional_boolean, optional_integer, optional_string, string};
use super::runtime::{
    DOM_HELPER_SENTINEL, VERDICT, dom_preamble, engine_failure, install_dom_helper,
};
use super::{Failure, Out, SharedHub, ack, ok, page_of, page_of_mut, session_msg};
use crate::session::{PageOp, SessionCommand, send_command};

static DOM_BP_SEQ: AtomicU64 = AtomicU64::new(1);

const HOOK_JS: &str = include_str!("dom_debugger_hook.js");
const INIT_SCRIPT_ID: &str = "__diting_dom_dbg_cfg";

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "DOMDebugger.getEventListeners"
            | "DOMDebugger.setDOMBreakpoint"
            | "DOMDebugger.removeDOMBreakpoint"
            | "DOMDebugger.setEventListenerBreakpoint"
            | "DOMDebugger.removeEventListenerBreakpoint"
            | "DOMDebugger.setXHRBreakpoint"
            | "DOMDebugger.removeXHRBreakpoint"
    )
}

/// Compute the merged active `DOMDebugger` configuration `(cfg, has_any, has_persistent)`
/// across all `Debugger.enable`d sessions currently attached to `target_id`.
pub(super) fn build_target_config(hub: &super::Hub, target_id: &str) -> (Value, bool, bool) {
    let mut slots: Vec<_> = hub
        .sessions
        .values()
        .filter(|s| s.on(target_id) && s.debugger_on)
        .collect();
    slots.sort_by(|a, b| {
        a.attach_seq
            .cmp(&b.attach_seq)
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut event_sessions = Vec::new();
    let mut xhr_sessions = Vec::new();
    let mut dom_sessions = Vec::new();

    for slot in slots {
        if !slot.event_breakpoints.is_empty() {
            let mut rules: Vec<Value> = slot
                .event_breakpoints
                .iter()
                .map(|(ev, tgt)| json!({ "ev": ev, "tgt": tgt }))
                .collect();
            rules.sort_by_key(ToString::to_string);
            event_sessions.push(json!({
                "sid": slot.id,
                "rules": rules,
            }));
        }
        if !slot.xhr_breakpoints.is_empty() {
            let patterns: Vec<&String> = slot.xhr_breakpoints.iter().collect();
            xhr_sessions.push(json!({
                "sid": slot.id,
                "patterns": patterns,
            }));
        }
        if !slot.dom_breakpoints.is_empty() && slot.dom_on {
            let mut bps: Vec<Value> = slot
                .dom_breakpoints
                .iter()
                .map(|((nid, kind), seq)| json!([nid, kind, seq]))
                .collect();
            bps.sort_by_key(|v| v.get(2).and_then(Value::as_u64).unwrap_or(0));
            dom_sessions.push(json!({
                "sid": slot.id,
                "domSid": format!("{}:{}", slot.id, slot.dom_gen),
                "includeWs": slot.dom_whitespace.unwrap_or(true),
                "docPublished": slot.dom_doc_published,
                "bps": bps,
            }));
        }
    }

    let has_persistent = !event_sessions.is_empty() || !xhr_sessions.is_empty();
    let has_any = has_persistent || !dom_sessions.is_empty();
    let cfg = json!({
        "frameId": target_id,
        "eventSessions": event_sessions,
        "xhrSessions": xhr_sessions,
        "domSessions": dom_sessions,
    });
    (cfg, has_any, has_persistent)
}

/// Synchronize active `DOMDebugger` breakpoints across all `Debugger.enable`d
/// sessions on `target_id` into the live page isolate (and register/remove the
/// cross-navigation init script for persistent EventListener / XHR breakpoints).
pub(super) async fn sync_target(hub: &SharedHub, target_id: &str) {
    let (engine, cfg, has_active, has_persistent_active) = {
        let mut guard = hub.lock().await;
        let (cfg, has_any, has_persistent) = build_target_config(&guard, target_id);
        let Some(page) = guard.pages.get_mut(target_id) else {
            return;
        };
        if !has_any && !has_persistent && !page.dom_debugger_synced {
            return;
        }
        let still_needs_cleanup_when_resumed = !has_any
            && !has_persistent
            && crate::session::pause_eval::is_normal_paused(&page.engine_session);
        page.dom_debugger_synced = has_any || has_persistent || still_needs_cleanup_when_resumed;
        (page.engine_session.clone(), cfg, has_any, has_persistent)
    };

    sync_engine(&engine, &cfg, has_active, has_persistent_active).await;
}

/// Apply a precomputed or empty `DOMDebugger` sync directly on `engine` (used
/// both by `sync_target` and by session detach cleanup).
pub(super) async fn sync_engine(
    engine: &str,
    cfg: &Value,
    has_active: bool,
    has_persistent_active: bool,
) {
    let cfg_lit = serde_json::to_string(cfg).unwrap_or_else(|_| "{}".to_string());
    let apply_js = if has_active {
        format!("(function(){{ var api = {HOOK_JS}; api.applyConfig({cfg_lit}); }})()")
    } else {
        format!(
            "(function(){{ if (globalThis.__diting_dom_dbg) globalThis.__diting_dom_dbg.applyConfig({cfg_lit}); }})()"
        )
    };
    let _ = send_command(engine, |reply| SessionCommand::EvalPrivileged {
        script: apply_js,
        timeout_ms: Some(2000),
        reply,
    })
    .await;

    let paused = crate::session::pause_eval::is_normal_paused(engine);
    if !paused {
        if has_persistent_active {
            let persistent_cfg = json!({
                "frameId": cfg.get("frameId").cloned().unwrap_or_else(|| json!("")),
                "eventSessions": cfg.get("eventSessions").cloned().unwrap_or_else(|| json!([])),
                "xhrSessions": cfg.get("xhrSessions").cloned().unwrap_or_else(|| json!([])),
                "domSessions": [],
            });
            let p_lit = serde_json::to_string(&persistent_cfg).unwrap_or_else(|_| "{}".to_string());
            let init_src =
                format!("(function(){{ var api = {HOOK_JS}; api.applyConfig({p_lit}); }})();");
            let _ = send_command(engine, |reply| SessionCommand::Page {
                op: PageOp::AddInitScript {
                    identifier: INIT_SCRIPT_ID.to_string(),
                    source: init_src,
                    run_immediately: false,
                },
                reply,
            })
            .await;
        } else {
            let _ = send_command(engine, |reply| SessionCommand::Page {
                op: PageOp::RemoveInitScript {
                    identifier: INIT_SCRIPT_ID.to_string(),
                },
                reply,
            })
            .await;
        }
    }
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
        "DOMDebugger.getEventListeners" => {
            let object_id = string(params, "objectId")?.to_string();
            let depth = optional_integer(params, "depth")?.unwrap_or(1);
            if depth == 0 || depth < -1 {
                return Err(Failure::Invalid(
                    "Invalid parameters: depth must be -1 or positive".to_string(),
                ));
            }
            let pierce = optional_boolean(params, "pierce")?.unwrap_or(false);
            let (engine, dom_next, source_group) = {
                let guard = hub.lock().await;
                let page = page_of(&guard, session)?;
                let prefix = format!("{session}:");
                let grp = page.object_groups.iter().find_map(|(k, ids)| {
                    k.strip_prefix(&prefix)
                        .filter(|_| ids.iter().any(|oid| oid == &object_id))
                        .map(str::to_string)
                });
                (page.engine_session.clone(), page.dom_next, grp)
            };
            let want_handlers = source_group.is_some();
            let dom_init = dom_preamble(&dom_next.to_string());
            let fn_decl = format!(
                r#"function() {{
  {dom_init}
  var pierce = {pierce};
  var wantHandlers = {want_handlers};
  var stash = wantHandlers ? (globalThis.__diting_tmp_ev_handlers = []) : null;
  var out = [];
  function collectOnTarget(cur) {{
    var list = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.getEventListeners === 'function')
      ? globalThis.__diting_cdp.getEventListeners(cur, pierce)
      : [];
    var isNode = !!(cur && typeof cur.nodeType === 'number');
    var bid = isNode ? dom.id(cur) : 0;
    var seenOnProp = Object.create(null);
    for (var i = 0; i < list.length; i++) {{
      var l = list[i];
      var t = String(l.type || '');
      if (l.onProp) seenOnProp[t] = true;
      var item = {{
        type: t,
        useCapture: !!l.useCapture,
        passive: !!l.passive,
        once: !!l.once,
        scriptId: String(l.scriptId || '0'),
        lineNumber: Number(l.lineNumber || 0),
        columnNumber: Number(l.columnNumber || 0)
      }};
      if (isNode) item.backendNodeId = bid;
      if (wantHandlers) {{
        item._hIdx = stash.length;
        stash.push(l.handler);
        item._oIdx = stash.length;
        stash.push(l.originalHandler);
      }}
      out.push(item);
    }}
    if (isNode && cur.nodeType === 1 && cur.attributes) {{
      for (var j = 0; j < cur.attributes.length; j++) {{
        var attr = cur.attributes[j];
        if (attr && attr.name && attr.name.indexOf('on') === 0 && attr.name.length > 2) {{
          var evName = attr.name.slice(2);
          if (seenOnProp[evName]) continue;
          seenOnProp[evName] = true;
          var hfn = null;
          try {{ hfn = cur['on' + evName]; }} catch (_) {{}}
          var entry = {{
            type: evName,
            useCapture: false,
            passive: false,
            once: false,
            scriptId: '0',
            lineNumber: 0,
            columnNumber: 0,
            backendNodeId: bid
          }};
          if (wantHandlers && typeof hfn === 'function') {{
            entry._hIdx = stash.length;
            stash.push(hfn);
            entry._oIdx = stash.length;
            stash.push(hfn);
          }}
          out.push(entry);
        }}
      }}
    }}
  }}
  var seenNodes = new Set();
  var walked = 0;
  var MAX_WALK = 16384;
  var MAX_OUT = 4096;
  function walk(cur, rem) {{
    if (!cur || walked >= MAX_WALK || out.length >= MAX_OUT) return;
    if (typeof cur === 'object') {{
      if (seenNodes.has(cur)) return;
      seenNodes.add(cur);
    }}
    walked++;
    collectOnTarget(cur);
    if (out.length >= MAX_OUT) return;
    if (typeof cur.nodeType !== 'number') return;
    if (rem !== -1 && rem <= 1) return;
    var nextRem = (rem === -1) ? -1 : (rem - 1);
    if (pierce && cur.nodeType === 1) {{
      var sr = cur.shadowRoot || cur._shadowRoot;
      if (sr) walk(sr, nextRem);
      if (cur.tagName === 'IFRAME' || cur.tagName === 'FRAME') {{
        try {{
          var __h = globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles ? globalThis.__diting_cdp.iframeHandles(cur) : null;
          var fd = cur.contentDocument || (__h && __h.doc);
          if (fd) walk(fd, nextRem);
        }} catch (_) {{}}
      }}
      if (cur.tagName === 'TEMPLATE' && cur.content) {{
        walk(cur.content, nextRem);
      }}
    }}
    if (cur.childNodes) {{
      for (var c = 0; c < cur.childNodes.length; c++) {{
        if (walked >= MAX_WALK || out.length >= MAX_OUT) break;
        walk(cur.childNodes[c], nextRem);
      }}
    }}
  }}
  walk(this, {depth});
  return {{
    listeners: out,
    stashLen: stash ? stash.length : 0,
    __next: dom.reg.backendNext
  }};
}}"#
            );
            let mut out = Out::default();
            let run_priv = |decl: &str| {
                let eng = engine.clone();
                let oid = object_id.clone();
                let d = decl.to_string();
                async move {
                    let (outcome, pre_info, _, _) =
                        send_command(&eng, |reply| SessionCommand::CallOnPrivileged {
                            args: crate::session::CallOnRequest {
                                declaration: d,
                                object_id: Some(oid.clone()),
                                arguments: Vec::new(),
                                by_value: false,
                                await_promise: false,
                                return_by_value: true,
                                timeout_ms: None,
                                receiver: Some(super::objects::handle_parts(&oid)),
                                arg_ids: Vec::new(),
                            },
                            reply,
                        })
                        .await
                        .map_err(|err| engine_failure(session_msg(err)))?;
                    super::runtime::eval_result(outcome, pre_info)
                }
            };
            let mut value = run_priv(&fn_decl).await?;
            let mut payload = value
                .get("result")
                .and_then(|r| r.get("value"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            if payload.get(VERDICT).and_then(Value::as_str) == Some(DOM_HELPER_SENTINEL) {
                install_dom_helper(&engine).await.map_err(engine_failure)?;
                value = run_priv(&fn_decl).await?;
                payload = value
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
            }
            if let Some(next_id) = payload.get("__next").and_then(Value::as_i64) {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session)
                    && next_id > page.dom_next
                {
                    page.dom_next = next_id;
                }
            }
            let mut listeners = payload
                .get("listeners")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            const MAX_LISTENER_STASH: usize = 4_096;
            let stash_len = (payload.get("stashLen").and_then(Value::as_u64).unwrap_or(0) as usize)
                .min(MAX_LISTENER_STASH);

            if let Some(group) = source_group {
                let mut minted_remotes: Vec<Option<Value>> = Vec::with_capacity(stash_len);
                for idx in 0..stash_len {
                    let mint_params = json!({
                        "objectId": object_id,
                        "functionDeclaration": format!("function() {{ return globalThis.__diting_tmp_ev_handlers ? globalThis.__diting_tmp_ev_handlers[{idx}] : undefined; }}"),
                        "returnByValue": false,
                        "objectGroup": group,
                    });
                    let minted = super::forward(
                        hub.clone(),
                        session,
                        "Runtime.callFunctionOn",
                        &mint_params,
                        &mut out,
                    )
                    .await
                    .ok()
                    .and_then(|v| v.get("result").cloned());
                    if let Some(ref rem) = minted {
                        hub.lock().await.record_object_ids(session, rem);
                    }
                    minted_remotes.push(minted);
                }
                let cleanup_params = json!({
                    "objectId": object_id,
                    "functionDeclaration": "function() { delete globalThis.__diting_tmp_ev_handlers; }",
                    "returnByValue": true,
                });
                let _ = super::forward(
                    hub.clone(),
                    session,
                    "Runtime.callFunctionOn",
                    &cleanup_params,
                    &mut out,
                )
                .await;

                for item in &mut listeners {
                    if let Some(obj) = item.as_object_mut() {
                        if let Some(h_idx) = obj.remove("_hIdx").and_then(|v| v.as_u64())
                            && let Some(Some(rem)) = minted_remotes.get(h_idx as usize)
                        {
                            obj.insert("handler".to_string(), rem.clone());
                        }
                        if let Some(o_idx) = obj.remove("_oIdx").and_then(|v| v.as_u64())
                            && let Some(Some(rem)) = minted_remotes.get(o_idx as usize)
                        {
                            obj.insert("originalHandler".to_string(), rem.clone());
                        }
                    }
                }
            }

            out.frames
                .push(ok(id, on, json!({ "listeners": listeners })));
            Ok(out)
        }
        "DOMDebugger.setDOMBreakpoint" | "DOMDebugger.removeDOMBreakpoint" => {
            let node_id = integer(params, "nodeId")?;
            let kind = string(params, "type")?;
            let (engine, target_id, dom_on, dom_gen) = {
                let guard = hub.lock().await;
                let slot = guard.sessions.get(session).ok_or(Failure::UnknownSession)?;
                let page = page_of(&guard, session)?;
                (
                    page.engine_session.clone(),
                    page.target_id.clone(),
                    slot.dom_on,
                    slot.dom_gen,
                )
            };
            if !dom_on {
                return Err(Failure::from("DOM agent is not enabled"));
            }
            let sid_lit = serde_json::to_string(&format!("{session}:{dom_gen}"))
                .unwrap_or_else(|_| "\"\"".to_string());
            let check_js = format!(
                "Boolean(globalThis.__diting_cdp && globalThis.__diting_cdp.dom && globalThis.__diting_cdp.dom.byFrontId({node_id}, {sid_lit}))"
            );
            let exists = send_command(&engine, |reply| SessionCommand::EvalPrivileged {
                script: check_js,
                timeout_ms: Some(2000),
                reply,
            })
            .await
            .map_err(|err| Failure::from(session_msg(err)))?
            .as_bool()
            .unwrap_or(false);
            if !exists {
                return Err(Failure::from("Could not find node with given id"));
            }
            if !matches!(
                kind,
                "subtree-modified" | "attribute-modified" | "node-removed"
            ) {
                return Err(Failure::Invalid(format!(
                    "Unknown DOM breakpoint type: {kind}"
                )));
            }
            {
                let mut guard = hub.lock().await;
                let slot = guard
                    .sessions
                    .get_mut(session)
                    .ok_or(Failure::UnknownSession)?;
                const MAX_DEBUGGER_BREAKPOINTS: usize = 256;
                let key = (node_id, kind.to_string());
                if method == "DOMDebugger.setDOMBreakpoint" {
                    if !slot.dom_breakpoints.contains_key(&key)
                        && slot.dom_breakpoints.len() >= MAX_DEBUGGER_BREAKPOINTS
                    {
                        return Err(Failure::from("Too many DOM breakpoints"));
                    }
                    let seq = DOM_BP_SEQ.fetch_add(1, Ordering::Relaxed);
                    slot.dom_breakpoints.insert(key, seq);
                } else {
                    slot.dom_breakpoints.remove(&key);
                }
            }
            sync_target(&hub, &target_id).await;
            Ok(ack(id, session))
        }
        "DOMDebugger.setEventListenerBreakpoint" | "DOMDebugger.removeEventListenerBreakpoint" => {
            let event_name = string(params, "eventName")?;
            if event_name.is_empty() {
                return Err(Failure::Invalid("Event name is empty".to_string()));
            }
            let target_name = optional_string(params, "targetName")?
                .filter(|s| !s.is_empty())
                .unwrap_or("*")
                .to_ascii_lowercase();
            let ev_low = event_name.to_ascii_lowercase();
            let target_id = {
                let mut guard = hub.lock().await;
                let target_id = page_of(&guard, session)?.target_id.clone();
                let slot = guard
                    .sessions
                    .get_mut(session)
                    .ok_or(Failure::UnknownSession)?;
                const MAX_DEBUGGER_BREAKPOINTS: usize = 256;
                let key = (ev_low, target_name);
                if method == "DOMDebugger.setEventListenerBreakpoint" {
                    if !slot.event_breakpoints.contains(&key)
                        && slot.event_breakpoints.len() >= MAX_DEBUGGER_BREAKPOINTS
                    {
                        return Err(Failure::from("Too many event listener breakpoints"));
                    }
                    slot.event_breakpoints.insert(key);
                } else {
                    slot.event_breakpoints.remove(&key);
                }
                target_id
            };
            sync_target(&hub, &target_id).await;
            Ok(ack(id, session))
        }
        "DOMDebugger.setXHRBreakpoint" | "DOMDebugger.removeXHRBreakpoint" => {
            let url = string(params, "url")?.to_string();
            let target_id = {
                let mut guard = hub.lock().await;
                let target_id = page_of(&guard, session)?.target_id.clone();
                let slot = guard
                    .sessions
                    .get_mut(session)
                    .ok_or(Failure::UnknownSession)?;
                const MAX_DEBUGGER_BREAKPOINTS: usize = 256;
                if method == "DOMDebugger.setXHRBreakpoint" {
                    if !slot.xhr_breakpoints.contains(&url)
                        && slot.xhr_breakpoints.len() >= MAX_DEBUGGER_BREAKPOINTS
                    {
                        return Err(Failure::from("Too many XHR breakpoints"));
                    }
                    slot.xhr_breakpoints.insert(url);
                } else {
                    slot.xhr_breakpoints.remove(&url);
                }
                target_id
            };
            sync_target(&hub, &target_id).await;
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}
