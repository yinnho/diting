//! `DOM.setNodeStackTracesEnabled`, `DOM.getNodeStackTraces`, and helper JS
//! for DOM search & ancestor-path publication.

use serde_json::{json, Value};

use super::params::{boolean, integer};
use super::runtime::{engine_failure, value_of, words, NODE_JS, VERDICT};
use super::{ok, page_of, session_msg, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "DOM.setNodeStackTracesEnabled" | "DOM.getNodeStackTraces"
    )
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
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
