//! The frames a page's own activity is told in: console calls, whether
//! they rode a navigation's reply or were pushed as the session drained
//! them, and the lifecycle a `document.write` rewrite fires. Split from
//! cdp/mod.rs when it crossed the god-file cap; behavior unchanged.

use serde_json::{json, Value};

use super::{lifecycle, loader_of, now_secs, runtime, to_sessions, Hub, Out};

/// Sentinel prefix used by `Runtime.addBinding` to ship binding calls through
/// the engine's existing console drain with zero extra `EvalRemote` calls.
pub(super) const BINDING_PREFIX: &str = "\u{0}__diting_binding__:";

/// Sentinel prefix used by `DOM.*` mutation observers to ship `DOM.*` events
/// through the engine's existing console drain with zero extra round-trips.
pub(super) const CDP_EVENT_PREFIX: &str = "\u{0}__diting_cdp_ev__:";

/// Hidden console prefix carrying typed JSON `args` for the immediately
/// following multi-arg `console.*` call.
const CONSOLE_ARGS_PREFIX: &str = "\u{0}__diting_cargs__:";

/// Console typed argument bridge so object/array `console.*` arguments
/// round-trip through CDP `Runtime.consoleAPICalled` / `jsonValue()`.
pub(super) const CONSOLE_ARGS_HOOK_JS: &str = r#"(function(){
var _emit = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventEmitter === 'function')
  ? globalThis.__diting_cdp.mintEventEmitter()
  : function() {};
var _cargs = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintCargsControl === 'function')
  ? globalThis.__diting_cdp.mintCargsControl()
  : null;
var _stringify = JSON.stringify;
var _parse = JSON.parse;
if (typeof console === 'object' && console && !globalThis.__diting_console_wrapped) {
  globalThis.__diting_console_wrapped = true;
  var _cMethods = ['log', 'info', 'warn', 'error', 'debug'];
  var _toRemoteArg = function(a) {
    if (a === undefined) return { type: 'undefined' };
    if (a === null) return { type: 'object', subtype: 'null', value: null };
    var t = typeof a;
    if (t === 'string' || t === 'boolean') return { type: t, value: a };
    if (t === 'number') {
      if (!isFinite(a) || Object.is(a, -0)) {
        var us = Object.is(a, -0) ? '-0' : String(a);
        return { type: 'number', unserializableValue: us, description: us };
      }
      return { type: 'number', value: a, description: String(a) };
    }
    if (t === 'object') {
      if (typeof a.nodeType === 'number') {
        return {
          type: 'object',
          subtype: 'node',
          description: a.tagName ? a.tagName.toLowerCase() : (a.nodeName || 'Node')
        };
      }
      var isArr = Array.isArray(a);
      var out = {
        type: 'object',
        className: isArr ? 'Array' : 'Object',
        description: isArr ? ('Array(' + a.length + ')') : 'Object'
      };
      if (isArr) out.subtype = 'array';
      try {
        var jsonText = _stringify(a);
        if (jsonText !== undefined) out.value = _parse(jsonText);
      } catch (e) {}
      return out;
    }
    return { type: t, description: String(a) };
  };
  for (var _ci = 0; _ci < _cMethods.length; _ci++) {
    (function(m) {
      var orig = console[m];
      if (typeof orig !== 'function') return;
      console[m] = function() {
        var isInternal = arguments.length === 1 && typeof arguments[0] === 'string' && arguments[0].charCodeAt(0) === 0;
        if (!isInternal && arguments.length > 0 && _cargs && _cargs.isOn()) {
          var arr = [];
          for (var j = 0; j < arguments.length; j++) arr.push(_toRemoteArg(arguments[j]));
          try {
            _emit('\x00__diting_cargs__:' + _stringify(arr));
          } catch (e) {}
          _cargs.set(false);
          try { return orig.apply(this, arguments); } finally { _cargs.set(true); }
        }
        return orig.apply(this, arguments);
      };
    })(_cMethods[_ci]);
  }
}
})();"#;

fn emit_internal_console(
    hub: &mut Hub,
    local: u64,
    target: &str,
    text: &str,
    default_ctx: i64,
    pending_args: &mut Option<Vec<Value>>,
    out: &mut Out,
) -> bool {
    if let Some(rest) = text.strip_prefix(CONSOLE_ARGS_PREFIX) {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(rest) {
            *pending_args = Some(arr);
        }
        return true;
    }
    if let Some(rest) = text.strip_prefix(super::frames::FRAME_EVENT_PREFIX) {
        if let Ok(payload) = serde_json::from_str::<Value>(rest) {
            super::frames::handle_frame_event(hub, local, target, &payload, out);
        }
        return true;
    }
    if let Some(rest) = text.strip_prefix(BINDING_PREFIX) {
        if let Ok(payload) = serde_json::from_str::<Value>(rest) {
            let expected_nonce = hub
                .pages
                .get(target)
                .map(|p| p.binding_nonce.as_str())
                .unwrap_or("");
            let got_nonce = payload.get("nonce").and_then(Value::as_str).unwrap_or("");
            if expected_nonce.is_empty() || got_nonce != expected_nonce {
                return true;
            }
            let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
            let body = payload.get("payload").and_then(Value::as_str).unwrap_or("");
            let call_frame_id = payload.get("frameId").and_then(Value::as_str);
            if !name.is_empty() {
                let ctx_id = hub
                    .pages
                    .get(target)
                    .and_then(|page| {
                        let (wanted_id, wanted) = page
                            .bindings
                            .get(name)
                            .map(|(id, w)| (*id, w.as_deref()))
                            .unwrap_or((None, None));
                        wanted_id
                            .filter(|cid| page.worlds.iter().any(|w| w.id == *cid))
                            .or_else(|| {
                                page.worlds
                                    .iter()
                                    .find(|w| {
                                        w.frame_id.as_deref() == call_frame_id
                                            && w.name.as_deref() == wanted
                                    })
                                    .or_else(|| {
                                        wanted.and_then(|wn| {
                                            page.worlds
                                                .iter()
                                                .find(|w| w.name.as_deref() == Some(wn))
                                        })
                                    })
                                    .or_else(|| {
                                        page.worlds
                                            .iter()
                                            .find(|w| w.frame_id.as_deref() == call_frame_id)
                                    })
                                    .map(|w| w.id)
                            })
                    })
                    .unwrap_or(default_ctx);
                to_sessions(
                    hub,
                    out,
                    local,
                    target,
                    |slot| slot.runtime_on && slot.bindings.contains(name),
                    "Runtime.bindingCalled",
                    || {
                        json!({
                            "name": name,
                            "payload": body,
                            "executionContextId": ctx_id,
                        })
                    },
                );
            }
        }
        return true;
    }
    if let Some(rest) = text.strip_prefix(CDP_EVENT_PREFIX) {
        if let Ok(payload) = serde_json::from_str::<Value>(rest) {
            if let (Some(method), Some(mut params)) = (
                payload.get("method").and_then(Value::as_str),
                payload.get("params").cloned(),
            ) {
                if let Some(next_id) = params
                    .as_object_mut()
                    .and_then(|o| o.remove("__next"))
                    .and_then(|v| v.as_i64())
                {
                    if let Some(page) = hub.pages.get_mut(target) {
                        if next_id > page.dom_next {
                            page.dom_next = next_id;
                        }
                    }
                }
                if method == "__diting_dom_storage" {
                    super::dom_storage::handle_storage_mutation(hub, local, target, &params, out);
                    return true;
                }
                if super::popup::maybe_handle(hub, target, method, &params) {
                    return true;
                }
                if method == "__diting_ws_cdata" {
                    let node_id = params.get("nodeId").and_then(Value::as_i64).unwrap_or(0);
                    let parent_id = params
                        .get("parentNodeId")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let prev_id = params
                        .get("previousNodeId")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let cdata = params
                        .get("characterData")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let was_ws = params
                        .get("wasWs")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let is_ws = params.get("isWs").and_then(Value::as_bool).unwrap_or(false);
                    let node_desc = params.get("node").cloned().unwrap_or(Value::Null);
                    let sids: Option<Vec<String>> =
                        params.get("__sids").and_then(Value::as_array).map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        });
                    let par_sids: Option<Vec<String>> =
                        params.get("__parSids").and_then(Value::as_array).map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        });
                    let targets: Vec<(u64, Option<String>, bool, String)> = hub
                        .sessions
                        .values()
                        .filter(|slot| slot.on(target) && slot.dom_on)
                        .map(|slot| {
                            (
                                slot.client,
                                hub.level(Some(&slot.id)),
                                slot.dom_whitespace == Some(true),
                                format!("{}:{}", slot.id, slot.dom_gen),
                            )
                        })
                        .collect();
                    for (client, level, all_ws, skey) in targets {
                        let has_node = sids.as_ref().is_none_or(|v| v.contains(&skey));
                        let has_par = par_sids.as_ref().is_none_or(|v| v.contains(&skey));
                        if all_ws {
                            if !has_node {
                                continue;
                            }
                            super::deliver(
                                hub,
                                out,
                                local,
                                (client, level),
                                "DOM.characterDataModified",
                                json!({ "nodeId": node_id, "characterData": cdata }),
                            );
                        } else if was_ws && !is_ws && parent_id > 0 && !node_desc.is_null() {
                            if !has_par {
                                continue;
                            }
                            super::deliver(
                                hub,
                                out,
                                local,
                                (client, level),
                                "DOM.childNodeInserted",
                                json!({ "parentNodeId": parent_id, "previousNodeId": prev_id, "node": node_desc }),
                            );
                        } else if !was_ws && is_ws && parent_id > 0 && node_id > 0 {
                            if !has_node {
                                continue;
                            }
                            super::deliver(
                                hub,
                                out,
                                local,
                                (client, level),
                                "DOM.childNodeRemoved",
                                json!({ "parentNodeId": parent_id, "nodeId": node_id }),
                            );
                        } else if !was_ws && !is_ws {
                            if !has_node {
                                continue;
                            }
                            super::deliver(
                                hub,
                                out,
                                local,
                                (client, level),
                                "DOM.characterDataModified",
                                json!({ "nodeId": node_id, "characterData": cdata }),
                            );
                        }
                    }
                    return true;
                }
                let sids_filter: Option<Vec<String>> = params
                    .as_object_mut()
                    .and_then(|o| o.remove("__sids"))
                    .and_then(|v| v.as_array().cloned())
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    });
                if method.starts_with("WebMCP.") {
                    super::webmcp::name_frames(&mut params, target);
                }
                if method == "Page.frameRequestedNavigation" && params.get("frameId").is_none() {
                    params["frameId"] = json!(target);
                }
                if !is_allowed_console_cdp_event(method) {
                    return true;
                }
                to_sessions(
                    hub,
                    out,
                    local,
                    target,
                    |slot| {
                        let domain_ok = if method.starts_with("Page.") {
                            slot.page_on
                        } else if method.starts_with("Network.") {
                            slot.network_on
                        } else if method.starts_with("Runtime.") {
                            slot.runtime_on
                        } else if method.starts_with("WebMCP.") {
                            slot.webmcp_on
                        } else if method.starts_with("DOM.") {
                            slot.dom_on
                        } else {
                            false
                        };
                        if !domain_ok {
                            return false;
                        }
                        if let Some(ref sids) = sids_filter {
                            let skey = format!("{}:{}", slot.id, slot.dom_gen);
                            return sids.contains(&skey);
                        }
                        true
                    },
                    method,
                    || params.clone(),
                );
            }
        }
        return true;
    }
    false
}

/// Explicit allowlist of CDP events that may ride the internal console bridge.
/// Blocks untrusted page scripts from forging privileged events such as
/// `Page.frameNavigated`, `Page.javascriptDialogOpening`, `Audits.*`, `Log.*`,
/// or `Runtime.executionContextCreated`.
pub(super) fn is_allowed_console_cdp_event(method: &str) -> bool {
    matches!(
        method,
        "Page.frameRequestedNavigation"
            | "Page.windowOpen"
            | "Page.screencastVisibilityChanged"
            | "Network.webSocketCreated"
            | "Network.webSocketWillSendHandshakeRequest"
            | "Network.webSocketHandshakeResponseReceived"
            | "Network.webSocketFrameSent"
            | "Network.webSocketFrameReceived"
            | "Network.webSocketFrameError"
            | "Network.webSocketClosed"
            | "Network.eventSourceMessageReceived"
            | "Network.requestWillBeSent"
            | "Network.responseReceived"
            | "Network.loadingFinished"
            | "Network.loadingFailed"
            | "Runtime.exceptionThrown"
            | "WebMCP.toolsAdded"
            | "WebMCP.toolsRemoved"
            | "WebMCP.toolInvoked"
            | "WebMCP.toolResponded"
            | "DOM.attributeModified"
            | "DOM.attributeRemoved"
            | "DOM.characterDataModified"
            | "DOM.childNodeCountUpdated"
            | "DOM.childNodeInserted"
            | "DOM.childNodeRemoved"
            | "DOM.documentUpdated"
            | "DOM.setChildNodes"
    )
}

/// [`side_frames`](super::side_frames) for a page already in hand — what
/// the push task has, there being no session whose command it answers.
/// `Runtime.consoleAPICalled` for calls that rode a navigation's reply,
/// told inside the navigation's own batch — after the new document's
/// contexts are announced, so the id they name is one the client knows
/// (Playwright drops the call otherwise). Attributed to the main world:
/// a document's own scripts run there.
pub(super) fn navigation_console_frames(
    hub: &mut Hub,
    local: u64,
    target: &str,
    calls: &[(String, String, String)],
    out: &mut Out,
) {
    if calls.is_empty() {
        return;
    }
    let context_id = hub
        .pages
        .get(target)
        .and_then(|page| {
            page.worlds
                .iter()
                .find(|world| world.name.is_none() && world.frame_id.is_none())
                .map(|world| world.id)
        })
        .unwrap_or(1);
    let timestamp = now_secs();
    let mut pending_args: Option<Vec<Value>> = None;
    for (level, text, _url) in calls {
        if emit_internal_console(hub, local, target, text, context_id, &mut pending_args, out) {
            continue;
        }
        let Some(kind) = runtime::console_type(level) else {
            continue;
        };
        let args = pending_args
            .take()
            .unwrap_or_else(|| vec![json!({ "type": "string", "value": text })]);
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.runtime_on,
            "Runtime.consoleAPICalled",
            || {
                json!({
                    "type": kind,
                    "args": args,
                    "executionContextId": context_id,
                    "timestamp": timestamp,
                    "stackTrace": { "callFrames": [] },
                })
            },
        );
    }
}

pub(super) fn page_side_frames(
    hub: &mut Hub,
    local: u64,
    target: &str,
    side: &Value,
    out: &mut Out,
) {
    let console = side
        .get("console")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let write_nav = side
        .get("writeNav")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if console.is_empty() && !write_nav {
        return;
    }
    let asked = side
        .get("contextId")
        .and_then(|v| v.as_i64())
        .filter(|id| *id > 0);
    // Page-triggered console calls (e.g. click handlers fired via
    // `Input.dispatchMouseEvent`) run in the main world — attributing them
    // to an isolated utility world causes Puppeteer to filter them out.
    let main_ctx_id = hub
        .pages
        .get(target)
        .and_then(|page| {
            page.worlds
                .iter()
                .find(|world| world.name.is_none() && world.frame_id.is_none())
                .or_else(|| page.worlds.first())
                .map(|world| world.id)
        })
        .unwrap_or(1);
    let context_id = asked.unwrap_or(main_ctx_id);
    let timestamp = now_secs();
    let mut pending_args: Option<Vec<Value>> = None;
    for call in console {
        let kind = call.get("type").and_then(|v| v.as_str()).unwrap_or("log");
        let text = call.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if emit_internal_console(
            hub,
            local,
            target,
            text,
            main_ctx_id,
            &mut pending_args,
            out,
        ) {
            continue;
        }
        let args = pending_args
            .take()
            .unwrap_or_else(|| vec![json!({ "type": "string", "value": text })]);
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.runtime_on,
            "Runtime.consoleAPICalled",
            || {
                json!({
                    "type": kind,
                    "args": args,
                    "executionContextId": context_id,
                    "timestamp": timestamp,
                    "stackTrace": { "callFrames": [] },
                })
            },
        );
    }
    if write_nav {
        let mut destroyed_worlds: Vec<(i64, Option<String>)> = Vec::new();
        let mut dispose_iso: Vec<i64> = Vec::new();
        let (loader, engine_sess) = {
            let Some(page) = hub.pages.get_mut(target) else {
                return;
            };
            page.child_frames.clear();
            page.object_frames.clear();
            let mut dead_child_wids = Vec::new();
            page.worlds.retain(|w| {
                if w.frame_id.is_some() {
                    dead_child_wids.push(w.id);
                    destroyed_worlds.push((w.id, w.owner_session.clone()));
                    if w.name.is_some() {
                        dispose_iso.push(w.id);
                    }
                    false
                } else {
                    true
                }
            });
            if !dead_child_wids.is_empty() {
                page.object_worlds
                    .retain(|_, wid| !dead_child_wids.contains(wid));
            }
            (loader_of(page), page.engine_session.clone())
        };
        if !dispose_iso.is_empty() {
            super::frames::spawn_dispose_iso_worlds(engine_sess, dispose_iso);
        }
        for (dead, owner_sess) in destroyed_worlds {
            to_sessions(
                hub,
                out,
                local,
                target,
                |slot| {
                    slot.runtime_on && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                },
                "Runtime.executionContextDestroyed",
                || json!({ "executionContextId": dead, "executionContextUniqueId": super::unique_id(dead) }),
            );
        }
        let event_of = |name: &str| lifecycle(target, &loader, name, timestamp);
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.lifecycle_on,
            "Page.lifecycleEvent",
            || event_of("DOMContentLoaded"),
        );
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.page_on,
            "Page.domContentEventFired",
            || json!({ "timestamp": timestamp }),
        );
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.lifecycle_on,
            "Page.lifecycleEvent",
            || event_of("load"),
        );
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.page_on,
            "Page.loadEventFired",
            || json!({ "timestamp": timestamp }),
        );
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.dom_on,
            "DOM.documentUpdated",
            || json!({}),
        );
    }
}

impl super::PageSlot {
    /// Construct a fresh page slot seeded with its initial main execution world
    /// (`base_ctx`) and default per-target state.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        owner: u64,
        target_id: String,
        engine_session: String,
        context: String,
        url: String,
        title: String,
        base_ctx: i64,
    ) -> Self {
        Self {
            owner,
            target_id,
            engine_session,
            context,
            url,
            unreachable_url: None,
            opener_id: None,
            opener_frame_id: None,
            can_access_opener: false,
            popup_id: None,
            ignore_cert_errors: false,
            pending_popup_url: None,
            title,
            loader: 1,
            announced: Default::default(),
            announced_order: Default::default(),
            request_extra_announced: Default::default(),
            response_extra_announced: Default::default(),
            announced_req_hops: Default::default(),
            announced_req_extra_hops: Default::default(),
            announced_resp_extra_hops: Default::default(),
            doc_rows: Default::default(),
            fetch: None,
            dialog: None,
            extra_headers: Default::default(),
            // The main world is there from the start, as in Chrome: a context
            // id names it before any session turns `Runtime` on.
            next_ctx: base_ctx + 1,
            dom_next: 1,
            worlds: vec![super::World {
                id: base_ctx,
                name: None,
                frame_id: None,
                owner_session: None,
            }],
            child_frames: Vec::new(),
            bindings: Default::default(),
            init_scripts: Vec::new(),
            init_worlds: Vec::new(),
            init_world_scripts: Vec::new(),
            native_intl: None,
            history_id_base: super::hub::alloc_history_id_base(),
            history_meta: Default::default(),
            object_groups: Default::default(),
            object_frames: Default::default(),
            object_worlds: Default::default(),
            dom_front_pushed: false,
            io_streams: std::sync::Arc::new(tokio::sync::Mutex::new(Default::default())),
            ignore_input_events: false,
            intercept_file_chooser: false,
            v8_inspector: None,
            main_csp: None,
            csp_issue_emitted: false,
            audit_issues: Vec::new(),
            manifest_cache: None,
            geolocation_script_id: None,
            file_chooser_script_id: None,
            touch_active: false,
            pending_xhr_hints: std::sync::Mutex::new(Default::default()),
            push_tx: None,
            mime_type: "text/html".to_string(),
            deferred_load_loader: None,
            parser_tail_loader: None,
            pause_kind: std::sync::Arc::new(std::sync::Mutex::new(None)),
            paused_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            resumed_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            log_entries: std::sync::Mutex::new(Vec::new()),
            binding_nonce: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
}

#[cfg(test)]
mod round63_tests {
    use super::is_allowed_console_cdp_event;

    #[test]
    fn round63_console_cdp_event_allowlist_blocks_forged_sensitive_events() {
        for allowed in [
            "Page.windowOpen",
            "Network.webSocketCreated",
            "Network.webSocketClosed",
            "Network.webSocketFrameSent",
            "Network.webSocketFrameReceived",
            "Network.eventSourceMessageReceived",
            "WebMCP.toolInvoked",
            "DOM.childNodeInserted",
            "DOM.childNodeRemoved",
            "DOM.attributeModified",
            "DOM.characterDataModified",
        ] {
            assert!(
                is_allowed_console_cdp_event(allowed),
                "{allowed} should be allowed"
            );
        }
        for forged in [
            "Page.frameNavigated",
            "Page.javascriptDialogOpening",
            "Page.fileChooserOpened",
            "Page.loadEventFired",
            "Audits.issueAdded",
            "Runtime.bindingCalled",
            "Runtime.executionContextCreated",
            "Target.attachedToTarget",
            "Log.entryAdded",
        ] {
            assert!(
                !is_allowed_console_cdp_event(forged),
                "forged console event {forged} must be rejected"
            );
        }
    }
}
