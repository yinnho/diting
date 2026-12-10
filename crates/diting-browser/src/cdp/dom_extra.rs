//! `DOM.setNodeStackTracesEnabled`, `DOM.getNodeStackTraces`, and helper JS
//! for DOM search & ancestor-path publication.

use serde_json::{json, Value};

use super::params::{boolean, integer, optional_integer};
use super::runtime::{engine_failure, side_value, value_of, words, NODE_JS, VERDICT};
use super::{
    local_of, ok, page_of, page_of_mut, session_msg, side_frames, Failure, Out, SharedHub,
};
use crate::session::{send_command, SessionCommand};

pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "DOM.setNodeStackTracesEnabled" | "DOM.getNodeStackTraces" | "DOM.moveTo"
    )
}

/// Synchronously drain any pending `MutationObserver` DOM mutation records on
/// `engine` so `DOM.*` mutation events always precede the response to a
/// `Runtime.evaluate` or `Runtime.callFunctionOn` command.
pub(super) async fn flush_dom_mutations(
    hub: &SharedHub,
    engine: &str,
    local: u64,
    session: &str,
    params: &Value,
    out: &mut Out,
) {
    let Ok((_, _, calls, write_nav)) = send_command(engine, |reply| SessionCommand::EvalRemote {
        script: "(function(){ var d = globalThis.__diting_cdp_dom; if (d && d.reg && typeof d.reg.flushObs === 'function') d.reg.flushObs(); })()".to_string(),
        await_promise: false,
        return_by_value: true,
        timeout_ms: Some(1500),
        reply,
    })
    .await else {
        return;
    };
    if let Some(side) = side_value(calls, write_nav, params) {
        let mut guard = hub.lock().await;
        side_frames(&mut guard, local, session, &side, out);
    }
}

const STACK_HOOK_JS: &str = r#"(function(){
if (globalThis.__diting_stack_hooked) return;
globalThis.__diting_stack_hooked = true;
globalThis.__diting_stack_enabled = Object.create(null);
globalThis.__diting_node_stacks = Object.create(null);

function parseStack(raw) {
  var lines = String(raw || '').split('\n');
  var frames = [];
  for (var i = 1; i < lines.length; i++) {
    var ln = lines[i].trim();
    if (!ln.startsWith('at ')) continue;
    var body = ln.slice(3).trim();
    if (body.indexOf('__diting_stack_') !== -1) continue;
    var fn = '';
    var loc = body;
    var lp = body.lastIndexOf(' (');
    if (lp !== -1 && body.endsWith(')')) {
      fn = body.slice(0, lp).trim();
      loc = body.slice(lp + 2, -1);
    }
    var m = /^(.*):(\d+):(\d+)$/.exec(loc);
    var url = m ? m[1] : loc;
    var lineNo = m ? Math.max(0, parseInt(m[2], 10) - 1) : 0;
    var colNo = m ? Math.max(0, parseInt(m[3], 10) - 1) : 0;
    if (url === '<anonymous>') url = '';
    frames.push({
      functionName: fn,
      scriptId: '1',
      url: url,
      lineNumber: lineNo,
      columnNumber: colNo,
    });
  }
  return frames.length ? { callFrames: frames } : null;
}

function recordForActiveSessions(node, trace) {
  if (!node || !trace) return;
  var en = globalThis.__diting_stack_enabled;
  var maps = globalThis.__diting_node_stacks;
  for (var sid in en) {
    if (!en[sid]) continue;
    var wm = maps[sid] || (maps[sid] = new WeakMap());
    wm.set(node, trace);
  }
}

function hasAnyEnabled() {
  var en = globalThis.__diting_stack_enabled;
  for (var sid in en) { if (en[sid]) return true; }
  return false;
}

var origCreate = Document.prototype.createElement;
if (typeof origCreate === 'function') {
  Document.prototype.createElement = function __diting_stack_createElement() {
    var el = origCreate.apply(this, arguments);
    if (hasAnyEnabled()) {
      var tr = parseStack((new Error()).stack);
      recordForActiveSessions(el, tr);
    }
    return el;
  };
}

var ihDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML');
if (ihDesc && ihDesc.set) {
  var origSet = ihDesc.set;
  Object.defineProperty(Element.prototype, 'innerHTML', {
    configurable: true,
    enumerable: ihDesc.enumerable,
    get: ihDesc.get,
    set: function __diting_stack_innerHTML(val) {
      var enabled = hasAnyEnabled();
      var tr = enabled ? parseStack((new Error()).stack) : null;
      origSet.call(this, val);
      if (enabled && tr) {
        var stack = [this];
        while (stack.length) {
          var cur = stack.pop();
          if (cur !== this) recordForActiveSessions(cur, tr);
          if (cur.childNodes) {
            for (var i = 0; i < cur.childNodes.length; i++) stack.push(cur.childNodes[i]);
          }
        }
      }
    },
  });
}
})();"#;

pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let (engine, dom_next) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (page.engine_session.clone(), page.dom_next)
    };
    let sid_lit = serde_json::to_string(session).map_err(|e| Failure::from(e.to_string()))?;
    match method {
        "DOM.setNodeStackTracesEnabled" => {
            let enable = boolean(params, "enable")?;
            let script = format!(
                "{STACK_HOOK_JS}\
                 globalThis.__diting_stack_enabled[{sid_lit}] = {enable};\
                 if ({enable} && !globalThis.__diting_node_stacks[{sid_lit}]) {{\
                     globalThis.__diting_node_stacks[{sid_lit}] = new WeakMap();\
                 }}\
                 true;"
            );
            let _ = send_command(&engine, |reply| SessionCommand::EvalRemote {
                script,
                await_promise: false,
                return_by_value: true,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]))
        }
        "DOM.getNodeStackTraces" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    var wm = globalThis.__diting_node_stacks && globalThis.__diting_node_stacks[{sid_lit}];\
                    var tr = wm ? wm.get(node) : null;\
                    return tr ? {{ creation: tr }} : {{}};\
                }})()"
            );
            let (outcome, _, _, _) = send_command(&engine, |reply| SessionCommand::EvalRemote {
                script,
                await_promise: false,
                return_by_value: true,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            let val = value_of(&outcome).map_err(words)?;
            if val.get(VERDICT).and_then(Value::as_str) == Some("noFront") {
                return Err(Failure::from("Could not find node with given id"));
            }
            Ok(Out::from_frames(vec![ok(id, Some(session), val)]))
        }
        "DOM.moveTo" => {
            let node_id = integer(params, "nodeId")?;
            let target_id = integer(params, "targetNodeId")?;
            let insert_before = optional_integer(params, "insertBeforeNodeId")?;
            let (local, dom_gen) = {
                let guard = hub.lock().await;
                let local = local_of(&guard, session);
                let dom_gen = guard.sessions.get(session).map(|s| s.dom_gen).unwrap_or(1);
                (local, dom_gen)
            };
            let skey = format!("{session}:{dom_gen}");
            let skey_lit = serde_json::to_string(&skey).unwrap_or_else(|_| "\"\"".into());
            let before_lit = insert_before
                .map(|b| b.to_string())
                .unwrap_or_else(|| "null".to_string());
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {skey_lit});\
                    var target = dom.byFrontId({target_id}, {skey_lit});\
                    if (!node || !target) return {{ {VERDICT}: 'noFront' }};\
                    var before = {before_lit} !== null ? dom.byFrontId({before_lit}, {skey_lit}) : null;\
                    if ({before_lit} !== null && !before) return {{ {VERDICT}: 'noFront' }};\
                    try {{\
                        if (node.parentNode) node.parentNode.removeChild(node);\
                        target.insertBefore(node, before);\
                        dom.id(node);\
                        var newFid = dom.frontId(node);\
                        if (dom.reg.flushObs) dom.reg.flushObs();\
                        return {{ nodeId: newFid, __next: dom.reg.backendNext }};\
                    }} catch (e) {{ return {{ __err: String(e) }}; }}\
                }})()"
            );
            let (outcome, _, calls, write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemote {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let mut val = value_of(&outcome).map_err(words)?;
            if let Some(next_id) = val
                .as_object_mut()
                .and_then(|o| o.remove("__next"))
                .and_then(|v| v.as_i64())
            {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    if next_id > page.dom_next {
                        page.dom_next = next_id;
                    }
                }
            }
            if let Some(err) = val.get("__err").and_then(Value::as_str) {
                return Err(Failure::from(err.to_string()));
            }
            if val.get(VERDICT).and_then(Value::as_str) == Some("noFront") {
                return Err(Failure::from("Could not find node with given id"));
            }
            let mut out = Out::default();
            if let Some(side) = side_value(calls, write_nav, params) {
                let mut guard = hub.lock().await;
                side_frames(&mut guard, local, session, &side, &mut out);
            }
            out.frames.push(ok(id, Some(session), val));
            Ok(out)
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
