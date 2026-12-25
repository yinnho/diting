//! Extended `DOM.*`, `Overlay.*`, `Runtime.awaitPromise` / `queryObjects`,
//! `IO.resolveBlob`, `Log.*`, `DOMDebugger.getEventListeners`, `Autofill.trigger`,
//! and `Audits.issueAdded` (QuirksMode / CSP) handlers.

use base64::Engine as _;
use serde_json::{json, Value};

use super::params::{optional_boolean, optional_string, string};
use super::{
    ack, deliver, loader_of, new_id, ok, page_of, session_msg, to_sessions, Failure, Out, SharedHub,
};
use crate::session::{send_command, SessionCommand};

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "DOM.highlightNode"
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
  if (u8.length > 64 * 1024 * 1024) {{
    return {{ tooLarge: true }};
  }}
  var chunks = [];
  for (var i = 0; i < u8.length; i += 32768) {{
    chunks.push(String.fromCharCode.apply(null, u8.subarray(i, i + 32768)));
  }}
  return {{ uuid: uuid, b64: btoa(chunks.join('')) }};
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
            if res_val
                .and_then(|v| v.get("tooLarge"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Err(Failure::from("Blob exceeds 64 MiB IO.resolveBlob limit"));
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
            const MAX_RESOLVED_BLOB_B64: usize = 88 * 1024 * 1024;
            const MAX_CONTEXT_BLOBS: usize = 256;
            const MAX_CONTEXT_BLOB_BYTES: usize = 128 * 1024 * 1024;
            if b64.len() > MAX_RESOLVED_BLOB_B64 {
                return Err(Failure::from("Blob exceeds 64 MiB IO.resolveBlob limit"));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap_or_default();
            let handle = format!("blob:{uuid}");
            let streams = {
                let mut guard = hub.lock().await;
                let ctx = page_of(&guard, session)?.context.clone();
                guard.context_blobs.entry(ctx).or_default().clone()
            };
            {
                let mut map = streams.lock().await;
                let existing_sz = map.get(&handle).map_or(0, |(b, _)| b.len());
                let total_sz: usize = map.values().map(|(b, _)| b.len()).sum();
                if (!map.contains_key(&handle) && map.len() >= MAX_CONTEXT_BLOBS)
                    || total_sz
                        .saturating_sub(existing_sz)
                        .saturating_add(bytes.len())
                        > MAX_CONTEXT_BLOB_BYTES
                {
                    return Err(Failure::from(
                        "Too many or too large resolved blobs in context",
                    ));
                }
                map.insert(handle, (bytes, 0));
            }
            out.frames.push(ok(id, on, json!({ "uuid": uuid })));
            Ok(out)
        }
        "Autofill.trigger" => {
            super::autofill::trigger(&hub, session, params).await?;
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}

/// Replay the current document's buffered `Audits.issueAdded` storage to a
/// newly enabled session (without broadcasting to other sessions). If the
/// current document is in quirks mode and has not yet recorded a
/// `QuirksModeIssue`, record it first.
pub(super) async fn enable_audits_and_replay(hub: &SharedHub, session: &str, out: &mut Out) {
    let (engine, target_id, url, loader, local, has_quirks) = {
        let guard = hub.lock().await;
        let Ok(page) = page_of(&guard, session) else {
            return;
        };
        let has_quirks = page
            .audit_issues
            .iter()
            .any(|i| i.get("code") == Some(&json!("QuirksModeIssue")));
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (
            page.engine_session.clone(),
            page.target_id.clone(),
            page.url.clone(),
            loader_of(page),
            local,
            has_quirks,
        )
    };
    if !has_quirks {
        if let Some(issue) = probe_quirks_issue(&engine, &url, &target_id, &loader).await {
            let mut guard = hub.lock().await;
            if let Some(page) = guard.pages.get_mut(&target_id) {
                if !page
                    .audit_issues
                    .iter()
                    .any(|i| i.get("code") == Some(&json!("QuirksModeIssue")))
                    && page.audit_issues.len() < 256
                {
                    page.audit_issues.push(issue);
                }
            }
        }
    }
    let guard = hub.lock().await;
    let Ok(page) = page_of(&guard, session) else {
        return;
    };
    let level = guard.level(Some(session));
    for issue in &page.audit_issues {
        super::deliver(
            &guard,
            out,
            local,
            (local, level.clone()),
            "Audits.issueAdded",
            json!({ "issue": issue }),
        );
    }
}

async fn probe_quirks_issue(
    engine: &str,
    url: &str,
    target_id: &str,
    loader: &str,
) -> Option<Value> {
    let compat = send_command(engine, |reply| SessionCommand::Eval {
        script: "(document.compatMode === 'BackCompat' || document.doctype === null) ? 'BackCompat' : (document.compatMode || '')".to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_str().map(str::to_string))
    .unwrap_or_default();
    (compat == "BackCompat").then(|| {
        json!({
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
        })
    })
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
    if let Some(issue) = probe_quirks_issue(&engine, &url, &target_id, &loader).await {
        let mut guard = hub.lock().await;
        if let Some(page) = guard.pages.get_mut(&target_id) {
            if page
                .audit_issues
                .iter()
                .any(|i| i.get("code") == Some(&json!("QuirksModeIssue")))
            {
                return;
            }
            page.audit_issues.push(issue.clone());
        }
        to_sessions(
            &guard,
            out,
            local,
            &target_id,
            |slot| slot.audits_on,
            "Audits.issueAdded",
            || json!({ "issue": issue.clone() }),
        );
    }
}

/// Emit `Audits.issueAdded` (`ContentSecurityPolicyIssue`) when the document's
/// `Content-Security-Policy` (HTTP header or `<meta http-equiv>`) restricts
/// `script-src` / `default-src` (without `'unsafe-inline'`) and an unnonced
/// inline `<script>` is present.
pub(super) async fn emit_csp_audit_if_needed(hub: &SharedHub, session: &str, out: &mut Out) {
    let (engine, target_id, local, header_csp) = {
        let guard = hub.lock().await;
        let Ok(page) = page_of(&guard, session) else {
            return;
        };
        if page.csp_issue_emitted {
            return;
        }
        let target_id = page.target_id.clone();
        let any_audits = guard.sessions.values().any(|s| {
            s.audits_on && matches!(&s.attached, super::Attached::Page(tid) if tid == &target_id)
        });
        if !any_audits {
            return;
        }
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (
            page.engine_session.clone(),
            target_id,
            local,
            page.main_csp.clone().unwrap_or_default(),
        )
    };
    let header_csp_lit = serde_json::to_string(&header_csp).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        r#"(function(){{
  var policies = [];
  var hdr = {header_csp_lit};
  if (hdr) policies.push(hdr);
  var metas = document.querySelectorAll ? document.querySelectorAll('meta[http-equiv]') : [];
  for (var m = 0; m < metas.length; m++) {{
    var eq = (metas[m].getAttribute('http-equiv') || '').toLowerCase();
    if (eq === 'content-security-policy') {{
      var c = metas[m].getAttribute('content') || '';
      if (c) policies.push(c);
    }}
  }}
  var restricts = false;
  var unsafeInline = "'un" + "safe-inline'";
  for (var p = 0; p < policies.length; p++) {{
    var low = policies[p].toLowerCase();
    if ((low.indexOf('script-src') !== -1 || low.indexOf('default-src') !== -1) && low.indexOf(unsafeInline) === -1) {{
      restricts = true;
      break;
    }}
  }}
  if (!restricts) return 0;
  var list = document.querySelectorAll ? document.querySelectorAll('script') : [];
  for (var i = 0; i < list.length; i++) {{
    var s = list[i];
    if (!s.getAttribute('src') && !s.getAttribute('nonce') && ((s.text || s.textContent || '').trim().length > 0)) {{
      return i + 2;
    }}
  }}
  return 0;
}})()"#
    );
    let violating_node_id = send_command(&engine, |reply| SessionCommand::Eval {
        script,
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_i64())
    .unwrap_or(0);
    if violating_node_id > 0 {
        let issue = json!({
            "code": "ContentSecurityPolicyIssue",
            "details": {
                "contentSecurityPolicyIssueDetails": {
                    "violatedDirective": "script-src-elem",
                    "isReportOnly": false,
                    "contentSecurityPolicyViolationType": "kInlineViolation",
                    "violatingNodeId": violating_node_id,
                    "frameAncestor": { "frameId": target_id },
                }
            }
        });
        let mut guard = hub.lock().await;
        if let Ok(page) = super::page_of_mut(&mut guard, session) {
            if page.csp_issue_emitted {
                return;
            }
            page.csp_issue_emitted = true;
            page.audit_issues.push(issue.clone());
        }
        to_sessions(
            &guard,
            out,
            local,
            &target_id,
            |slot| slot.audits_on,
            "Audits.issueAdded",
            || json!({ "issue": issue.clone() }),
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

/// `Page.bringToFront`: activate the session's page target and mark its
/// `document.visibilityState` as `"visible"` (demoting any previously active
/// target to `"hidden"`).
pub(super) async fn bring_to_front(
    hub: SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let mut out = Out::default();
    let (prev_engine, next_engine) = {
        let mut guard = hub.lock().await;
        let client = guard
            .sessions
            .get(session)
            .map(|s| s.client)
            .ok_or(Failure::UnknownSession)?;
        let target = page_of(&guard, session)?.target_id.clone();
        let prev_id = guard.active_target.replace(target.clone());
        guard.activation_order.retain(|tid| tid != &target);
        guard.activation_order.push(target.clone());
        let prev_eng = prev_id.as_deref().filter(|p| *p != target).and_then(|p| {
            let sc: Vec<(u64, Option<String>)> = guard
                .sessions
                .values()
                .filter(|s| s.on(p) && s.screencast_on)
                .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                .collect();
            for to in sc {
                deliver(
                    &guard,
                    &mut out,
                    client,
                    to,
                    "Page.screencastVisibilityChanged",
                    json!({ "visible": false }),
                );
            }
            guard.pages.get(p).map(|pg| pg.engine_session.clone())
        });
        let sc: Vec<(u64, Option<String>)> = guard
            .sessions
            .values()
            .filter(|s| s.on(&target) && s.screencast_on)
            .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
            .collect();
        for to in sc {
            deliver(
                &guard,
                &mut out,
                client,
                to,
                "Page.screencastVisibilityChanged",
                json!({ "visible": true }),
            );
        }
        let next_eng = guard.pages.get(&target).map(|pg| pg.engine_session.clone());
        (prev_eng, next_eng)
    };
    if let Some(eng) = prev_engine {
        set_page_visibility(&eng, false).await;
    }
    if let Some(eng) = next_engine {
        set_page_visibility(&eng, true).await;
    }
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}
