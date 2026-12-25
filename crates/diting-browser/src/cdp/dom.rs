//! `DOM.*` tree/query/mutation commands, `CSS.getComputedStyleForNode`,
//! `CSS.getInlineStylesForNode`, and `DOMSnapshot.captureSnapshot`.
//!
//! Runs against the live page DOM via `SessionCommand::EvalRemote` / `CallOn`,
//! sharing `globalThis.__diting_cdp_dom` with `cdp/runtime.rs` so `nodeId` and
//! `backendNodeId` stay coherent across every `DOM.*` and `Accessibility.*`
//! command.

use serde_json::{json, Value};

use super::params::{integer, number, optional_boolean, optional_integer, optional_string, string};
use super::runtime::{
    dom_call, dom_preamble, engine_failure, eval_dom_with_helper, side_value, value_of, words,
    Refusal, EITHER, VERDICT,
};
use super::{event, local_of, ok, page_of_mut, side_frames, Failure, Out, SharedHub};

pub(super) struct DomCmdCtx<'a> {
    pub(super) hub: &'a SharedHub,
    pub(super) session: &'a str,
    pub(super) engine: String,
    pub(super) local: u64,
    pub(super) frame_id: String,
    pub(super) frame_lit: String,
    pub(super) dom_next: i64,
    pub(super) dom_init: String,
    pub(super) include_ws: bool,
    pub(super) doc_published: bool,
    pub(super) sid_key: String,
    pub(super) sid_lit: String,
}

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
    format!(
        "if (!dom.reg.obs && typeof MutationObserver === 'function') {{\
            var _send = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventJsonEmitter === 'function')\
                ? globalThis.__diting_cdp.mintEventJsonEmitter()\
                : function() {{}};\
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
                        _send('__diting_ws_cdata', {{ nodeId: tid, parentNodeId: parId, previousNodeId: pvId, characterData: newVal, wasWs: wasWs, isWs: isWs, node: desc, __next: dom.reg.backendNext, __sids: sids, __parSids: parSids }});\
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
                                _send('DOM.childNodeInserted', {{ parentNodeId: tid, previousNodeId: prevId, node: desc, __next: dom.reg.backendNext, __sids: expSids }});\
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
                var _openDomRef = dom;\
                Document.prototype.open = function() {{\
                    var r = _origOpen.apply(this, arguments);\
                    if (this === document) {{\
                        var cur = _openDomRef;\
                        if (cur && cur.reg) {{\
                            globalThis.__diting_cdp_front_next = Math.max(globalThis.__diting_cdp_front_next || 1, cur.reg.frontNext || 1);\
                            var __nextB = Math.max(globalThis.__diting_cdp_backend_next || 1, cur.reg.backendNext || 1);\
                            globalThis.__diting_cdp_backend_next = __nextB;\
                            if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.resetBackendIds === 'function') globalThis.__diting_cdp.resetBackendIds(__nextB);\
                            cur.reg.doc = null;\
                        }}\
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
pub(super) async fn eval_dom(
    engine: &str,
    script: String,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let (outcome, calls, write_nav) = eval_dom_with_helper(engine, script)
        .await
        .map_err(engine_failure)?;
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
pub(super) async fn finish_dom_val(
    hub: &SharedHub,
    session: &str,
    mut val: Value,
) -> Result<Value, Failure> {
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

pub(super) fn emit_pub_events(val: &mut Value, session: &str, out: &mut Out) {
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

#[optimize(size)]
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
    let dom_init = dom_preamble(&dom_next.to_string());
    let sid_key = format!("{session}:{dom_gen}");
    let sid_lit = serde_json::to_string(&sid_key).unwrap_or_else(|_| "\"\"".into());

    let ctx = DomCmdCtx {
        hub: &hub,
        session,
        engine,
        local,
        frame_id,
        frame_lit,
        dom_next,
        dom_init,
        include_ws,
        doc_published,
        sid_key,
        sid_lit,
    };

    let (result, side) = match method {
        "DOM.setFileInputFiles" => super::dom_css_search::handle_file_input(&ctx, params).await?,
        "DOM.performSearch" | "DOM.getSearchResults" | "DOM.discardSearchResults" => {
            super::dom_css_search::handle_search(&ctx, method, params, &mut out).await?
        }
        "CSS.enable"
        | "CSS.setStyleSheetText"
        | "CSS.getComputedStyleForNode"
        | "CSS.getInlineStylesForNode"
        | "CSS.getMatchedStylesForNode"
        | "DOMSnapshot.captureSnapshot" => {
            super::dom_css_search::handle_css_and_snapshot(&ctx, method, params, &mut out).await?
        }
        "DOM.setOuterHTML"
        | "DOM.setAttributeValue"
        | "DOM.setAttributesAsText"
        | "DOM.removeAttribute"
        | "DOM.removeNode"
        | "DOM.setNodeValue"
        | "DOM.setNodeName"
        | "DOM.focus" => handle_dom_mutation(&ctx, method, params).await?,
        _ => handle_dom_query(&ctx, method, params, &mut out).await?,
    };

    if let Some(side) = side {
        let mut guard = hub.lock().await;
        side_frames(&mut guard, local, session, &side, &mut out);
    }
    out.frames.push(ok(id, Some(session), result));
    Ok(out)
}

async fn handle_dom_query(
    ctx: &DomCmdCtx<'_>,
    method: &str,
    params: &Value,
    out: &mut Out,
) -> Result<(Value, Option<Value>), Failure> {
    let hub = ctx.hub;
    let session = ctx.session;
    let engine = &ctx.engine;
    let frame_id = &ctx.frame_id;
    let frame_lit = &ctx.frame_lit;
    let dom_next = ctx.dom_next;
    let dom_init = &ctx.dom_init;
    let include_ws = ctx.include_ws;
    let doc_published = ctx.doc_published;
    let sid_key = &ctx.sid_key;
    let sid_lit = &ctx.sid_lit;
    let (result, side) = match method {
        "DOM.getDocument" => {
            let depth = optional_integer(params, "depth")?.unwrap_or(2);
            let pierce = optional_boolean(params, "pierce")?.unwrap_or(false);
            let obs_js = install_dom_observer_js(frame_lit);
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    dom.resetPub({sid_lit});\
                    var root = dom.describeTree(document, {frame_lit}, {depth}, {pierce}, true, undefined, {include_ws}, {sid_lit});\
                    {obs_js}\
                    return {{ root: root, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(engine, script, params).await?;
            let val = finish_dom_val(hub, session, val).await?;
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
            let obs_js = install_dom_observer_js(frame_lit);
            let script = format!(
                "(function(){{\
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let val = finish_dom_val(hub, session, val).await?;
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
            let dom_out = dom_call(engine, &enriched, 0, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let val = value_of(&dom_out.outcome).map_err(words)?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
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
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
            (val, side)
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
                        {dom_init}\
                        var node = dom.byFrontId({node_id}, {sid_lit});\
                        if (!node) return {{ batches: [], __next: dom.reg.backendNext }};\
                        var batches = dom.requestChildren({sid_lit}, node, {depth}, {pierce}, {frame_lit}, {include_ws});\
                        return {{ batches: batches, __next: dom.reg.backendNext }};\
                    }})()"
                );
                let (val, side) = eval_dom(engine, script, params).await?;
                let val = finish_dom_val(hub, session, val).await?;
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
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    var __c = globalThis.__diting_cdp;\
                    var __cw = __c && __c.isoCleanWin;\
                    var __cName = node.nodeType === 9 ? 'Document' : node.nodeType === 11 ? 'DocumentFragment' : 'Element';\
                    var __ctor = (__cw && __cw[__cName] && __cw[__cName].value) || globalThis[__cName];\
                    var __proto = __ctor && __ctor.prototype;\
                    var __cd = __c && __c.isoCleanProtoGet && __proto ? __c.isoCleanProtoGet(__proto) : null;\
                    var __qs = (__cd && __cd.querySelector && __cd.querySelector.value) || (__proto && __proto.querySelector) || node.querySelector;\
                    if (typeof __qs !== 'function') return {{ __err: 'DOM Error while querying' }};\
                    try {{\
                        var found = __c && __c.fnCall ? __c.fnCall(__qs, node, {sel_lit}) : __qs.call(node, {sel_lit});\
                        if (!found) return {{ nodeId: 0, __next: dom.reg.backendNext }};\
                        dom.id(found);\
                        var p = dom.publishPath({sid_lit}, found, {frame_lit}, {include_ws});\
                        return {{ nodeId: p.nodeId, __events: p.events, __next: dom.reg.backendNext }};\
                    }} catch (e) {{\
                        return {{ __err: 'DOM Error while querying: ' + (e && e.message || e) }};\
                    }}\
                }})()"
            );
            let (val, side) = eval_dom(engine, script, params).await?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
            (val, side)
        }
        "DOM.querySelectorAll" => {
            let node_id = integer(params, "nodeId")?;
            let selector = string(params, "selector")?;
            let sel_lit =
                serde_json::to_string(selector).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    var __c = globalThis.__diting_cdp;\
                    var __cw = __c && __c.isoCleanWin;\
                    var __cName = node.nodeType === 9 ? 'Document' : node.nodeType === 11 ? 'DocumentFragment' : 'Element';\
                    var __ctor = (__cw && __cw[__cName] && __cw[__cName].value) || globalThis[__cName];\
                    var __proto = __ctor && __ctor.prototype;\
                    var __cd = __c && __c.isoCleanProtoGet && __proto ? __c.isoCleanProtoGet(__proto) : null;\
                    var __qsa = (__cd && __cd.querySelectorAll && __cd.querySelectorAll.value) || (__proto && __proto.querySelectorAll) || node.querySelectorAll;\
                    if (typeof __qsa !== 'function') return {{ __err: 'DOM Error while querying' }};\
                    try {{\
                        var list = __c && __c.fnCall ? __c.fnCall(__qsa, node, {sel_lit}) : __qsa.call(node, {sel_lit});\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
            (val, side)
        }
        "DOM.getOuterHTML" => {
            let include_shadow = optional_boolean(params, "includeShadowDOM")?.unwrap_or(false);
            let body = if include_shadow {
                r#"
                var srs = [];
                var collect = function(n) {
                    if (!n) return;
                    if (n.nodeType === 1) {
                        var sr = n.shadowRoot || n._shadowRoot;
                        if (sr) { srs.push(sr); collect(sr); }
                        if (n.localName === 'template' && n.content) collect(n.content);
                    }
                    for (var c = n.firstChild; c; c = c.nextSibling) collect(c);
                };
                var serEl = function(el) {
                    if (!el) return '';
                    var shell = el.cloneNode(false).outerHTML || '';
                    var tag = el.localName || '';
                    var close = '</' + tag + '>';
                    if (!tag || !shell.endsWith(close)) return shell;
                    var inner = el.getHTML({ serializableShadowRoots: true, shadowRoots: srs });
                    return shell.slice(0, shell.length - close.length) + inner + close;
                };
                collect(node);
                if (node.nodeType === 9) {
                    var dt = node.doctype ? ('<!DOCTYPE ' + node.doctype.name + '>') : '';
                    return dt + serEl(node.documentElement);
                }
                if (node.nodeType === 1) return serEl(node);
                if (node.nodeType === 11 && typeof node.getHTML === 'function') {
                    return node.getHTML({ serializableShadowRoots: true, shadowRoots: srs });
                }
                if (node.nodeType === 8) return '<!--' + String(node.nodeValue || '') + '-->';
                if (node.nodeType === 3) return node.nodeValue || '';
                return '';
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
            let dom_out = dom_call(engine, &enriched, 0, true, false, body, EITHER)
                .await
                .map_err(words)?;
            let html = value_of(&dom_out.outcome).map_err(words)?;
            let side = side_value(dom_out.calls, dom_out.write_nav, params);
            (json!({ "outerHTML": html.as_str().unwrap_or("") }), side)
        }
        "DOM.getAttributes" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let val = finish_dom_val(hub, session, val).await?;
            (val, side)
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
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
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
                    {dom_init}\
                    var __c = globalThis.__diting_cdp; var found = (__c && __c.findIframeById && __c.findIframeById({tf_lit})) || null;\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let mut val = finish_dom_val(hub, session, val).await?;
            emit_pub_events(&mut val, session, out);
            (val, side)
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };
    Ok((result, side))
}

async fn handle_dom_mutation(
    ctx: &DomCmdCtx<'_>,
    method: &str,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let hub = ctx.hub;
    let session = ctx.session;
    let engine = &ctx.engine;
    let dom_init = &ctx.dom_init;
    let sid_key = &ctx.sid_key;
    let sid_lit = &ctx.sid_lit;
    let (result, side) = match method {
        "DOM.setOuterHTML" => {
            let node_id = integer(params, "nodeId")?;
            let html = string(params, "outerHTML")?;
            let html_lit = serde_json::to_string(html).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setAttributeValue" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let value = string(params, "value")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let val_lit = serde_json::to_string(value).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    try {{ node.setAttribute({name_lit}, {val_lit}); }} catch (e) {{ return {{ __err: String(e) }}; }}\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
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
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.removeAttribute" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (node.nodeType !== 1) return {{ __err: 'Node is not an Element' }};\
                    node.removeAttribute({name_lit});\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.removeNode" => {
            let node_id = integer(params, "nodeId")?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var node = dom.byFrontId({node_id}, {sid_lit});\
                    if (!node) return {{ {VERDICT}: 'noFront' }};\
                    if (!node.parentNode) return {{ __err: 'Cannot remove detached node' }};\
                    node.parentNode.removeChild(node);\
                    if (dom.reg.flushObs) dom.reg.flushObs();\
                    return {{ __next: dom.reg.backendNext }};\
                }})()"
            );
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setNodeValue" => {
            let node_id = integer(params, "nodeId")?;
            let value = string(params, "value")?;
            let val_lit = serde_json::to_string(value).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let _ = finish_dom_val(hub, session, val).await?;
            (json!({}), side)
        }
        "DOM.setNodeName" => {
            let node_id = integer(params, "nodeId")?;
            let name = string(params, "name")?;
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let script = format!(
                "(function(){{\
                    {dom_init}\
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
            let (val, side) = eval_dom(engine, script, params).await?;
            let val = finish_dom_val(hub, session, val).await?;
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
            let dom_out = dom_call(engine, &enriched, 1, true, false, BODY, EITHER)
                .await
                .map_err(words)?;
            value_of(&dom_out.outcome).map_err(words)?;
            let side = side_value(dom_out.calls, dom_out.write_nav, params);
            (json!({}), side)
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };
    Ok((result, side))
}

/// Invalidate cached frontend/backend DOM node tables after `document.open()`
/// replaces the document in-place while keeping counters monotonic.
pub(super) async fn reset_dom_registry_on_write_nav(engine: &str) {
    let script = "(function(){\
        var d = globalThis.__diting_cdp && globalThis.__diting_cdp.dom;\
        if (d && d.reg) {\
            globalThis.__diting_cdp_front_next = Math.max(globalThis.__diting_cdp_front_next || 1, d.reg.frontNext || 1);\
            var nextB = Math.max(globalThis.__diting_cdp_backend_next || 1, d.reg.backendNext || 1);\
            globalThis.__diting_cdp_backend_next = nextB;\
            if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.resetBackendIds === 'function') globalThis.__diting_cdp.resetBackendIds(nextB);\
            d.reg.backendNext = nextB;\
            d.reg.synthIds = new WeakMap();\
            d.reg.synthNodes = Object.create(null);\
            d.reg.frontIds = new WeakMap();\
            d.reg.frontNodes = Object.create(null);\
            d.reg.sessNodes = Object.create(null);\
            d.reg.sessExpanded = Object.create(null);\
        }\
    })()"
        .to_string();
    let _ = crate::session::send_command(engine, |reply| {
        crate::session::SessionCommand::EvalRemotePrivileged {
            script,
            await_promise: false,
            return_by_value: true,
            timeout_ms: None,
            reply,
        }
    })
    .await;
}
