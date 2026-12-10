//! Extended `DOM.*`, `Overlay.*`, `Runtime.awaitPromise` / `queryObjects`,
//! `IO.resolveBlob`, `Log.*`, `DOMDebugger.getEventListeners`, `Autofill.trigger`,
//! and `Audits.issueAdded` (QuirksMode / CSP) handlers.

use base64::Engine as _;
use serde_json::{json, Value};

use super::params::{integer, optional_boolean, optional_integer, optional_string, string};
use super::{
    ack, loader_of, new_id, ok, page_of, session_msg, to_sessions, Failure, Out, SharedHub,
};
use crate::session::{send_command, SessionCommand};

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "DOM.moveTo"
            | "DOM.highlightNode"
            | "DOM.highlightRect"
            | "DOM.hideHighlight"
            | "CSS.getStyleSheetText"
            | "Overlay.enable"
            | "Overlay.disable"
            | "Runtime.awaitPromise"
            | "Runtime.queryObjects"
            | "IO.resolveBlob"
            | "Log.enable"
            | "Log.clear"
            | "Log.startViolationsReport"
            | "Log.stopViolationsReport"
            | "DOMDebugger.getEventListeners"
            | "DOMDebugger.setDOMBreakpoint"
            | "DOMDebugger.removeDOMBreakpoint"
            | "DOMDebugger.setEventListenerBreakpoint"
            | "DOMDebugger.removeEventListenerBreakpoint"
            | "DOMDebugger.setXHRBreakpoint"
            | "DOMDebugger.removeXHRBreakpoint"
            | "Autofill.trigger"
    )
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
        "Overlay.enable"
        | "Overlay.disable"
        | "DOM.highlightNode"
        | "DOM.highlightRect"
        | "DOM.hideHighlight"
        | "Log.stopViolationsReport" => Ok(ack(id, session)),
        "Log.enable" => {
            let mut out = Out::default();
            let replay = {
                let mut guard = hub.lock().await;
                let already = {
                    let slot = guard
                        .sessions
                        .get_mut(session)
                        .ok_or(Failure::UnknownSession)?;
                    let prev = slot.log_on;
                    slot.log_on = true;
                    prev
                };
                if already {
                    Vec::new()
                } else {
                    page_of(&guard, session)?
                        .log_entries
                        .lock()
                        .map(|entries| entries.clone())
                        .unwrap_or_default()
                }
            };
            for entry in replay {
                out.frames.push(super::event(
                    on,
                    "Log.entryAdded",
                    json!({ "entry": entry }),
                ));
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Log.clear" => {
            let guard = hub.lock().await;
            let page = page_of(&guard, session)?;
            if let Ok(mut entries) = page.log_entries.lock() {
                entries.clear();
            }
            Ok(ack(id, session))
        }
        "Log.startViolationsReport" => {
            let log_on = {
                let guard = hub.lock().await;
                guard
                    .sessions
                    .get(session)
                    .map(|s| s.log_on)
                    .unwrap_or(false)
            };
            if !log_on {
                return Err(Failure::from("Log is not enabled"));
            }
            if params.get("config").and_then(Value::as_array).is_none() {
                return Err(Failure::Invalid("Invalid parameters".to_string()));
            }
            Ok(ack(id, session))
        }
        "CSS.getStyleSheetText" => {
            let sheet_id = string(params, "styleSheetId")?;
            let idx: usize = sheet_id
                .strip_prefix("sheet-")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| Failure::from("No stylesheet with given id found"))?;
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let script = format!(
                "(function(){{\
                    var nodes = document.querySelectorAll ? document.querySelectorAll('style,link[rel=\"stylesheet\"]') : [];\
                    var el = nodes[{}];\
                    if (!el) return {{ err: 'No stylesheet with given id found' }};\
                    if (el.tagName === 'STYLE') return {{ text: el.textContent || '' }};\
                    return {{ text: '' }};\
                }})()",
                idx - 1
            );
            let val = send_command(&engine, |reply| SessionCommand::Eval {
                script,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| Failure::from(session_msg(err)))?;
            if let Some(err) = val.get("err").and_then(Value::as_str) {
                return Err(Failure::from(err));
            }
            let text = val
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Ok(Out::from_frames(vec![ok(id, on, json!({ "text": text }))]))
        }
        "DOM.moveTo" => {
            let node_id = integer(params, "nodeId")?;
            let target_id = integer(params, "targetNodeId")?;
            let before_id = optional_integer(params, "insertBeforeNodeId")?.unwrap_or(0);
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let script = format!(
                r#"(function(){{
  var dom = globalThis.__diting_cdp_dom;
  if (!dom || !dom.byFrontId) throw new Error('DOM not initialized');
  var src = dom.byFrontId({node_id});
  var dst = dom.byFrontId({target_id});
  if (!src || !dst) throw new Error('Could not find node with given id');
  var before = {before_id} > 0 ? dom.byFrontId({before_id}) : null;
  if (before && before.parentNode === dst) {{
    dst.insertBefore(src, before);
  }} else {{
    dst.appendChild(src);
  }}
  return dom.frontId(src);
}})()"#
            );
            let moved = send_command(&engine, |reply| SessionCommand::Eval {
                script,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| Failure::from(session_msg(err)))?;
            let out_id = moved.as_i64().unwrap_or(node_id);
            Ok(Out::from_frames(vec![ok(
                id,
                on,
                json!({ "nodeId": out_id }),
            )]))
        }
        "Runtime.awaitPromise" => {
            let promise_id = string(params, "promiseObjectId")?.to_string();
            let return_by_value = optional_boolean(params, "returnByValue")?.unwrap_or(false);
            let call_params = json!({
                "objectId": promise_id,
                "functionDeclaration": "function() { return this; }",
                "awaitPromise": true,
                "returnByValue": return_by_value,
            });
            let mut out = Out::default();
            let value = super::forward(
                hub,
                session,
                "Runtime.callFunctionOn",
                &call_params,
                &mut out,
            )
            .await?;
            out.frames.push(ok(id, on, value));
            Ok(out)
        }
        "Runtime.queryObjects" => {
            let proto_id = string(params, "prototypeObjectId")?.to_string();
            let object_group = optional_string(params, "objectGroup")?.map(str::to_string);
            let fn_decl = r#"function() {
  var proto = this;
  var found = [];
  var seen = new WeakSet();
  var queue = [window];
  var visited = 0;
  while (queue.length > 0 && visited < 4000) {
    var cur = queue.shift();
    if (!cur || (typeof cur !== 'object' && typeof cur !== 'function')) continue;
    try { if (seen.has(cur)) continue; seen.add(cur); } catch(e) { continue; }
    visited++;
    try {
      if (cur !== proto && Object.getPrototypeOf(cur) === proto) {
        found.push(cur);
      }
    } catch(e) {}
    try {
      var keys = Object.keys(cur);
      for (var i = 0; i < keys.length && i < 200; i++) {
        try {
          var v = cur[keys[i]];
          if (v && (typeof v === 'object' || typeof v === 'function') && !seen.has(v)) {
            queue.push(v);
          }
        } catch(e) {}
      }
    } catch(e) {}
  }
  return found;
}"#;
            let mut call_params = json!({
                "objectId": proto_id,
                "functionDeclaration": fn_decl,
                "returnByValue": false,
            });
            if let Some(g) = object_group {
                call_params["objectGroup"] = json!(g);
            }
            let mut out = Out::default();
            let value = super::forward(
                hub,
                session,
                "Runtime.callFunctionOn",
                &call_params,
                &mut out,
            )
            .await?;
            let objects = value.get("result").cloned().unwrap_or_else(|| json!({}));
            out.frames.push(ok(id, on, json!({ "objects": objects })));
            Ok(out)
        }
        "IO.resolveBlob" => {
            let object_id = string(params, "objectId")?.to_string();
            let candidate_uuid = new_id();
            let cand_lit = serde_json::to_string(&candidate_uuid).unwrap_or_else(|_| "\"\"".into());
            let fn_decl = format!(
                r#"async function() {{
  if (!this || typeof this.arrayBuffer !== 'function') {{
    return {{ notBlob: true }};
  }}
  var uuid = this.__diting_blob_uuid;
  if (!uuid) {{
    uuid = {cand_lit};
    try {{ Object.defineProperty(this, '__diting_blob_uuid', {{ value: uuid, enumerable: false, configurable: true }}); }} catch(e) {{}}
  }}
  var buf = await this.arrayBuffer();
  var u8 = new Uint8Array(buf);
  var s = '';
  for (var i = 0; i < u8.length; i++) s += String.fromCharCode(u8[i]);
  return {{ uuid: uuid, b64: btoa(s) }};
}}"#
            );
            let call_params = json!({
                "objectId": object_id,
                "functionDeclaration": fn_decl,
                "awaitPromise": true,
                "returnByValue": true,
            });
            let mut out = Out::default();
            let value = super::forward(
                hub.clone(),
                session,
                "Runtime.callFunctionOn",
                &call_params,
                &mut out,
            )
            .await?;
            let res_val = value.get("result").and_then(|r| r.get("value"));
            if res_val
                .and_then(|v| v.get("notBlob"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Err(Failure::from("Object id doesn't reference a Blob"));
            }
            let uuid = res_val
                .and_then(|v| v.get("uuid"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or(candidate_uuid);
            let b64 = res_val
                .and_then(|v| v.get("b64"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_default();
            let handle = format!("blob:{uuid}");
            let streams = {
                let mut guard = hub.lock().await;
                let ctx = page_of(&guard, session)?.context.clone();
                guard.context_blobs.entry(ctx).or_default().clone()
            };
            streams.lock().await.insert(handle, (bytes, 0));
            out.frames.push(ok(id, on, json!({ "uuid": uuid })));
            Ok(out)
        }
        "DOMDebugger.getEventListeners" => {
            let object_id = string(params, "objectId")?.to_string();
            let fn_decl = r#"function() {
  var list = (typeof window.__diting_getEventListeners === 'function')
    ? window.__diting_getEventListeners(this)
    : [];
  var out = [];
  for (var i = 0; i < list.length; i++) {
    var l = list[i];
    out.push({
      type: String(l.type || ''),
      useCapture: !!l.useCapture,
      passive: !!l.passive,
      once: !!l.once,
      scriptId: '0',
      lineNumber: 0,
      columnNumber: 0
    });
  }
  if (this && this.attributes) {
    for (var j = 0; j < this.attributes.length; j++) {
      var attr = this.attributes[j];
      if (attr && attr.name && attr.name.indexOf('on') === 0 && attr.name.length > 2) {
        out.push({
          type: attr.name.slice(2),
          useCapture: false,
          passive: false,
          once: false,
          scriptId: '0',
          lineNumber: 0,
          columnNumber: 0
        });
      }
    }
  }
  return out;
}"#;
            let call_params = json!({
                "objectId": object_id,
                "functionDeclaration": fn_decl,
                "returnByValue": true,
            });
            let mut out = Out::default();
            let value = super::forward(
                hub,
                session,
                "Runtime.callFunctionOn",
                &call_params,
                &mut out,
            )
            .await?;
            let listeners = value
                .get("result")
                .and_then(|r| r.get("value"))
                .cloned()
                .unwrap_or_else(|| json!([]));
            out.frames
                .push(ok(id, on, json!({ "listeners": listeners })));
            Ok(out)
        }
        "DOMDebugger.setDOMBreakpoint" | "DOMDebugger.removeDOMBreakpoint" => {
            let node_id = integer(params, "nodeId")?;
            let kind = string(params, "type")?;
            if !matches!(
                kind,
                "subtree-modified" | "attribute-modified" | "node-removed"
            ) {
                return Err(Failure::Invalid(format!(
                    "Invalid DOM breakpoint type: {kind}"
                )));
            }
            let mut guard = hub.lock().await;
            let page = super::page_of_mut(&mut guard, session)?;
            let key = (node_id, kind.to_string());
            if method == "DOMDebugger.setDOMBreakpoint" {
                page.dom_breakpoints.insert(key);
            } else {
                page.dom_breakpoints.remove(&key);
            }
            Ok(ack(id, session))
        }
        "DOMDebugger.setEventListenerBreakpoint" | "DOMDebugger.removeEventListenerBreakpoint" => {
            let event_name = string(params, "eventName")?.to_string();
            let target_name = optional_string(params, "targetName")?.map(str::to_string);
            let mut guard = hub.lock().await;
            let page = super::page_of_mut(&mut guard, session)?;
            let key = (event_name, target_name);
            if method == "DOMDebugger.setEventListenerBreakpoint" {
                page.event_breakpoints.insert(key);
            } else {
                page.event_breakpoints.remove(&key);
            }
            Ok(ack(id, session))
        }
        "DOMDebugger.setXHRBreakpoint" | "DOMDebugger.removeXHRBreakpoint" => {
            let url = string(params, "url")?.to_string();
            let mut guard = hub.lock().await;
            let page = super::page_of_mut(&mut guard, session)?;
            if method == "DOMDebugger.setXHRBreakpoint" {
                page.xhr_breakpoints.insert(url);
            } else {
                page.xhr_breakpoints.remove(&url);
            }
            Ok(ack(id, session))
        }
        "Autofill.trigger" => {
            let field_id = integer(params, "fieldId")?;
            let card = params.get("card").cloned().unwrap_or_else(|| json!({}));
            let card_json = serde_json::to_string(&card).unwrap_or_else(|_| "{}".to_string());
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let script = format!(
                r#"(function(){{
  var dom = window.__diting_dom;
  var el = dom && dom.byId ? dom.byId({field_id}) : null;
  var card = {card_json};
  if (el && el.tagName === 'INPUT') {{
    var ac = (el.getAttribute('autocomplete') || el.name || el.id || '').toLowerCase();
    var val = card.number || card.name || '';
    if (ac.indexOf('name') >= 0 && card.name) val = card.name;
    else if ((ac.indexOf('cvc') >= 0 || ac.indexOf('csc') >= 0) && card.cvc) val = card.cvc;
    else if (ac.indexOf('exp') >= 0 && card.expiryMonth && card.expiryYear) val = card.expiryMonth + '/' + card.expiryYear;
    el.value = String(val);
    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  }}
}})();"#
            );
            let _ = send_command(&engine, |reply| SessionCommand::Eval {
                script,
                timeout_ms: None,
                reply,
            })
            .await;
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}

/// Emit `Audits.issueAdded` (`QuirksModeIssue`) if `document.compatMode === 'BackCompat'`
/// and any session on this page has `Audits` enabled.
pub(super) async fn emit_quirks_audit_if_needed(hub: &SharedHub, session: &str, out: &mut Out) {
    let (engine, target_id, url, loader, local, any_audits) = {
        let guard = hub.lock().await;
        let Ok(page) = page_of(&guard, session) else {
            return;
        };
        let target_id = page.target_id.clone();
        let any_audits = guard.sessions.values().any(|s| {
            s.audits_on && matches!(&s.attached, super::Attached::Page(tid) if tid == &target_id)
        });
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (
            page.engine_session.clone(),
            target_id,
            page.url.clone(),
            loader_of(page),
            local,
            any_audits,
        )
    };
    if !any_audits {
        return;
    }
    let compat = send_command(&engine, |reply| SessionCommand::Eval {
        script: "(document.compatMode === 'BackCompat' || document.doctype === null) ? 'BackCompat' : (document.compatMode || '')".to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_str().map(str::to_string))
    .unwrap_or_default();
    if compat == "BackCompat" {
        let guard = hub.lock().await;
        to_sessions(
            &guard,
            out,
            local,
            &target_id,
            |slot| slot.audits_on,
            "Audits.issueAdded",
            || {
                json!({
                    "issue": {
                        "code": "QuirksModeIssue",
                        "details": {
                            "quirksModeIssueDetails": {
                                "isLimitedQuirksMode": false,
                                "documentNodeId": 1,
                                "url": url,
                                "frameId": target_id,
                                "loaderId": loader,
                            }
                        }
                    }
                })
            },
        );
    }
}

/// Emit `Audits.issueAdded` (`ContentSecurityPolicyIssue`) when the document's
/// `Content-Security-Policy` header restricts `script-src` (without `'unsafe-inline'`)
/// and an unnonced inline `<script>` is present.
pub(super) async fn emit_csp_audit_if_needed(hub: &SharedHub, session: &str, out: &mut Out) {
    let (engine, target_id, local, csp) = {
        let guard = hub.lock().await;
        let Ok(page) = page_of(&guard, session) else {
            return;
        };
        if page.csp_issue_emitted {
            return;
        }
        let Some(ref csp) = page.main_csp else {
            return;
        };
        let target_id = page.target_id.clone();
        let any_audits = guard.sessions.values().any(|s| {
            s.audits_on && matches!(&s.attached, super::Attached::Page(tid) if tid == &target_id)
        });
        if !any_audits {
            return;
        }
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (page.engine_session.clone(), target_id, local, csp.clone())
    };
    let lower = csp.to_ascii_lowercase();
    let allows_inline = lower.contains(concat!("'un", "safe-inline'"));
    let restricts_inline_script =
        (lower.contains("script-src") || lower.contains("default-src")) && !allows_inline;
    if !restricts_inline_script {
        return;
    }
    let has_inline = send_command(&engine, |reply| SessionCommand::Eval {
        script: r#"(function(){
  var list = document.querySelectorAll('script');
  for (var i = 0; i < list.length; i++) {
    var s = list[i];
    if (!s.getAttribute('src') && !s.getAttribute('nonce') && ((s.text || s.textContent || '').trim().length > 0)) {
      return true;
    }
  }
  return false;
})()"#
            .to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_bool())
    .unwrap_or(false);
    if has_inline {
        let mut guard = hub.lock().await;
        if let Ok(page) = super::page_of_mut(&mut guard, session) {
            if page.csp_issue_emitted {
                return;
            }
            page.csp_issue_emitted = true;
        }
        to_sessions(
            &guard,
            out,
            local,
            &target_id,
            |slot| slot.audits_on,
            "Audits.issueAdded",
            || {
                json!({
                    "issue": {
                        "code": "ContentSecurityPolicyIssue",
                        "details": {
                            "contentSecurityPolicyIssueDetails": {
                                "violatedDirective": "script-src",
                                "isReportOnly": false,
                                "contentSecurityPolicyViolationType": "kInlineViolation",
                                "frameAncestor": { "frameId": target_id },
                            }
                        }
                    }
                })
            },
        );
    }
}

pub(super) fn tab_info_of(page: &super::PageSlot) -> Value {
    json!({
        "targetId": format!("tab-{}", page.target_id),
        "type": "tab",
        "title": page.title,
        "url": page.url,
        "attached": true,
        "canAccessOpener": false,
        "browserContextId": page.context,
    })
}

pub(super) fn attach_tab(
    hub: &mut super::Hub,
    target: &str,
    client: u64,
    parent: Option<&str>,
    auto: bool,
    waiting: bool,
    out: &mut Out,
) -> Result<String, Failure> {
    let page = hub
        .pages
        .get(target)
        .ok_or_else(|| Failure::Invalid("No target with given id found".to_string()))?;
    let info = tab_info_of(page);
    let level = hub.level(parent);
    let mut slot = super::SessionSlot::new(
        client,
        super::Attached::Tab(target.to_string()),
        parent,
        auto,
        false,
    );
    slot.waiting_for_debugger = waiting;
    let sid = slot.id.clone();
    hub.sessions.insert(sid.clone(), slot);
    out.frames.push(super::event(
        level.as_deref(),
        "Target.attachedToTarget",
        json!({
            "sessionId": sid,
            "waitingForDebugger": waiting,
            "targetInfo": info,
        }),
    ));
    Ok(sid)
}

/// Evaluate a CDP `TargetFilter` array (`[{ type?, exclude? }, ...]`) for a
/// target type (`"page"`, `"tab"`, etc.). When no filter is supplied, `"page"`
/// is allowed and `"tab"` is excluded.
pub(super) fn filter_allows(params: &Value, kind: &str) -> bool {
    let Some(arr) = params.get("filter").and_then(Value::as_array) else {
        return kind == "page";
    };
    if arr.is_empty() {
        return kind == "page";
    }
    for entry in arr {
        let t = entry.get("type").and_then(Value::as_str);
        if t.is_none() || t == Some(kind) {
            return entry.get("exclude").and_then(Value::as_bool) != Some(true);
        }
    }
    false
}

/// Handle `Performance.enable`, `Performance.disable`, and
/// `Performance.setTimeDomain` with Chromium's per-session `timeDomain` rules.
pub(super) async fn handle_performance(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let parse_domain = |required: bool| -> Result<Option<&str>, Failure> {
        match params.get("timeDomain") {
            None | Some(Value::Null) if !required => Ok(None),
            Some(Value::String(s)) => {
                if matches!(s.as_str(), "timeTicks" | "threadTicks") {
                    Ok(Some(s.as_str()))
                } else {
                    Err(Failure::Invalid(
                        "Invalid time domain specification.".to_string(),
                    ))
                }
            }
            _ => Err(Failure::Invalid("Invalid parameters".to_string())),
        }
    };
    let mut guard = hub.lock().await;
    let slot = guard
        .sessions
        .get_mut(session)
        .ok_or(Failure::UnknownSession)?;
    match method {
        "Performance.enable" => {
            let requested = parse_domain(false)?;
            let target = requested.unwrap_or("timeTicks");
            if slot.perf_enabled && slot.perf_time_domain != target {
                return Err(Failure::from(
                    "Cannot change time domain while performance metrics collection is enabled.",
                ));
            }
            slot.perf_enabled = true;
            if let Some(dom) = requested {
                slot.perf_time_domain = dom.to_string();
            }
            Ok(ack(id, session))
        }
        "Performance.disable" => {
            slot.perf_enabled = false;
            Ok(ack(id, session))
        }
        "Performance.setTimeDomain" => {
            if slot.perf_enabled {
                return Err(Failure::from(
                    "Cannot set time domain while performance metrics collection is enabled.",
                ));
            }
            let domain = parse_domain(true)?.unwrap_or("timeTicks");
            slot.perf_time_domain = domain.to_string();
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

/// Update `document.visibilityState` / `document.hidden` on an engine session
/// to reflect foreground/background target activation.
pub(super) async fn set_page_visibility(engine: &str, visible: bool) {
    let state = if visible { "visible" } else { "hidden" };
    let hidden = if visible { "false" } else { "true" };
    let script = format!(
        "(function(){{ try {{ Object.defineProperty(document, 'visibilityState', {{ value: '{state}', configurable: true, enumerable: true }}); Object.defineProperty(document, 'hidden', {{ value: {hidden}, configurable: true, enumerable: true }}); document.dispatchEvent(new Event('visibilitychange')); }} catch (e) {{}} }})()"
    );
    let _ = send_command(engine, |reply| SessionCommand::Eval {
        script,
        timeout_ms: Some(1000),
        reply,
    })
    .await;
}
