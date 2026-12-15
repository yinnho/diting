//! `DOM.*` tree/query/mutation commands, `CSS.getComputedStyleForNode`,
//! `CSS.getInlineStylesForNode`, and `DOMSnapshot.captureSnapshot`.
//!
//! Runs against the live page DOM via `SessionCommand::EvalRemote` / `CallOn`,
//! sharing `globalThis.__diting_cdp_dom` with `cdp/runtime.rs` so `nodeId` and
//! `backendNodeId` stay coherent across every `DOM.*` and `Accessibility.*`
//! command.

use serde_json::{json, Value};

use super::page_side::CDP_EVENT_PREFIX;
use super::params::{
    integer, kinds, number, optional_boolean, optional_integer, optional_string, string, texts,
    Kind,
};
use super::runtime::{
    dom_call, engine_failure, side_value, value_of, words, Refusal, EITHER, NODE_JS, VERDICT,
};
use super::{event, local_of, ok, page_of_mut, session_msg, side_frames, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

/// Every method routed to [`handle`] from `cdp/mod.rs`.
pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "DOM.getDocument"
            | "DOM.getFlattenedDocument"
            | "DOM.requestChildNodes"
            | "DOM.requestNode"
            | "DOM.pushNodesByBackendIdsToFrontend"
            | "DOM.setFileInputFiles"
            | "DOM.querySelector"
            | "DOM.querySelectorAll"
            | "DOM.getOuterHTML"
            | "DOM.setOuterHTML"
            | "DOM.getAttributes"
            | "DOM.setAttributeValue"
            | "DOM.setAttributesAsText"
            | "DOM.removeAttribute"
            | "DOM.removeNode"
            | "DOM.setNodeValue"
            | "DOM.setNodeName"
            | "DOM.focus"
            | "DOM.getNodeForLocation"
            | "DOM.getFrameOwner"
            | "DOM.performSearch"
            | "DOM.getSearchResults"
            | "DOM.discardSearchResults"
            | "CSS.enable"
            | "CSS.setStyleSheetText"
            | "CSS.getComputedStyleForNode"
            | "CSS.getInlineStylesForNode"
            | "CSS.getMatchedStylesForNode"
            | "DOMSnapshot.captureSnapshot"
    )
}

/// JS snippet installing a per-document `MutationObserver` once `DOM.getDocument`
/// or `DOM.getFlattenedDocument` has pushed the frontend tree. Ships `DOM.*`
/// mutation events through the engine's existing console drain (`CDP_EVENT_PREFIX`).
fn install_dom_observer_js(frame_lit: &str) -> String {
    let prefix_lit = serde_json::to_string(CDP_EVENT_PREFIX).unwrap_or_else(|_| "\"\"".into());
    format!(
        "if (!dom.reg.obs && typeof MutationObserver === 'function') {{\
            var _emit = console.debug.bind(console);\
            var _pfx = {prefix_lit};\
            var _send = function(m, p) {{ _emit(_pfx + JSON.stringify({{ method: m, params: p }})); }};\
            var _markTreePub = function(sid, n) {{\
                if (!n) return;\
                dom.markPub(sid, n, !!(n.childNodes && n.childNodes.length));\
                if (n.childNodes) {{ for (var ci = 0; ci < n.childNodes.length; ci++) _markTreePub(sid, n.childNodes[ci]); }}\
            }};\
            var _process = function(records) {{\
                for (var i = 0; i < records.length; i++) {{\
                    var rec = records[i];\
                    var t = rec.target;\
                    var tid = dom.reg.frontIds.get(t);\
                    if (!tid) continue;\
                    var sids = dom.publishedSids(t);\
                    if (rec.type === 'attributes') {{\
                        if (!sids.length) continue;\
                        var an = rec.attributeName;\
                        var hasNext = false, nextVal = null;\
                        for (var ni = i + 1; ni < records.length; ni++) {{\
                            if (records[ni].type === 'attributes' && records[ni].target === t && records[ni].attributeName === an) {{\
                                hasNext = true; nextVal = records[ni].oldValue; break;\
                            }}\
                        }}\
                        if (hasNext ? (nextVal !== null) : (t.hasAttribute && t.hasAttribute(an))) {{\
                            var aval = hasNext ? nextVal : (t.getAttribute(an) || '');\
                            _send('DOM.attributeModified', {{ nodeId: tid, name: an, value: aval, __sids: sids }});\
                        }} else {{\
                            _send('DOM.attributeRemoved', {{ nodeId: tid, name: an, __sids: sids }});\
                        }}\
                    }} else if (rec.type === 'characterData') {{\
                        var oldVal = rec.oldValue == null ? '' : String(rec.oldValue);\
                        var newVal = t.nodeValue == null ? '' : String(t.nodeValue);\
                        var wasWs = oldVal.trim() === '';\
                        var isWs = newVal.trim() === '';\
                        var par = t.parentNode;\
                        var parId = par ? (dom.reg.frontIds.get(par) || 0) : 0;\
                        var parSids = par ? dom.publishedSids(par) : sids;\
                        if (!sids.length && !parSids.length) continue;\
                        var pv = t.previousSibling;\
                        while (pv && dom.isWhitespaceText(pv)) pv = pv.previousSibling;\
                        var pvId = pv ? (dom.reg.frontIds.get(pv) || 0) : 0;\
                        var desc = (wasWs !== isWs) ? dom.describeTree(t, {frame_lit}, 0, false, true, undefined, true) : null;\
                        if (wasWs && !isWs) {{ for (var si = 0; si < parSids.length; si++) dom.markPub(parSids[si], t, false); }}\
                        _send('__diting_ws_cdata', {{ nodeId: tid, parentNodeId: parId, previousNodeId: pvId, characterData: newVal, wasWs: wasWs, isWs: isWs, node: desc, __sids: sids, __parSids: parSids }});\
                    }} else if (rec.type === 'childList') {{\
                        if (!sids.length) continue;\
                        var expSids = [], unexpSids = [];\
                        for (var si = 0; si < sids.length; si++) {{\
                            if (dom.isExp(sids[si], t)) expSids.push(sids[si]);\
                            else unexpSids.push(sids[si]);\
                        }}\
                        if (unexpSids.length) {{\
                            _send('DOM.childNodeCountUpdated', {{ nodeId: tid, childNodeCount: t.childNodes ? t.childNodes.length : 0, __sids: unexpSids }});\
                        }}\
                        if (expSids.length) {{\
                            for (var r = 0; r < rec.removedNodes.length; r++) {{\
                                var rn = rec.removedNodes[r];\
                                var rid = dom.reg.frontIds.get(rn);\
                                var preSet = dom.reg.preRemoved && dom.reg.preRemoved.get(rn);\
                                var rsids = [];\
                                if (rid) {{\
                                    for (var ei = 0; ei < expSids.length; ei++) {{\
                                        var esid = expSids[ei];\
                                        if (preSet && preSet.has(esid)) {{ preSet.delete(esid); continue; }}\
                                        if (dom.isPub(esid, rn)) rsids.push(esid);\
                                    }}\
                                }}\
                                if (rid && rsids.length) _send('DOM.childNodeRemoved', {{ parentNodeId: tid, nodeId: rid, __sids: rsids }});\
                            }}\
                            for (var a = 0; a < rec.addedNodes.length; a++) {{\
                                var added = rec.addedNodes[a];\
                                var prev = added.previousSibling;\
                                var prevId = prev ? (dom.reg.frontIds.get(prev) || 0) : 0;\
                                var desc = dom.describeTree(added, {frame_lit}, -1, false, true);\
                                for (var ei = 0; ei < expSids.length; ei++) _markTreePub(expSids[ei], added);\
                                _send('DOM.childNodeInserted', {{ parentNodeId: tid, previousNodeId: prevId, node: desc, __sids: expSids }});\
                            }}\
                        }}\
                    }}\
                }}\
            }};\
            dom.reg.flushObs = function() {{\
                if (!dom.reg.obs) return;\
                var recs = dom.reg.obs.takeRecords();\
                if (recs && recs.length) _process(recs);\
            }};\
            dom.reg.processRecords = _process;\
            dom.reg.obs = new MutationObserver(_process);\
            try {{\
                dom.reg.obs.observe(document, {{ attributes: true, attributeOldValue: true, childList: true, characterData: true, characterDataOldValue: true, subtree: true }});\
            }} catch (e) {{}}\
            if (!globalThis.__diting_doc_open_hooked && typeof Document !== 'undefined' && typeof Document.prototype.open === 'function') {{\
                globalThis.__diting_doc_open_hooked = true;\
                var _origOpen = Document.prototype.open;\
                Document.prototype.open = function() {{\
                    var r = _origOpen.apply(this, arguments);\
                    if (this === document) {{\
                        var cur = globalThis.__diting_cdp_dom;\
                        if (cur && cur.reg) {{\
                            globalThis.__diting_cdp_front_next = Math.max(globalThis.__diting_cdp_front_next || 1, cur.reg.frontNext || 1);\
                            globalThis.__diting_cdp_backend_next = Math.max(globalThis.__diting_cdp_backend_next || 1, cur.reg.backendNext || 1);\
                        }}\
                        globalThis.__diting_cdp_dom = null;\
                        _send('DOM.documentUpdated', {{}});\
                    }}\
                    return r;\
                }};\
            }}\
        }}"
    )
}

/// Evaluate a JS snippet returning a JSON-serializable value along with
/// `__ditingNextBackend` so the hub keeps `page.dom_next` monotonic across
/// navigations.
async fn eval_dom(
    engine: &str,
    script: String,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let (outcome, _pre, calls, write_nav) =
        send_command(engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: true,
            timeout_ms: None,
            reply,
        })
        .await
        .map_err(|err| engine_failure(session_msg(err)))?;
    let val = value_of(&outcome).map_err(words)?;
    let side = side_value(calls, write_nav, params);
    Ok((val, side))
}

/// Remove `__next` from a DOM/Accessibility script result and advance
/// `page.dom_next` monotonically when present.
pub(super) async fn bump_dom_next(hub: &SharedHub, session: &str, val: &mut Value) {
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
}

/// Check `{ __err: ... }` / `{ __diting: ... }` sentinels returned by our DOM
/// scripts and advance `page.dom_next` when `__next` is present.
async fn finish_dom_val(hub: &SharedHub, session: &str, mut val: Value) -> Result<Value, Failure> {
    bump_dom_next(hub, session, &mut val).await;
    if let Some(err) = val.get("__err").and_then(Value::as_str) {
        return Err(Failure::from(err.to_string()));
    }
    if let Some(verdict) = val.get(VERDICT).and_then(Value::as_str) {
        return match verdict {
            "noFront" => Err(words(Refusal::NoFrontendNode)),
            "noNumber" => Err(words(Refusal::NoNumber)),
            "notANode" => Err(words(Refusal::NotANode)),
            "detached" => Err(words(Refusal::Detached)),
            _ => Err(Failure::from(verdict.to_string())),
        };
    }
    Ok(val)
}

fn emit_pub_events(val: &mut Value, session: &str, out: &mut Out) {
    if let Some(events) = val
        .as_object_mut()
        .and_then(|o| o.remove("__events"))
        .and_then(|v| v.as_array().cloned())
    {
        for ev in events {
            if let (Some(method), Some(params)) = (
                ev.get("method").and_then(Value::as_str),
                ev.get("params").cloned(),
            ) {
                out.frames.push(event(Some(session), method, params));
            }
        }
    }
}

pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let (engine, local, frame_id, dom_next, include_ws, doc_published, dom_gen) = {
        let mut guard = hub.lock().await;
        let local = local_of(&guard, session);
        let (include_ws, doc_published, dom_gen) = guard
            .sessions
            .get(session)
            .map(|s| {
                (
                    s.dom_whitespace.unwrap_or(true),
                    s.dom_doc_published,
                    s.dom_gen,
                )
            })
            .unwrap_or((true, false, 1));
        let page = page_of_mut(&mut guard, session)?;
        (
            page.engine_session.clone(),
            local,
            page.target_id.clone(),
            page.dom_next,
            include_ws,
            doc_published,
            dom_gen,
        )
    };
    let mut out = Out::default();
    let frame_lit = serde_json::to_string(&frame_id).unwrap_or_else(|_| "\"\"".into());
    let sid_key = format!("{session}:{dom_gen}");
    let sid_lit = serde_json::to_string(&sid_key).unwrap_or_else(|_| "\"\"".into());

    let (result, side) = match method {
        "DOM.getDocument" => {
            let depth = optional_integer(params, "depth")?.unwrap_or(2);
            let pierce = optional_boolean(params, "pierce")?.unwrap_or(false);
            let obs_js = install_dom_observer_js(&frame_lit);
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    dom.resetPub({sid_lit});\
                    var root = dom.describeTree(document, {frame_lit}, {depth}, {pierce}, true, undefined, {include_ws}, {sid_lit});\
                    {obs_js}\
                    return {{ root: root, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.dom_on = true;
                    slot.dom_doc_published = true;
                }
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.dom_front_pushed = true;
                }
            }
            (val, side)
        }
        "DOM.getFlattenedDocument" => {
            let depth = optional_integer(params, "depth")?.unwrap_or(-1);
            let pierce = optional_boolean(params, "pierce")?.unwrap_or(false);
            let obs_js = install_dom_observer_js(&frame_lit);
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    dom.resetPub({sid_lit});\
                    var out = [];\
                    function walk(node, d) {{\
                        var desc = dom.describeTree(node, {frame_lit}, 0, false, true, undefined, {include_ws}, {sid_lit});\
                        out.push(desc);\
                        if (d === 0) return;\
                        var nd = d === -1 ? -1 : d - 1;\
                        if ({pierce} && node.nodeType === 1) {{ var sr = node.shadowRoot || node._shadowRoot; if (sr) walk(sr, nd); }}\
                        if (node.childNodes) {{\
                            for (var i = 0; i < node.childNodes.length; i++) {{\
                                var ch = node.childNodes[i];\
                                if (!{include_ws} && dom.isWhitespaceText(ch)) continue;\
                                walk(ch, nd);\
                            }}\
                        }}\
                    }}\
                    walk(document, {depth});\
                    {obs_js}\
                    return {{ nodes: out, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.dom_on = true;
                    slot.dom_doc_published = true;
                }
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.dom_front_pushed = true;
                }
            }
            (val, side)
        }
        "DOM.requestNode" => {
            let _oid = string(params, "objectId")?;
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingNodeId".into(), json!(dom_next));
                obj.insert("__ditingSessionId".into(), json!(sid_key));
            }
            let body = format!(
                "\
                dom.id(node);\
                if (!{include_ws} && dom.isWhitespaceText(node)) {{\
                    return {{ nodeId: 0, __next: dom.reg.backendNext }};\
                }}\
                if ({doc_published}) {{\
                    var p = dom.publishPath({sid_lit}, node, {frame_lit}, {include_ws});\
                    return {{ nodeId: p.nodeId, __events: p.events, __next: dom.reg.backendNext }};\
                }}\
                return {{ nodeId: dom.frontId(node), __next: dom.reg.backendNext }};"
            );
            let dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let val = value_of(&dom_out.outcome).map_err(words)?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side_value(dom_out.calls, dom_out.write_nav, params))
        }
        "DOM.pushNodesByBackendIdsToFrontend" => {
            let ids = params
                .get("backendNodeIds")
                .and_then(Value::as_array)
                .ok_or_else(super::params::invalid_params)?;
            let mut backend_ids = Vec::with_capacity(ids.len());
            for item in ids {
                let n = super::params::int32(item).ok_or_else(super::params::invalid_params)?;
                backend_ids.push(n);
            }
            if !doc_published {
                return Err(Failure::from("Document needs to be requested first."));
            }
            let ids_lit = serde_json::to_string(&backend_ids).unwrap_or_else(|_| "[]".into());
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var bids = {ids_lit};\
                    var out = [];\
                    var evs = [];\
                    for (var i = 0; i < bids.length; i++) {{\
                        var node = dom.byId(bids[i]);\
                        if (!node || (!{include_ws} && dom.isWhitespaceText(node))) {{\
                            out.push(0);\
                        }} else {{\
                            var p = dom.publishPath({sid_lit}, node, {frame_lit}, {include_ws});\
                            out.push(p.nodeId);\
                            for (var e = 0; e < p.events.length; e++) evs.push(p.events[e]);\
                        }}\
                    }}\
                    return {{ nodeIds: out, __events: evs, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.setFileInputFiles" => {
            use base64::Engine as _;
            use std::io::Read as _;
            let paths = texts(params, "files")?.ok_or_else(super::params::invalid_params)?;
            const MAX_FILE_INPUT_COUNT: usize = 256;
            const MAX_FILE_INPUT_BYTES: u64 = 128 * 1024 * 1024;
            if paths.len() > MAX_FILE_INPUT_COUNT {
                return Err(Failure::from(format!(
                    "Too many files ({} > max {MAX_FILE_INPUT_COUNT})",
                    paths.len()
                )));
            }
            let mut total_bytes: u64 = 0;
            let mut specs = Vec::with_capacity(paths.len());
            for raw_path in paths {
                let path = std::path::Path::new(raw_path);
                let canon = super::drag_extra::check_host_file_read_allowed(path, false)
                    .map_err(Failure::from)?;
                let file = std::fs::File::open(&canon)
                    .map_err(|e| Failure::from(format!("Failed to read file {raw_path}: {e}")))?;
                let meta = file
                    .metadata()
                    .map_err(|e| Failure::from(format!("Failed to stat file {raw_path}: {e}")))?;
                if !meta.is_file() {
                    return Err(Failure::from(format!(
                        "Path is not a regular file: {raw_path}"
                    )));
                }
                let remaining = MAX_FILE_INPUT_BYTES.saturating_sub(total_bytes);
                if meta.len() > remaining {
                    return Err(Failure::from(format!(
                        "Selected files exceed {MAX_FILE_INPUT_BYTES} byte limit"
                    )));
                }
                let mut bytes = Vec::new();
                file.take(remaining.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .map_err(|e| Failure::from(format!("Failed to read file {raw_path}: {e}")))?;
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if total_bytes > MAX_FILE_INPUT_BYTES {
                    return Err(Failure::from(format!(
                        "Selected files exceed {MAX_FILE_INPUT_BYTES} byte limit"
                    )));
                }
                let last_modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                specs.push(json!({
                    "name": name,
                    "content_base64": b64,
                    "last_modified": last_modified,
                }));
            }
            let specs_lit = serde_json::to_string(&specs).unwrap_or_else(|_| "[]".into());
            let body = format!(
                "\
                if (node.tagName !== 'INPUT' || (node.getAttribute('type') || '').toLowerCase() !== 'file') {{\
                    return {{ __err: 'Node is not a file input element' }};\
                }}\
                var specs = {specs_lit};\
                var extMime = {{\
                    jpg:'image/jpeg', jpeg:'image/jpeg', png:'image/png', gif:'image/gif',\
                    webp:'image/webp', bmp:'image/bmp', svg:'image/svg+xml', ico:'image/x-icon', avif:'image/avif',\
                    pdf:'application/pdf', json:'application/json', txt:'text/plain', md:'text/markdown',\
                    csv:'text/csv', html:'text/html', xml:'application/xml', zip:'application/zip',\
                    js:'text/javascript', css:'text/css', wasm:'application/wasm',\
                    mp4:'video/mp4', webm:'video/webm', mp3:'audio/mpeg', wav:'audio/wav'\
                }};\
                var out = [];\
                for (var i = 0; i < specs.length; i++) {{\
                    var s = specs[i];\
                    var bin = atob(s.content_base64 || '');\
                    var bytes = new Uint8Array(bin.length);\
                    for (var j = 0; j < bin.length; j++) bytes[j] = bin.charCodeAt(j);\
                    var name = String(s.name || 'file');\
                    var dot = name.lastIndexOf('.');\
                    var ext = dot >= 0 ? name.slice(dot + 1).toLowerCase() : '';\
                    var opts = {{ type: extMime[ext] || '' }};\
                    if (s.last_modified != null) opts.lastModified = Number(s.last_modified);\
                    out.push(new File([bytes], name, opts));\
                }}\
                node.files = out;\
                var mk = globalThis.__diting_markTrusted || function(e) {{ return e; }};\
                node.dispatchEvent(mk(new Event('input', {{ bubbles: true }})));\
                node.dispatchEvent(mk(new Event('change', {{ bubbles: true }})));\
                return {{ __next: dom.reg.backendNext }};"
            );
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingNodeId".into(), json!(dom_next));
            }
            let dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let val = value_of(&dom_out.outcome).map_err(words)?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (
                json!({}),
                side_value(dom_out.calls, dom_out.write_nav, params),
            )
        }
        "DOM.requestChildNodes" => {
            let node_id = integer(params, "nodeId")?;
            let depth = optional_integer(params, "depth")?.unwrap_or(1);
            let pierce = optional_boolean(params, "pierce")?.unwrap_or(false);
            if !doc_published {
                (json!({}), None)
            } else {
                let script = format!(
                    "(function(){{\
                        var dom = ({NODE_JS})({dom_next});\
                        var node = dom.byFrontId({node_id}, {sid_lit});\
                        if (!node) return {{ batches: [], __next: dom.reg.backendNext }};\
                        var batches = dom.requestChildren({sid_lit}, node, {depth}, {pierce}, {frame_lit}, {include_ws});\
                        return {{ batches: batches, __next: dom.reg.backendNext }};\
                    }})()"
                );
                let (val, side) = eval_dom(&engine, script, params).await?;
                let val = finish_dom_val(&hub, session, val).await?;
                if let Some(batches) = val.get("batches").and_then(Value::as_array) {
                    for b in batches {
                        out.frames
                            .push(event(Some(session), "DOM.setChildNodes", b.clone()));
                    }
                }
                (json!({}), side)
            }
        }
        "DOM.querySelector" => {
            let node_id = integer(params, "nodeId")?;
            let selector = string(params, "selector")?;
            let sel_lit =
                serde_json::to_string(selector).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (typeof node.querySelector !== 'function') return {{ __err: 'DOM Error while querying' }};\
                    try {{\
                        var found = node.querySelector({sel_lit});\
                        if (!found) return {{ nodeId: 0, __next: dom.reg.backendNext }};\
                        dom.id(found);\
                        var p = dom.publishPath({sid_lit}, found, {frame_lit}, {include_ws});\
                        return {{ nodeId: p.nodeId, __events: p.events, __next: dom.reg.backendNext }};\
                    }} catch (e) {{\
                        return {{ __err: 'DOM Error while querying: ' + (e && e.message || e) }};\
                    }}\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.querySelectorAll" => {
            let node_id = integer(params, "nodeId")?;
            let selector = string(params, "selector")?;
            let sel_lit =
                serde_json::to_string(selector).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (typeof node.querySelectorAll !== 'function') return {{ __err: 'DOM Error while querying' }};\
                    try {{\
                        var list = node.querySelectorAll({sel_lit});\
                        var ids = [];\
                        var evs = [];\
                        for (var i = 0; i < list.length; i++) {{\
                            var found = list[i];\
                            dom.id(found);\
                            var p = dom.publishPath({sid_lit}, found, {frame_lit}, {include_ws});\
                            ids.push(p.nodeId);\
                            for (var e = 0; e < p.events.length; e++) evs.push(p.events[e]);\
                        }}\
                        return {{ nodeIds: ids, __events: evs, __next: dom.reg.backendNext }};\
                    }} catch (e) {{\
                        return {{ __err: 'DOM Error while querying: ' + (e && e.message || e) }};\
                    }}\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.getOuterHTML" => {
            let include_shadow = optional_boolean(params, "includeShadowDOM")?.unwrap_or(false);
            let body = if include_shadow {
                r#"
                var voidTags = {area:1,base:1,br:1,col:1,embed:1,hr:1,img:1,input:1,link:1,meta:1,param:1,source:1,track:1,wbr:1};
                var escAttr = function(v) { return String(v).replace(/&/g,'&amp;').replace(/\u00a0/g,'&nbsp;').replace(/"/g,'&quot;'); };
                var escText = function(v) { return String(v).replace(/&/g,'&amp;').replace(/\u00a0/g,'&nbsp;').replace(/</g,'&lt;').replace(/>/g,'&gt;'); };
                var rawTags = {style:1,script:1,xmp:1,iframe:1,noembed:1,noframes:1,plaintext:1,noscript:1};
                var ser = function(n) {
                    if (!n) return '';
                    if (n.nodeType === 9) {
                        var dt = n.doctype ? ('<!DOCTYPE ' + n.doctype.name + '>') : '';
                        return dt + (n.documentElement ? ser(n.documentElement) : '');
                    }
                    if (n.nodeType === 3) {
                        var pt = n.parentNode && n.parentNode.localName ? n.parentNode.localName.toLowerCase() : '';
                        return rawTags[pt] ? String(n.nodeValue || '') : escText(n.nodeValue || '');
                    }
                    if (n.nodeType === 8) return '<!--' + String(n.nodeValue || '') + '-->';
                    if (n.nodeType === 11) {
                        var out = '';
                        for (var i = 0; n.childNodes && i < n.childNodes.length; i++) out += ser(n.childNodes[i]);
                        return out;
                    }
                    if (n.nodeType !== 1) return '';
                    var tag = String(n.localName || n.tagName || '').toLowerCase();
                    var html = '<' + tag;
                    for (var a = 0; n.attributes && a < n.attributes.length; a++) {
                        html += ' ' + n.attributes[a].name + '="' + escAttr(n.attributes[a].value) + '"';
                    }
                    html += '>';
                    if (voidTags[tag]) return html;
                    var sr = n.shadowRoot || n._shadowRoot;
                    if (sr) {
                        html += '<template shadowrootmode="' + escAttr(sr.mode || 'open') + '"';
                        if (sr.delegatesFocus) html += ' shadowrootdelegatesfocus=""';
                        if (sr.serializable) html += ' shadowrootserializable=""';
                        if (sr.clonable) html += ' shadowrootclonable=""';
                        html += '>' + ser(sr) + '</template>';
                    }
                    if (tag === 'template' && n.content) {
                        html += ser(n.content);
                    } else {
                        for (var c = 0; n.childNodes && c < n.childNodes.length; c++) html += ser(n.childNodes[c]);
                    }
                    return html + '</' + tag + '>';
                };
                return ser(node);
                "#
            } else {
                r#"
                if (node.nodeType === 9) {
                    var dt = node.doctype ? ('<!DOCTYPE ' + node.doctype.name + '>') : '';
                    return dt + (node.documentElement ? node.documentElement.outerHTML : '');
                }
                if (node.nodeType === 1) return node.outerHTML || '';
                if (node.nodeType === 3 || node.nodeType === 8) return node.nodeValue || '';
                return '';
                "#
            };
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingSessionId".into(), json!(sid_key));
            }
            let dom_out = dom_call(&engine, &enriched, 0, true, false, body, EITHER)
                .await
                .map_err(words)?;
            let html = value_of(&dom_out.outcome).map_err(words)?;
            let side = side_value(dom_out.calls, dom_out.write_nav, params);
            (json!({ "outerHTML": html.as_str().unwrap_or("") }), side)
        }
        "DOM.setOuterHTML" => {
            let node_id = integer(params, "nodeId")?;
            let html = string(params, "outerHTML")?;
            let html_lit = serde_json::to_string(html).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType === 1) {{\
                        node.outerHTML = {html_lit};\
                        if (dom.reg.flushObs) dom.reg.flushObs();\
                        return {{ __next: dom.reg.backendNext }};\
                    }}\
                    if (node.nodeType === 9 && node.documentElement) {{\
                        node.documentElement.outerHTML = {html_lit};\
                        if (dom.reg.flushObs) dom.reg.flushObs();\
                        return {{ __next: dom.reg.backendNext }};\
                    }}\
                    return {{ __err: 'Node is not an Element' }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.getAttributes" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var attrs = [];\
                    for (var i = 0; node.attributes && i < node.attributes.length; i++) {{\
                        attrs.push(node.attributes[i].name, node.attributes[i].value);\
                    }}\
                    return {{ attributes: attrs, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "DOM.setAttributeValue" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let value = string(params, "value")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let val_lit = serde_json::to_string(value).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    try {{ node.setAttribute({name_lit}, {val_lit}); }} catch (e) {{ return {{ __err: String(e) }}; }}\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setAttributesAsText" => {
            let node_id = integer(params, "nodeId")?;
            let text = string(params, "text")?;
            let old_name = optional_string(params, "name")?;
            let text_lit = serde_json::to_string(text).map_err(|e| Failure::from(e.to_string()))?;
            let name_lit = serde_json::to_string(&old_name).unwrap_or_else(|_| "null".into());
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var oldName = {name_lit};\
                    if (oldName) node.removeAttribute(oldName);\
                    var parsed = document.createElement('div');\
                    parsed.innerHTML = '<span ' + {text_lit} + '></span>';\
                    var holder = parsed.firstElementChild;\
                    if (holder && holder.attributes) {{\
                        for (var i = 0; i < holder.attributes.length; i++) {{\
                            node.setAttribute(holder.attributes[i].name, holder.attributes[i].value);\
                        }}\
                    }}\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.removeAttribute" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    node.removeAttribute({name_lit});\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.removeNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (!node.parentNode) return {{ __err: 'Cannot remove detached node' }};\
                    node.parentNode.removeChild(node);\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setNodeValue" => {
            let node_id = integer(params, "nodeId")?;
            let value = string(params, "value")?;
            let val_lit = serde_json::to_string(value).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    var nextVal = {val_lit};\
                    if (node.nodeValue !== nextVal) {{\
                        node.nodeValue = nextVal;\
                        if (dom.reg.flushObs) dom.reg.flushObs();\
                    }}\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let _ = finish_dom_val(&hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setNodeName" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1 || !node.parentNode) return {{ __err: 'Node is not an Element' }};\
                    try {{\
                        var rep = document.createElement({name_lit});\
                        for (var i = 0; node.attributes && i < node.attributes.length; i++) {{\
                            rep.setAttribute(node.attributes[i].name, node.attributes[i].value);\
                        }}\
                        while (node.firstChild) rep.appendChild(node.firstChild);\
                        node.parentNode.replaceChild(rep, node);\
                        dom.id(rep);\
                        var newFid = dom.frontId(rep);\
                        if (dom.reg.flushObs) dom.reg.flushObs();\
                        return {{ nodeId: newFid, __next: dom.reg.backendNext }};\
                    }} catch (e) {{ return {{ __err: String(e) }}; }}\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "DOM.focus" => {
            const BODY: &str = "\
                if (typeof node.focus === 'function') node.focus();\
                return 1;";
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingSessionId".into(), json!(sid_key));
            }
            let dom_out = dom_call(&engine, &enriched, 1, true, false, BODY, EITHER)
                .await
                .map_err(words)?;
            value_of(&dom_out.outcome).map_err(words)?;
            let side = side_value(dom_out.calls, dom_out.write_nav, params);
            (json!({}), side)
        }
        "DOM.getNodeForLocation" => {
            let x = number(params, "x")?;
            let y = number(params, "y")?;
            let _include_ua =
                optional_boolean(params, "includeUserAgentShadowDOM")?.unwrap_or(false);
            let ignore_pe_none =
                optional_boolean(params, "ignorePointerEventsNone")?.unwrap_or(false);
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var x = {x}, y = {y};\
                    var el = null;\
                    if ({ignore_pe_none}) {{\
                        var best = null, bestZ = -1e18;\
                        var all = document.querySelectorAll('*');\
                        for (var i = 0; i < all.length; i++) {{\
                            var c = all[i];\
                            if (c === document.documentElement || c === document.body) continue;\
                            var cs = getComputedStyle(c);\
                            if (cs.display === 'none' || cs.visibility === 'hidden') continue;\
                            var r = c.getBoundingClientRect();\
                            if (r.width <= 0 || r.height <= 0) continue;\
                            if (x >= r.left && x < r.right && y >= r.top && y < r.bottom) {{\
                                var z = parseInt(cs.zIndex, 10);\
                                if (isNaN(z)) z = 0;\
                                if (z >= bestZ) {{ bestZ = z; best = c; }}\
                            }}\
                        }}\
                        el = best;\
                    }}\
                    if (!el) el = document.elementFromPoint(x, y);\
                    if (!el) return {{ __err: 'No node found at given location' }};\
                    var bid = dom.id(el);\
                    var out = {{ backendNodeId: bid, frameId: {frame_lit}, __next: dom.reg.backendNext }};\
                    if ({doc_published}) {{\
                        var p = dom.publishPath({sid_lit}, el, {frame_lit}, {include_ws});\
                        if (p.nodeId > 0) out.nodeId = p.nodeId;\
                        if (p.events.length) out.__events = p.events;\
                    }}\
                    return out;\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.getFrameOwner" => {
            let target_frame = string(params, "frameId")?;
            if target_frame == frame_id {
                return Err(Failure::from(
                    "Frame with the given id does not belong to the target.",
                ));
            }
            let tf_lit =
                serde_json::to_string(target_frame).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var found = (globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({tf_lit})) || null;\
                    if (!found) {{\
                        var iframes = document.querySelectorAll('iframe,frame');\
                        for (var i = 0; i < iframes.length; i++) {{\
                            if (iframes[i].id === {tf_lit} || iframes[i].name === {tf_lit}) {{ found = iframes[i]; break; }}\
                        }}\
                    }}\
                    if (!found) return {{ __err: 'Frame with the given id was not found.' }};\
                    var bid = dom.id(found);\
                    var out = {{ backendNodeId: bid, __next: dom.reg.backendNext }};\
                    if ({doc_published}) {{\
                        var p = dom.publishPath({sid_lit}, found, {frame_lit}, {include_ws});\
                        if (p.nodeId > 0) out.nodeId = p.nodeId;\
                        if (p.events.length) out.__events = p.events;\
                    }}\
                    return out;\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.performSearch" => {
            let query = string(params, "query")?;
            let include_ua =
                optional_boolean(params, "includeUserAgentShadowDOM")?.unwrap_or(false);
            let q_lit = serde_json::to_string(query).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var q = {q_lit};\
                    var incUa = {include_ua};\
                    var matches = [];\
                    var seen = new Set();\
                    function add(n) {{ if (n && !seen.has(n)) {{ seen.add(n); matches.push(n); }} }}\
                    function synthAttr(sn, k) {{\
                        var a = sn && sn.attributes;\
                        if (!a) return null;\
                        for (var i = 0; i + 1 < a.length; i += 2) {{ if (a[i] === k) return a[i + 1]; }}\
                        return null;\
                    }}\
                    function matchSynthCss(sn, sel) {{\
                        if (!sn || sn.nodeType !== 1) return false;\
                        if (sel[0] === '#') return synthAttr(sn, 'id') === sel.slice(1);\
                        if (sel[0] === '.') {{ var cl = synthAttr(sn, 'class') || ''; return cl.split(/\\s+/).indexOf(sel.slice(1)) !== -1; }}\
                        if (/^[a-zA-Z][a-zA-Z0-9_-]*$/.test(sel)) return String(sn.localName || '').toLowerCase() === sel.toLowerCase();\
                        return false;\
                    }}\
                    function walkSynth(sn, fn) {{\
                        if (!sn) return;\
                        fn(sn);\
                        var kids = sn.children;\
                        if (kids) {{ for (var i = 0; i < kids.length; i++) walkSynth(kids[i], fn); }}\
                    }}\
                    var roots = [];\
                    var seenRoots = new Set();\
                    function collectRoots(r) {{\
                        if (!r || seenRoots.has(r)) return;\
                        seenRoots.add(r);\
                        roots.push(r);\
                        var st = [r];\
                        while (st.length) {{\
                            var c = st.pop();\
                            if (c.nodeType === 1) {{\
                                var sr = c.shadowRoot || c._shadowRoot;\
                                if (sr) collectRoots(sr);\
                                if (c.tagName === 'IFRAME' || c.tagName === 'FRAME') {{\
                                    try {{ var fd = c.contentDocument || c._iframeDoc; if (fd) collectRoots(fd); }} catch (e) {{}}\
                                }}\
                            }}\
                            if (c.childNodes) {{ for (var i = c.childNodes.length - 1; i >= 0; i--) st.push(c.childNodes[i]); }}\
                        }}\
                    }}\
                    collectRoots(document);\
                    function walkUa(fn) {{\
                        if (!incUa) return;\
                        for (var ri = 0; ri < roots.length; ri++) {{\
                            var all = roots[ri].querySelectorAll ? roots[ri].querySelectorAll('input,textarea,select,option,optgroup,details,meter,progress') : [];\
                            for (var i = 0; i < all.length; i++) {{\
                                var ua = dom.uaShadow(all[i]);\
                                if (ua) walkSynth(ua, fn);\
                            }}\
                        }}\
                    }}\
                    var isXpath = q && (q[0] === '/' || q.indexOf('//') === 0 || q.indexOf('./') === 0);\
                    if (q) {{\
                        if (!isXpath) {{\
                            for (var ri = 0; ri < roots.length; ri++) {{\
                                try {{\
                                    var css = roots[ri].querySelectorAll(q);\
                                    for (var i = 0; i < css.length; i++) add(css[i]);\
                                }} catch (e) {{}}\
                            }}\
                            if (incUa) {{\
                                walkUa(function(sn) {{ if (matchSynthCss(sn, q)) add(sn); }});\
                            }}\
                        }}\
                        if (matches.length === 0 && isXpath && typeof document.evaluate === 'function') {{\
                            try {{\
                                var xr = document.evaluate(q, document, null, 7, null);\
                                for (var j = 0; j < xr.snapshotLength; j++) add(xr.snapshotItem(j));\
                            }} catch (e) {{}}\
                        }}\
                        if (matches.length === 0 && !isXpath) {{\
                            var low = q.toLowerCase();\
                            for (var ri = 0; ri < roots.length; ri++) {{\
                                var stack = [roots[ri]];\
                                while (stack.length) {{\
                                    var cur = stack.pop();\
                                    if (cur.nodeType === 1) {{\
                                        if (cur.localName && cur.localName.indexOf(low) !== -1) add(cur);\
                                        else if (cur.attributes) {{\
                                            for (var a = 0; a < cur.attributes.length; a++) {{\
                                                if (cur.attributes[a].name.toLowerCase().indexOf(low) !== -1 ||\
                                                    String(cur.attributes[a].value).toLowerCase().indexOf(low) !== -1) {{\
                                                    add(cur); break;\
                                                }}\
                                            }}\
                                        }}\
                                    }} else if (cur.nodeType === 3) {{\
                                        if (String(cur.nodeValue || '').toLowerCase().indexOf(low) !== -1) add(cur);\
                                    }}\
                                    if (cur.childNodes) {{\
                                        for (var k = cur.childNodes.length - 1; k >= 0; k--) stack.push(cur.childNodes[k]);\
                                    }}\
                                }}\
                            }}\
                            if (incUa) {{\
                                walkUa(function(sn) {{\
                                    if (sn.nodeType === 3 && String(sn.nodeValue || '').toLowerCase().indexOf(low) !== -1) add(sn);\
                                    else if (sn.nodeType === 1 && sn.localName && String(sn.localName).toLowerCase().indexOf(low) !== -1) add(sn);\
                                }});\
                            }}\
                        }}\
                    }}\
                    var sid = 'search_' + (dom.reg.searchNext++);\
                    dom.reg.searches[sid] = matches;\
                    return {{ searchId: sid, resultCount: matches.length, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "DOM.getSearchResults" => {
            let search_id = string(params, "searchId")?;
            let from_idx = integer(params, "fromIndex")?;
            let to_idx = integer(params, "toIndex")?;
            let sid_lit_search =
                serde_json::to_string(search_id).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var list = dom.reg.searches[{sid_lit_search}];\
                    if (!list) return {{ __err: 'No search session with given id found' }};\
                    var from = {from_idx}, to = {to_idx};\
                    if (from < 0 || to > list.length || from > to) return {{ __err: 'Invalid search result range' }};\
                    var ids = [];\
                    var evs = [];\
                    for (var i = from; i < to; i++) {{\
                        var node = list[i];\
                        if (!{doc_published}) {{ ids.push(0); continue; }}\
                        var isSynth = !!(node && node.__ditingSynth);\
                        var isReal = typeof Node !== 'undefined' && node instanceof Node;\
                        if (!isReal && !isSynth) {{ ids.push(0); continue; }}\
                        if (isReal) dom.id(node);\
                        if (isReal && !{include_ws} && dom.isWhitespaceText(node)) {{\
                            ids.push(0);\
                        }} else {{\
                            var p = dom.publishPath({sid_lit}, node, {frame_lit}, {include_ws});\
                            ids.push(p.nodeId);\
                            for (var e = 0; e < p.events.length; e++) evs.push(p.events[e]);\
                        }}\
                    }}\
                    return {{ nodeIds: ids, __events: evs, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let mut val = finish_dom_val(&hub, session, val).await?;
            emit_pub_events(&mut val, session, &mut out);
            (val, side)
        }
        "DOM.discardSearchResults" => {
            let search_id = string(params, "searchId")?;
            let sid_lit =
                serde_json::to_string(search_id).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    delete dom.reg.searches[{sid_lit}];\
                    return {{}};\
                }})()"
            );
            let (_, side) = eval_dom(&engine, script, params).await?;
            (json!({}), side)
        }
        "CSS.getComputedStyleForNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var cs = getComputedStyle(node);\
                    var seen = Object.create(null);\
                    var out = [];\
                    function add(name) {{\
                        if (!name || seen[name]) return;\
                        var v = cs.getPropertyValue(name);\
                        if (v !== undefined && v !== null && v !== '') {{\
                            seen[name] = 1;\
                            out.push({{ name: name, value: String(v) }});\
                        }}\
                    }}\
                    for (var i = 0; i < cs.length; i++) add(cs[i]);\
                    var extra = [\
                        'display','position','visibility','opacity','z-index','overflow','overflow-x','overflow-y',\
                        'box-sizing','width','height','min-width','min-height','max-width','max-height',\
                        'margin-top','margin-right','margin-bottom','margin-left',\
                        'padding-top','padding-right','padding-bottom','padding-left',\
                        'border-top-width','border-right-width','border-bottom-width','border-left-width',\
                        'border-top-style','border-right-style','border-bottom-style','border-left-style',\
                        'border-top-color','border-right-color','border-bottom-color','border-left-color',\
                        'border-top-left-radius','border-top-right-radius','border-bottom-right-radius','border-bottom-left-radius',\
                        'color','background-color','background-image','font-family','font-size','font-weight',\
                        'font-style','line-height','text-align','text-decoration-line','text-transform',\
                        'letter-spacing','white-space','word-break','vertical-align',\
                        'flex-direction','flex-wrap','justify-content','align-items','align-self','flex-grow','flex-shrink','flex-basis','gap',\
                        'grid-template-columns','grid-template-rows',\
                        'top','right','bottom','left','float','clear','cursor','pointer-events','transform','transition-duration'\
                    ];\
                    for (var j = 0; j < extra.length; j++) add(extra[j]);\
                    return {{ computedStyle: out, extraFields: {{ isAppearanceBase: false }}, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "CSS.enable" => {
            let (frame_id, page_url) = {
                let guard = hub.lock().await;
                let p = super::page_of(&guard, session)?;
                (p.target_id.clone(), p.url.clone())
            };
            let fid_lit = serde_json::to_string(&frame_id).unwrap_or_else(|_| "\"\"".into());
            let url_lit = serde_json::to_string(&page_url).unwrap_or_else(|_| "\"\"".into());
            let script = format!(
                "(function(){{\
                    var out = [];\
                    var nodes = document.querySelectorAll ? document.querySelectorAll('style,link[rel=\"stylesheet\"]') : [];\
                    for (var i = 0; i < nodes.length; i++) {{\
                        var el = nodes[i];\
                        var isInline = el.tagName === 'STYLE';\
                        var txt = isInline ? (el.textContent || '') : '';\
                        var src = isInline ? {url_lit} : (el.href || el.getAttribute('href') || '');\
                        out.push({{\
                            styleSheetId: 'sheet-' + (i + 1),\
                            frameId: {fid_lit},\
                            sourceURL: src,\
                            origin: 'regular',\
                            title: el.getAttribute('title') || '',\
                            disabled: !!el.disabled,\
                            isInline: isInline,\
                            isMutable: false,\
                            isConstructed: false,\
                            startLine: 0,\
                            startColumn: 0,\
                            length: txt.length,\
                            endLine: 0,\
                            endColumn: txt.length\
                        }});\
                    }}\
                    return {{ sheets: out }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            if let Some(sheets) = val.get("sheets").and_then(Value::as_array) {
                let guard = hub.lock().await;
                let level = guard.level(Some(session));
                for header in sheets {
                    super::deliver(
                        &guard,
                        &mut out,
                        local,
                        (local, level.clone()),
                        "CSS.styleSheetAdded",
                        json!({ "header": header }),
                    );
                }
            }
            (json!({}), side)
        }
        "CSS.setStyleSheetText" => {
            let sheet_id = string(params, "styleSheetId")?;
            let text = string(params, "text")?;
            let idx: usize = sheet_id
                .strip_prefix("sheet-")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| Failure::from("No stylesheet with given id found"))?;
            let text_lit = serde_json::to_string(text).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    var nodes = document.querySelectorAll ? document.querySelectorAll('style,link[rel=\"stylesheet\"]') : [];\
                    var el = nodes[{}];\
                    if (!el || el.tagName !== 'STYLE') return {{ err: 'No stylesheet with given id found' }};\
                    el.textContent = {text_lit};\
                    return {{ ok: true }};\
                }})()",
                idx - 1
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            if let Some(err) = val.get("err").and_then(Value::as_str) {
                return Err(Failure::from(err));
            }
            (json!({ "sourceMapURL": "" }), side)
        }
        "CSS.getMatchedStylesForNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var st = node.style;\
                    var props = [];\
                    for (var i = 0; st && i < st.length; i++) {{\
                        var n = st[i];\
                        props.push({{\
                            name: n,\
                            value: st.getPropertyValue(n),\
                            important: st.getPropertyPriority(n) === 'important'\
                        }});\
                    }}\
                    return {{\
                        inlineStyle: {{\
                            cssProperties: props,\
                            shorthandEntries: [],\
                            cssText: node.getAttribute('style') || ''\
                        }},\
                        matchedCSSRules: [],\
                        pseudoElements: [],\
                        inherited: [],\
                        __next: dom.reg.backendNext\
                    }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "CSS.getInlineStylesForNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    var st = node.style;\
                    var props = [];\
                    for (var i = 0; st && i < st.length; i++) {{\
                        var n = st[i];\
                        props.push({{\
                            name: n,\
                            value: st.getPropertyValue(n),\
                            important: st.getPropertyPriority(n) === 'important'\
                        }});\
                    }}\
                    return {{\
                        inlineStyle: {{\
                            cssProperties: props,\
                            shorthandEntries: [],\
                            cssText: node.getAttribute('style') || ''\
                        }},\
                        __next: dom.reg.backendNext\
                    }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        "DOMSnapshot.captureSnapshot" => {
            let style_props = texts(params, "computedStyles")?.unwrap_or_default();
            if style_props.len() > 256 {
                return Err(Failure::Invalid(
                    "Too many computedStyles properties (max 256)".to_string(),
                ));
            }
            let include_rects = optional_boolean(params, "includeDOMRects")?.unwrap_or(false);
            kinds(
                params,
                &[
                    ("includePaintOrder", Kind::Bool),
                    ("includeBlendedBackgroundColors", Kind::Bool),
                    ("includeTextColorOpacities", Kind::Bool),
                ],
            )?;
            let styles_lit =
                serde_json::to_string(&style_props).unwrap_or_else(|_| "[]".to_string());
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var styleNames = {styles_lit};\
                    var includeRects = {include_rects};\
                    var strings = [];\
                    var strMap = Object.create(null);\
                    function intern(s) {{\
                        if (s === null || s === undefined) return -1;\
                        s = String(s);\
                        var idx = strMap[s];\
                        if (idx === undefined) {{ idx = strings.length; strings.push(s); strMap[s] = idx; }}\
                        return idx;\
                    }}\
                    var parentIndex = [], nodeType = [], nodeName = [], nodeValue = [], backendNodeId = [], attributes = [];\
                    var layoutNodeIndex = [], layoutStyles = [], layoutBounds = [], layoutText = [], offsetRects = [], scrollRects = [], clientRects = [];\
                    var seenNodes = new Set();\
                    var MAX_SNAPSHOT_NODES = 16384;\
                    var MAX_SNAPSHOT_DEPTH = 256;\
                    function walk(node, parentIdx, depth) {{\
                        if (!node || depth > MAX_SNAPSHOT_DEPTH || nodeType.length >= MAX_SNAPSHOT_NODES) return;\
                        if (typeof node === 'object') {{\
                            if (seenNodes.has(node)) return;\
                            seenNodes.add(node);\
                        }}\
                        var idx = nodeType.length;\
                        parentIndex.push(parentIdx);\
                        nodeType.push(node.nodeType);\
                        nodeName.push(intern(node.nodeName || ''));\
                        nodeValue.push(node.nodeValue == null ? -1 : intern(node.nodeValue));\
                        backendNodeId.push(dom.id(node));\
                        var attrs = [];\
                        if (node.nodeType === 1 && node.attributes) {{\
                            for (var a = 0; a < node.attributes.length; a++) {{\
                                attrs.push(intern(node.attributes[a].name), intern(node.attributes[a].value));\
                            }}\
                        }}\
                        attributes.push(attrs);\
                        if (node.nodeType === 1) {{\
                            var r = node.getBoundingClientRect();\
                            var cs = styleNames.length ? getComputedStyle(node) : null;\
                            var st = [];\
                            for (var s = 0; s < styleNames.length; s++) {{\
                                st.push(intern(cs ? cs.getPropertyValue(styleNames[s]) : ''));\
                            }}\
                            layoutNodeIndex.push(idx);\
                            layoutStyles.push(st);\
                            layoutBounds.push([r.left, r.top, r.width, r.height]);\
                            layoutText.push(-1);\
                            if (includeRects) {{\
                                offsetRects.push([r.left, r.top, r.width, r.height]);\
                                scrollRects.push([node.scrollLeft || 0, node.scrollTop || 0, node.scrollWidth || r.width, node.scrollHeight || r.height]);\
                                clientRects.push([node.clientLeft || 0, node.clientTop || 0, node.clientWidth || r.width, node.clientHeight || r.height]);\
                            }}\
                        }} else if (node.nodeType === 3 && node.nodeValue && node.nodeValue.trim()) {{\
                            var pr = node.parentElement ? node.parentElement.getBoundingClientRect() : {{ left:0, top:0, width:0, height:0 }};\
                            layoutNodeIndex.push(idx);\
                            layoutStyles.push([]);\
                            layoutBounds.push([pr.left, pr.top, pr.width, pr.height]);\
                            layoutText.push(intern(node.nodeValue));\
                            if (includeRects) {{\
                                offsetRects.push([pr.left, pr.top, pr.width, pr.height]);\
                                scrollRects.push([0, 0, pr.width, pr.height]);\
                                clientRects.push([0, 0, pr.width, pr.height]);\
                            }}\
                        }}\
                        if (node.childNodes && depth < MAX_SNAPSHOT_DEPTH) {{\
                            for (var c = 0; c < node.childNodes.length; c++) {{\
                                if (nodeType.length >= MAX_SNAPSHOT_NODES) break;\
                                walk(node.childNodes[c], idx, depth + 1);\
                            }}\
                        }}\
                    }}\
                    walk(document, -1, 0);\
                    var layout = {{\
                        nodeIndex: layoutNodeIndex,\
                        styles: layoutStyles,\
                        bounds: layoutBounds,\
                        text: layoutText,\
                        stackingContexts: {{ index: [] }}\
                    }};\
                    if (includeRects) {{\
                        layout.offsetRects = offsetRects;\
                        layout.scrollRects = scrollRects;\
                        layout.clientRects = clientRects;\
                    }}\
                    var docObj = {{\
                        documentURL: intern(document.URL || ''),\
                        title: intern(document.title || ''),\
                        baseURL: intern(document.baseURI || ''),\
                        contentLanguage: intern(document.documentElement && document.documentElement.lang || ''),\
                        encodingName: intern(document.characterSet || 'UTF-8'),\
                        publicId: intern(document.doctype ? (document.doctype.publicId || '') : ''),\
                        systemId: intern(document.doctype ? (document.doctype.systemId || '') : ''),\
                        frameId: intern({frame_lit}),\
                        nodes: {{\
                            parentIndex: parentIndex,\
                            nodeType: nodeType,\
                            nodeName: nodeName,\
                            nodeValue: nodeValue,\
                            backendNodeId: backendNodeId,\
                            attributes: attributes\
                        }},\
                        layout: layout,\
                        textBoxes: {{ layoutIndex: [], bounds: [], start: [], length: [] }},\
                        scrollOffsetX: window.scrollX || 0,\
                        scrollOffsetY: window.scrollY || 0,\
                        contentWidth: document.documentElement ? (document.documentElement.scrollWidth || window.innerWidth || 0) : 0,\
                        contentHeight: document.documentElement ? (document.documentElement.scrollHeight || window.innerHeight || 0) : 0\
                    }};\
                    return {{ documents: [docObj], strings: strings, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(&engine, script, params).await?;
            let val = finish_dom_val(&hub, session, val).await?;
            (val, side)
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };

    if let Some(side) = side {
        let mut guard = hub.lock().await;
        side_frames(&mut guard, local, session, &side, &mut out);
    }
    out.frames.push(ok(id, Some(session), result));
    Ok(out)
}
