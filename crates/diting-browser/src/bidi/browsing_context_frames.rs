//! Child iframe discovery, tree projection, blocking detection (CSP,
//! `X-Frame-Options`, `COEP`), and engine frame-lifecycle event routing for
//! W3C WebDriver BiDi `browsingContext`.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use super::browsing_context::{effective_cw, eval_priv};
use super::hub::{
    BidiChildFrame, BidiHub, BidiSession, emit_event_locked, new_realm_id, now_millis,
};

pub(crate) type FrameTriple = (String, String, String);
pub(crate) type RespHeaderRow = (String, Arc<HashMap<String, String>>);

/// Hidden console prefix emitted by `iframe_registry.rs` on iframe attach / detach.
pub(crate) const ENGINE_FRAME_EVENT_PREFIX: &str = "\u{0}__diting_frame__:";

#[derive(Debug, Clone)]
pub(crate) struct ChildFrameProbe {
    pub frame_id: String,
    pub parent_id: String,
    pub url: String,
    pub intended_url: String,
    pub blocked_xfo: bool,
    pub blocked_csp: bool,
    pub planned_nav: Option<bool>,
    pub blocked_ancestor: bool,
}

/// Build a root-level `browsingContext.Info` entry (always includes `parent`).
pub(crate) fn ctx_info_root(
    cid: &str,
    url: &str,
    uc: &str,
    parent: Option<&str>,
    kids: Value,
    win: &str,
) -> Value {
    let par = parent.map(Value::from).unwrap_or(Value::Null);
    json!({
        "context": cid, "url": url, "userContext": uc, "parent": par,
        "children": kids, "originalOpener": Value::Null, "clientWindow": win,
    })
}

/// Build a nested child `browsingContext.Info` entry (omits `parent` per spec).
pub(crate) fn ctx_info_child(cid: &str, url: &str, uc: &str, kids: Value, win: &str) -> Value {
    json!({
        "context": cid, "url": url, "userContext": uc, "children": kids,
        "originalOpener": Value::Null, "clientWindow": win,
    })
}

pub(crate) fn build_kids<'a>(
    pid: &'a str,
    wu: (&str, &str),
    all: &'a [FrameTriple],
    max_d: Option<u64>,
    vis: &mut HashSet<&'a str>,
) -> Value {
    if max_d == Some(0) {
        return Value::Null;
    }
    if vis.len() > 32 {
        return Value::Array(Vec::new());
    }
    let nd = max_d.map(|m| m.saturating_sub(1));
    let mut out = Vec::new();
    for (fid, fpid, url) in all {
        if fpid != pid || !vis.insert(fid.as_str()) {
            continue;
        }
        let kids = build_kids(fid, wu, all, nd, vis);
        vis.remove(fid.as_str());
        out.push(ctx_info_child(fid, url, wu.1, kids, wu.0));
    }
    Value::Array(out)
}

/// Return true if `headers` enforces `Cross-Origin-Embedder-Policy: require-corp`
/// (or `credentialless`).
pub(crate) fn has_coep_require_corp(headers: &HashMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cross-origin-embedder-policy"))
        .is_some_and(|(_, v)| {
            let tok = v.split(';').next().unwrap_or("").trim();
            tok.eq_ignore_ascii_case("require-corp") || tok.eq_ignore_ascii_case("credentialless")
        })
}

/// Return true if `headers` grants cross-origin embedding permission under a
/// parent `Cross-Origin-Embedder-Policy: require-corp` document (via `COEP` or
/// `Cross-Origin-Resource-Policy: cross-origin`).
pub(crate) fn response_allows_coep_embed(headers: &HashMap<String, String>) -> bool {
    if has_coep_require_corp(headers) {
        return true;
    }
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cross-origin-resource-policy"))
        .is_some_and(|(_, v)| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("cross-origin")
        })
}

/// Return true when a cross-origin HTTP(S) child iframe under a
/// `COEP: require-corp` parent lacks a compatible COEP/CORP response header.
pub(crate) fn iframe_blocked_by_coep(
    top_url: &str,
    iframe_url: &str,
    resp_headers: Option<&[RespHeaderRow]>,
) -> bool {
    if !(iframe_url.starts_with("http://") || iframe_url.starts_with("https://"))
        || !(top_url.starts_with("http://") || top_url.starts_with("https://"))
    {
        return false;
    }
    let top_origin = diting::whatwg_url_origin_str(top_url);
    let iframe_origin = diting::whatwg_url_origin_str(iframe_url);
    if top_origin.is_none() || top_origin == iframe_origin {
        return false;
    }
    let bare_iframe = iframe_url.split('#').next().unwrap_or(iframe_url);
    if let Some(rows) = resp_headers
        && let Some((_, hdrs)) = rows
            .iter()
            .rev()
            .find(|(u, _)| u == iframe_url || u.split('#').next().unwrap_or(u) == bare_iframe)
    {
        return !response_allows_coep_embed(hdrs);
    }
    true
}

async fn list_child_frames_probed(
    hub: &BidiHub,
    sid: &str,
    cid: &str,
    eng: &str,
) -> Vec<ChildFrameProbe> {
    let js = "(function(){\
        var c=globalThis.__diting_cdp;\
        var regFn=globalThis._registerIframe;\
        function scanBlankObjs(doc,win){\
            if(!doc||typeof doc.querySelectorAll!=='function'||typeof regFn!=='function')return;\
            try{\
                var objs=doc.querySelectorAll('object[data]');\
                for(var oi=0;oi<objs.length;oi++){\
                    var o=objs[oi];\
                    if(!o||o._iframeRegistered||!o.isConnected)continue;\
                    var ty=String(o.getAttribute('type')||'').trim().toLowerCase();\
                    if(/^(image|audio|video|font)\\//.test(ty))continue;\
                    var d=String(o.getAttribute('data')||'').trim();\
                    if(/^about:blank$/i.test(d)){try{regFn(o,win);}catch(_){}}\
                }\
            }catch(_){}\
        }\
        scanBlankObjs(document,globalThis);\
        var a0=c&&typeof c.listFrames==='function'?c.listFrames():[];\
        for(var j=0;j<a0.length;j++){\
            var fe0=c.findIframeById&&a0[j]&&a0[j].frameId?c.findIframeById(a0[j].frameId):null;\
            var h0=fe0&&c.iframeHandles?c.iframeHandles(fe0,true):null;\
            if(h0&&h0.doc&&h0.win)scanBlankObjs(h0.doc,h0.win);\
        }\
        var a=c&&typeof c.listFrames==='function'?c.listFrames():[];\
        var fh=c&&c.wdReg&&c.wdReg.__bidiInstallFrameHooks;\
        var out=[];\
        for(var i=0;i<a.length;i++){\
            var item=a[i],id=item&&item.frameId;\
            if(!id)continue;\
            var fe=c.findIframeById?c.findIframeById(id):null;\
            var h=fe&&c.iframeHandles?c.iframeHandles(fe,false):null;\
            var docUrl='';\
            try{if(h&&h.doc&&h.doc.URL)docUrl=''+h.doc.URL;}catch(_){}\
            var rawSrc='';\
            try{\
                if(fe&&typeof fe.getAttribute==='function'){\
                    var ln=String(fe.localName||fe.tagName||'').toLowerCase();\
                    rawSrc=fe.getAttribute(ln==='object'?'data':'src')||'';\
                }\
            }catch(_){}\
            var intended='';\
            try{\
                if(rawSrc&&rawSrc.trim()){\
                    var pdoc=(fe&&fe.ownerDocument)||document;\
                    var base=(pdoc&&pdoc.baseURI)||(globalThis.location&&globalThis.location.href)||'';\
                    intended=base?(''+new URL(rawSrc,base)):rawSrc;\
                }\
            }catch(_){intended=rawSrc;}\
            var itemUrl=(item&&item.url)||'';\
            var isDataSrc=/^\\s*data:/i.test(rawSrc);\
            var blockedXfo=(docUrl==='data:text/html,'||itemUrl==='data:text/html,')&&!isDataSrc&&!!intended;\
            var isHttp=/^https?:/i.test(intended);\
            var blockedAnc=!!(fe&&fe._iframeAncestorBlocked);\
            var blockedCsp=!blockedAnc&&!blockedXfo&&isHttp&&(!h||!h.doc||docUrl===''||docUrl==='about:blank');\
            var plannedNav=(fe&&typeof fe._iframePlannedNav==='boolean')?fe._iframePlannedNav:null;\
            if(typeof fh==='function'&&!blockedXfo&&!blockedCsp){\
                var hw=h&&h.win?h.win:null,hd=h&&h.doc?h.doc:null;\
                if(!hw&&fe&&c.iframeHandles){try{var hl=c.iframeHandles(fe,true);if(hl){hw=hl.win;hd=hl.doc;}}catch(_){}}\
                if(hw){try{fh(hw,id);}catch(_){}}\
                var dh=c&&c.wdReg&&c.wdReg.__bidiHookDocOpen;\
                if(typeof dh==='function'&&hd){try{dh(hd,id);}catch(_){}}\
            }\
            out.push({\
                frameId:id,\
                parentFrameId:(item&&item.parentFrameId)||'',\
                url:itemUrl||'about:blank',\
                intendedUrl:intended||itemUrl||'about:blank',\
                blockedXfo:blockedXfo,\
                blockedCsp:blockedCsp,\
                plannedNav:plannedNav,\
                blockedAncestor:blockedAnc\
            });\
        }\
        return out;\
    })()";
    let Ok(Value::Array(arr)) = eval_priv(hub, sid, cid, eng, js.into(), 1500).await else {
        return Vec::new();
    };
    let mut seen = HashSet::from([cid.to_string()]);
    let mut out = Vec::new();
    for item in arr.into_iter().take(256) {
        let gs = |k| item.get(k).and_then(Value::as_str).unwrap_or_default();
        let fid = gs("frameId");
        if fid.is_empty() || !seen.insert(fid.to_string()) {
            continue;
        }
        let rp = gs("parentFrameId");
        let pid = if rp.is_empty() || rp == fid { cid } else { rp };
        let url = Some(gs("url"))
            .filter(|u| !u.is_empty())
            .unwrap_or("about:blank");
        let intended = Some(gs("intendedUrl"))
            .filter(|u| !u.is_empty())
            .unwrap_or(url);
        let blocked_xfo = item
            .get("blockedXfo")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let blocked_csp = item
            .get("blockedCsp")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let planned_nav = item.get("plannedNav").and_then(Value::as_bool);
        let blocked_ancestor = item
            .get("blockedAncestor")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(ChildFrameProbe {
            frame_id: fid.to_string(),
            parent_id: pid.to_string(),
            url: url.to_string(),
            intended_url: intended.to_string(),
            blocked_xfo,
            blocked_csp,
            planned_nav,
            blocked_ancestor,
        });
    }
    out
}

/// Discover child iframes in `top_cid`, upsert into `session.extras.child_frames`
/// (preserving existing `realm_id`/`sandbox_realms` and pruning stale entries),
/// and optionally emit `contextCreated` + navigation lifecycle events (including
/// `navigationFailed` for CSP / `X-Frame-Options` / `COEP`-blocked iframes).
pub(crate) async fn sync_child_frames_with_resp(
    hub: &BidiHub,
    sid: &str,
    top_cid: &str,
    eng: &str,
    emit_events: bool,
    settled: bool,
    resp_headers: Option<&[RespHeaderRow]>,
) -> Vec<FrameTriple> {
    let probes = list_child_frames_probed(hub, sid, top_cid, eng).await;
    let frames: Vec<FrameTriple> = probes
        .iter()
        .map(|p| (p.frame_id.clone(), p.parent_id.clone(), p.url.clone()))
        .collect();
    let live_ids: HashSet<&str> = probes.iter().map(|p| p.frame_id.as_str()).collect();
    let ts = now_millis();

    let mut g = hub.lock().await;
    let Some(session) = g.sessions.get_mut(sid) else {
        return frames;
    };
    let Some(slot) = session.contexts.get(top_cid) else {
        return frames;
    };
    let (uc, cw, top_url, coep_req) = (
        slot.user_context.clone(),
        effective_cw(slot),
        slot.url.clone(),
        slot.meta.coep_require_corp,
    );

    session
        .extras
        .child_frames
        .retain(|fid, cf| cf.top_context_id != top_cid || live_ids.contains(fid.as_str()));

    let mut newly_created: Vec<ChildFrameProbe> = Vec::new();
    let mut origin_upgraded: Vec<(String, String, Vec<String>, Value)> = Vec::new();
    for probe in &probes {
        if let Some(existing) = session.extras.child_frames.get_mut(&probe.frame_id) {
            let old_origin = diting::whatwg_url_origin_str(&existing.url);
            let new_origin = diting::whatwg_url_origin_str(&probe.url);
            let origin_changed = emit_events
                && existing.url == "about:blank"
                && probe.url != "about:blank"
                && old_origin != new_origin;
            existing.parent_context_id = probe.parent_id.clone();
            existing.top_context_id = top_cid.to_string();
            existing.user_context = uc.clone();
            existing.url = probe.url.clone();
            if origin_changed {
                let old_realm = std::mem::replace(&mut existing.realm_id, new_realm_id());
                let old_sbs: Vec<String> =
                    existing.sandbox_realms.drain().map(|(_, r)| r).collect();
                let r_info = super::hub::child_realm_info_json_hub(existing, None);
                origin_upgraded.push((probe.frame_id.clone(), old_realm, old_sbs, r_info));
            }
        } else {
            session.extras.child_frames.insert(
                probe.frame_id.clone(),
                BidiChildFrame {
                    frame_id: probe.frame_id.clone(),
                    parent_context_id: probe.parent_id.clone(),
                    top_context_id: top_cid.to_string(),
                    user_context: uc.clone(),
                    url: probe.url.clone(),
                    realm_id: new_realm_id(),
                    sandbox_realms: HashMap::new(),
                    pending_nav: None,
                },
            );
            newly_created.push(probe.clone());
        }
    }
    if let Some(slot) = session.contexts.get_mut(top_cid) {
        for probe in &newly_created {
            let p = probe
                .planned_nav
                .unwrap_or_else(|| probe.url != "about:blank");
            if !p && probe.url == "about:blank" {
                slot.meta
                    .initial_about_blank_frames
                    .insert(probe.frame_id.clone());
            }
        }
        slot.meta
            .initial_about_blank_frames
            .retain(|fid| live_ids.contains(fid.as_str()));
    }

    if emit_events && !origin_upgraded.is_empty() {
        for (fid, old_realm, old_sbs, r_info) in origin_upgraded {
            for sb_r in old_sbs {
                emit_event_locked(
                    session,
                    Some(&fid),
                    Some(&uc),
                    "script.realmDestroyed",
                    json!({ "realm": sb_r }),
                );
            }
            emit_event_locked(
                session,
                Some(&fid),
                Some(&uc),
                "script.realmDestroyed",
                json!({ "realm": old_realm }),
            );
            emit_event_locked(
                session,
                Some(&fid),
                Some(&uc),
                "script.realmCreated",
                r_info,
            );
        }
    }

    if emit_events && !newly_created.is_empty() {
        for probe in &newly_created {
            let blocked_coep = !probe.blocked_ancestor
                && coep_req
                && iframe_blocked_by_coep(&top_url, &probe.intended_url, resp_headers);
            let is_blocked = !probe.blocked_ancestor
                && (probe.blocked_xfo || (settled && probe.blocked_csp) || blocked_coep);
            let nav_url = if is_blocked {
                probe.intended_url.as_str()
            } else {
                probe.url.as_str()
            };
            let planned = if probe.blocked_ancestor {
                false
            } else {
                probe
                    .planned_nav
                    .unwrap_or_else(|| is_blocked || nav_url != "about:blank")
            };
            let created = json!({
                "context": probe.frame_id, "url": "about:blank", "userContext": uc,
                "parent": probe.parent_id, "children": Value::Null,
                "originalOpener": Value::Null, "clientWindow": cw,
                "hasPlannedNavigation": planned,
            });
            let realm_info = session
                .extras
                .child_frames
                .get(&probe.frame_id)
                .map(|cf| super::hub::child_realm_info_json_hub(cf, None));
            emit_event_locked(
                session,
                Some(&probe.frame_id),
                Some(&uc),
                "browsingContext.contextCreated",
                created,
            );
            if is_blocked {
                if let Some(r_info) = realm_info {
                    emit_event_locked(
                        session,
                        Some(&probe.frame_id),
                        Some(&uc),
                        "script.realmCreated",
                        r_info,
                    );
                }
                let child_nav = uuid::Uuid::new_v4().to_string();
                let ev = json!({
                    "context": probe.frame_id, "navigation": child_nav, "timestamp": ts,
                    "url": nav_url, "userContext": uc,
                });
                emit_event_locked(
                    session,
                    Some(&probe.frame_id),
                    Some(&uc),
                    "browsingContext.navigationStarted",
                    ev.clone(),
                );
                emit_event_locked(
                    session,
                    Some(&probe.frame_id),
                    Some(&uc),
                    "browsingContext.navigationFailed",
                    ev,
                );
            } else if planned {
                let child_nav = uuid::Uuid::new_v4().to_string();
                session
                    .extras
                    .child_frame_last_nav
                    .insert(probe.frame_id.clone(), child_nav.clone());
                let ev = json!({
                    "context": probe.frame_id, "navigation": child_nav, "timestamp": ts,
                    "url": nav_url, "userContext": uc,
                });
                for m in [
                    "browsingContext.navigationStarted",
                    "browsingContext.navigationCommitted",
                ] {
                    emit_event_locked(session, Some(&probe.frame_id), Some(&uc), m, ev.clone());
                }
                if let Some(r_info) = realm_info {
                    emit_event_locked(
                        session,
                        Some(&probe.frame_id),
                        Some(&uc),
                        "script.realmCreated",
                        r_info,
                    );
                }
                for m in ["browsingContext.domContentLoaded", "browsingContext.load"] {
                    emit_event_locked(session, Some(&probe.frame_id), Some(&uc), m, ev.clone());
                }
            } else {
                if let Some(r_info) = realm_info {
                    emit_event_locked(
                        session,
                        Some(&probe.frame_id),
                        Some(&uc),
                        "script.realmCreated",
                        r_info,
                    );
                }
                session
                    .extras
                    .child_frame_last_nav
                    .entry(probe.frame_id.clone())
                    .or_insert_with(|| uuid::Uuid::new_v4().to_string());
            }
        }
    }
    frames
}

/// Convenience wrapper for callers that only need frame sync without response-header
/// COEP inspection.
pub(crate) async fn sync_child_frames(
    hub: &BidiHub,
    sid: &str,
    top_cid: &str,
    eng: &str,
    emit_events: bool,
) -> Vec<FrameTriple> {
    sync_child_frames_with_resp(hub, sid, top_cid, eng, emit_events, true, None).await
}

/// Remove all previously registered child frames of `top_cid` on cross-document
/// navigation, failing any pending child navigations and emitting
/// `script.realmDestroyed` + `browsingContext.contextDestroyed`.
pub(crate) fn drain_old_child_frames_locked(
    session: &mut BidiSession,
    top_cid: &str,
    uc: &str,
    cw: &str,
) -> Vec<String> {
    let old: Vec<BidiChildFrame> = session
        .extras
        .child_frames
        .values()
        .filter(|cf| cf.top_context_id == top_cid)
        .cloned()
        .collect();
    if old.is_empty() {
        return Vec::new();
    }
    session
        .extras
        .child_frames
        .retain(|_, cf| cf.top_context_id != top_cid);
    for cf in &old {
        session.extras.child_frame_last_nav.remove(&cf.frame_id);
    }
    let ts = now_millis();
    for cf in &old {
        if let Some((ref nav_id, ref nav_url, _)) = cf.pending_nav {
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(uc),
                "browsingContext.navigationFailed",
                json!({
                    "context": cf.frame_id,
                    "navigation": nav_id,
                    "timestamp": ts,
                    "url": nav_url,
                    "userContext": uc,
                }),
            );
        }
    }
    let triples: Vec<FrameTriple> = old
        .iter()
        .map(|cf| {
            (
                cf.frame_id.clone(),
                cf.parent_context_id.clone(),
                cf.url.clone(),
            )
        })
        .collect();
    for cf in &old {
        for sb_r in cf.sandbox_realms.values() {
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(uc),
                "script.realmDestroyed",
                json!({ "realm": sb_r }),
            );
        }
        emit_event_locked(
            session,
            Some(&cf.frame_id),
            Some(uc),
            "script.realmDestroyed",
            json!({ "realm": cf.realm_id }),
        );
    }
    for cf in &old {
        if cf.parent_context_id == top_cid {
            let mut vis = HashSet::from([cf.frame_id.as_str()]);
            let kids = build_kids(&cf.frame_id, (cw, uc), &triples, None, &mut vis);
            let info = ctx_info_root(&cf.frame_id, &cf.url, uc, Some(top_cid), kids, cw);
            emit_event_locked(
                session,
                Some(&cf.frame_id),
                Some(uc),
                "browsingContext.contextDestroyed",
                info,
            );
        }
    }
    old.into_iter().map(|cf| cf.frame_id).collect()
}

/// Handle a `\0__diting_frame__:<json>` engine frame event emitted dynamically
/// during script execution or idle pump (attaching or detaching an `<iframe>`).
pub(crate) fn handle_engine_frame_event_locked(
    session: &mut BidiSession,
    top_cid: &str,
    uc: &str,
    rest: &str,
    ts: u64,
) {
    let Ok(payload) = serde_json::from_str::<Value>(rest) else {
        return;
    };
    let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
    let fid = payload
        .get("frameId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if fid.is_empty() || fid == top_cid {
        return;
    }
    let cw = session
        .contexts
        .get(top_cid)
        .map(effective_cw)
        .unwrap_or_else(|| top_cid.to_string());
    match kind {
        "attached" => {
            if session.extras.child_frames.contains_key(fid) {
                return;
            }
            let raw_parent = payload
                .get("parentFrameId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let pid = if raw_parent.is_empty() || raw_parent == fid {
                top_cid.to_string()
            } else {
                raw_parent.to_string()
            };
            let url = payload
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty())
                .unwrap_or("about:blank")
                .to_string();
            let blocked_anc = payload
                .get("blocked")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let planned = if blocked_anc {
                false
            } else {
                payload
                    .get("planned")
                    .and_then(Value::as_bool)
                    .unwrap_or(url != "about:blank")
            };
            if !planned
                && url == "about:blank"
                && let Some(slot) = session.contexts.get_mut(top_cid)
            {
                slot.meta.initial_about_blank_frames.insert(fid.to_string());
            }
            let realm_id = new_realm_id();
            let cf = BidiChildFrame {
                frame_id: fid.to_string(),
                parent_context_id: pid.clone(),
                top_context_id: top_cid.to_string(),
                user_context: uc.to_string(),
                url: url.clone(),
                realm_id,
                sandbox_realms: HashMap::new(),
                pending_nav: None,
            };
            let r_info = super::hub::child_realm_info_json_hub(&cf, None);
            session.extras.child_frames.insert(fid.to_string(), cf);
            emit_event_locked(
                session,
                Some(fid),
                Some(uc),
                "browsingContext.contextCreated",
                json!({
                    "context": fid,
                    "url": "about:blank",
                    "userContext": uc,
                    "parent": pid,
                    "children": Value::Null,
                    "originalOpener": Value::Null,
                    "clientWindow": cw,
                    "hasPlannedNavigation": planned,
                }),
            );
            emit_event_locked(session, Some(fid), Some(uc), "script.realmCreated", r_info);
        }
        "detached" => {
            let Some(cf) = session.extras.child_frames.remove(fid) else {
                return;
            };
            if let Some((ref nav_id, ref nav_url, _)) = cf.pending_nav {
                emit_event_locked(
                    session,
                    Some(fid),
                    Some(uc),
                    "browsingContext.navigationFailed",
                    json!({
                        "context": fid,
                        "navigation": nav_id,
                        "timestamp": ts,
                        "url": nav_url,
                        "userContext": uc,
                    }),
                );
            }
            for sb_r in cf.sandbox_realms.values() {
                emit_event_locked(
                    session,
                    Some(fid),
                    Some(uc),
                    "script.realmDestroyed",
                    json!({ "realm": sb_r }),
                );
            }
            emit_event_locked(
                session,
                Some(fid),
                Some(uc),
                "script.realmDestroyed",
                json!({ "realm": cf.realm_id }),
            );
            let info = ctx_info_root(
                &cf.frame_id,
                &cf.url,
                uc,
                Some(&cf.parent_context_id),
                json!([]),
                &cw,
            );
            emit_event_locked(
                session,
                Some(fid),
                Some(uc),
                "browsingContext.contextDestroyed",
                info,
            );
            if payload.get("inflight").and_then(Value::as_i64) == Some(0) {
                maybe_settle_inflight_iframes_locked(session, top_cid, uc, ts);
            }
        }
        "navigated" => {
            let nav_url = payload
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty());
            if let Some(u) = nav_url {
                if let Some(cf) = session.extras.child_frames.get_mut(fid) {
                    cf.url = u.to_string();
                }
                super::browsing_context::note_child_frame_settled_locked(session, top_cid, fid, u);
            }
            if payload.get("inflight").and_then(Value::as_i64) == Some(0) {
                maybe_settle_inflight_iframes_locked(session, top_cid, uc, ts);
            }
        }
        _ => {}
    }
}

/// Clear `pending_inflight_iframes` for `top_cid` and, if the top-level
/// document's `load` event was deferred solely on iframes, emit
/// `browsingContext.load` and wake any `wait="complete"` waiters on `nav_barrier`.
pub(crate) fn maybe_settle_inflight_iframes_locked(
    session: &mut BidiSession,
    top_cid: &str,
    uc: &str,
    ts: u64,
) {
    let settle = if let Some(slot) = session.contexts.get_mut(top_cid) {
        slot.meta.pending_inflight_iframes = false;
        let barrier = Arc::clone(&slot.nav_barrier);
        if slot.meta.pending_deferred_load && !slot.meta.pending_parser_media {
            slot.meta.pending_deferred_load = false;
            let nav_id = slot.meta.pending_deferred_nav_id.take();
            let url = slot.url.clone();
            Some((barrier, Some((nav_id, url))))
        } else {
            Some((barrier, None))
        }
    } else {
        None
    };
    if let Some((barrier, load_ev)) = settle {
        if let Some((nav_id, url)) = load_ev {
            emit_event_locked(
                session,
                Some(top_cid),
                Some(uc),
                "browsingContext.load",
                json!({
                    "context": top_cid,
                    "navigation": nav_id.map(Value::String).unwrap_or(Value::Null),
                    "timestamp": ts,
                    "url": url,
                    "userContext": uc,
                }),
            );
        }
        barrier.notify_waiters();
    }
}

/// Return true if `row` represents a child `<iframe>` subdocument load (either
/// via `resource_type` or via the engine's `Sec-Fetch-Dest: iframe` request header).
pub(crate) fn is_iframe_network_row(row: &diting::diting_browser::page::NetworkEvent) -> bool {
    matches!(row.resource_type.as_str(), "Iframe" | "SubDocument")
        || row.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("sec-fetch-dest") && v.eq_ignore_ascii_case("iframe")
        })
}

/// Match an iframe `NetworkEvent` to its discovered child `frame_id` under
/// `top_cid` (falling back to the sole child frame when a failed iframe
/// navigation left the frame at `about:blank`).
pub(crate) fn match_iframe_row_context(
    session: &BidiSession,
    top_cid: &str,
    row: &diting::diting_browser::page::NetworkEvent,
) -> Option<(String, Option<String>)> {
    let final_url = if !row.final_url.is_empty() {
        row.final_url.as_str()
    } else {
        row.url.as_str()
    };
    let mut top_children: Vec<&BidiChildFrame> = session
        .extras
        .child_frames
        .values()
        .filter(|cf| cf.top_context_id == top_cid)
        .collect();
    if top_children.is_empty() {
        return None;
    }
    top_children.sort_by(|a, b| a.frame_id.cmp(&b.frame_id));
    let matched = top_children
        .iter()
        .copied()
        .find(|cf| {
            cf.url == row.url
                || cf.url == final_url
                || cf
                    .pending_nav
                    .as_ref()
                    .is_some_and(|(_, pu, _)| pu == &row.url || pu == final_url)
        })
        .or_else(|| (top_children.len() == 1).then(|| top_children[0]))?;
    let nav_id = matched
        .pending_nav
        .as_ref()
        .map(|(nid, _, _)| nid.clone())
        .or_else(|| {
            session
                .extras
                .child_frame_last_nav
                .get(&matched.frame_id)
                .cloned()
        });
    Some((matched.frame_id.clone(), nav_id))
}

/// Project deferred iframe network rows onto their discovered child contexts
/// and emit any deferred top-level `browsingContext.load` event strictly after
/// child frame sync completes.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_iframe_rows_and_deferred_load(
    hub: &BidiHub,
    sid: &str,
    top_cid: &str,
    uc: &str,
    iframe_rows: &[diting::diting_browser::page::NetworkEvent],
    is_reload: bool,
    ignore_cache: bool,
    deferred_top_load: Option<Value>,
    ts: u64,
) {
    if iframe_rows.is_empty() && deferred_top_load.is_none() {
        return;
    }
    let mut guard = hub.lock().await;
    let state = &mut *guard;
    let Some(session) = state.sessions.get_mut(sid) else {
        return;
    };
    let jar = session
        .user_contexts
        .get(uc)
        .and_then(|rk| state.contexts_reg.jar(rk));
    for row in iframe_rows {
        let (target_ctx, target_nav) = match_iframe_row_context(session, top_cid, row)
            .unwrap_or_else(|| (top_cid.to_string(), None));
        let mut projected = super::network::project_network_event_with_ctx(
            row,
            &target_ctx,
            Some(uc),
            target_nav.as_deref(),
            ts,
            jar.as_deref(),
        );
        super::hub::apply_cache_mirror_to_events(
            session,
            top_cid,
            uc,
            row,
            is_reload,
            ignore_cache,
            &mut projected,
        );
        for (m, p) in projected {
            emit_event_locked(session, Some(&target_ctx), Some(uc), m, p);
        }
    }
    if let Some(load_payload) = deferred_top_load {
        emit_event_locked(
            session,
            Some(top_cid),
            Some(uc),
            "browsingContext.load",
            load_payload,
        );
    }
}

/// Wait for a deferred top-level `load` (in-flight iframes and/or parser media)
/// to settle without deadlocking, returning `Err` if superseded by a newer
/// navigation on the same browsing context.
pub(crate) async fn wait_deferred_load_complete(
    hub: &BidiHub,
    sid: &str,
    ctx: &super::hub::BidiContextRef,
    my_seq: u64,
) -> Result<(), super::envelope::BidiError> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut waited = false;
    loop {
        let notified = ctx.nav_barrier.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let state = {
            let g = hub.lock().await;
            g.sessions
                .get(sid)
                .and_then(|s| s.contexts.get(&ctx.context_id))
                .map(|sl| {
                    (
                        sl.meta.nav_seq,
                        sl.meta.pending_deferred_load,
                        sl.meta.pending_inflight_iframes,
                        sl.meta.pending_parser_media,
                    )
                })
        };
        let Some((cur_seq, pending_load, pending_iframes, pending_media)) = state else {
            return Err(super::envelope::BidiError::unknown_error(
                "browsing context closed during navigation",
            ));
        };
        if my_seq != 0 && cur_seq != my_seq {
            return Err(super::envelope::BidiError::unknown_error(
                "navigation superseded",
            ));
        }
        if !pending_load {
            break;
        }
        waited = true;
        if pending_iframes && !pending_media {
            let cnt = super::browsing_context::eval_quick(
                &ctx.engine_session,
                "(function(){var c=globalThis.__diting_cdp;return c&&typeof c.listFrames==='function'?c.listFrames('inflight'):0;})()".into(),
            )
            .await
            .and_then(|v| v.as_i64());
            if cnt == Some(0) {
                let ts = now_millis();
                let mut g = hub.lock().await;
                if let Some(session) = g.sessions.get_mut(sid) {
                    let same_seq = session
                        .contexts
                        .get(&ctx.context_id)
                        .is_some_and(|sl| my_seq == 0 || sl.meta.nav_seq == my_seq);
                    if same_seq {
                        maybe_settle_inflight_iframes_locked(
                            session,
                            &ctx.context_id,
                            &ctx.user_context,
                            ts,
                        );
                    }
                }
                break;
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline.saturating_duration_since(now);
        let step = if pending_iframes && !pending_media {
            rem.min(std::time::Duration::from_millis(250))
        } else {
            rem
        };
        let _ = tokio::time::timeout(step, notified).await;
    }
    if waited {
        let has_dialog = ctx
            .pending_dialog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !has_dialog {
            let _ = sync_child_frames(hub, sid, &ctx.context_id, &ctx.engine_session, false).await;
        }
    }
    Ok(())
}

/// HTML §7.4.6.4 + W3C BiDi `beforeunload` prompt check across the target
/// browsing context and all live descendant iframes. Returns `Ok(true)` if
/// unloading should proceed, `Ok(false)` if canceled by the user prompt.
pub(crate) async fn check_beforeunload_prompt(
    hub: &BidiHub,
    sid: &str,
    ctx: &super::hub::BidiContextRef,
) -> Result<bool, super::envelope::BidiError> {
    if ctx.url.is_empty() || *ctx.nav_commit_in_flight.borrow() {
        return Ok(true);
    }
    let fid_lit = ctx
        .frame_id
        .as_deref()
        .map(|f| super::browsing_context::js_json(&Value::String(f.to_string())))
        .unwrap_or_else(|| "null".to_string());
    let probe_js = format!(
        "(function(){{try{{\
            var c=globalThis.__diting_cdp,fid={fid_lit},wins=[],seen=new Set();\
            function addW(w){{if(!w||seen.has(w)||wins.length>=64)return;seen.add(w);wins.push(w);}}\
            var root=null;\
            if(fid){{\
                var fe=c&&typeof c.findIframeById==='function'?c.findIframeById(fid):null;\
                var fh=fe&&typeof c.iframeHandles==='function'?c.iframeHandles(fe,true):null;\
                root=(fh&&fh.win)||(fe&&fe.contentWindow)||null;\
            }}else{{root=window;}}\
            if(!root)return false;\
            addW(root);\
            if(c&&typeof c.listFrames==='function'&&typeof c.findIframeById==='function'&&typeof c.iframeHandles==='function'){{\
                var all=c.listFrames()||[],byP=Object.create(null);\
                for(var i=0;i<all.length;i++){{var it=all[i];if(!it||!it.frameId)continue;var pk=it.parentFrameId||'';(byP[pk]=byP[pk]||[]).push(it.frameId);}}\
                var q=[fid||''],depth=0;\
                while(q.length&&wins.length<64&&depth<16){{\
                    depth++;var nq=[];\
                    for(var qi=0;qi<q.length;qi++){{\
                        var kids=byP[q[qi]]||[];\
                        for(var ki=0;ki<kids.length;ki++){{\
                            var kid=kids[ki],kfe=c.findIframeById(kid),kh=kfe?c.iframeHandles(kfe,true):null;\
                            if(kh&&kh.win)addW(kh.win);nq.push(kid);\
                        }}\
                    }}\
                    q=nq;\
                }}\
            }}\
            var fireLocal=\"(function(outerAct){{try{{var ua=navigator&&navigator.userActivation;if(!outerAct&&ua&&!ua.hasBeenActive)return false;var ev=new Event('beforeunload',{{cancelable:true}});var rv='',setRv=false;try{{Object.defineProperty(ev,'returnValue',{{get:function(){{return rv;}},set:function(v){{rv=String(v);if(rv!=='')setRv=true;}},configurable:true}});}}catch(_){{}}window.dispatchEvent(ev);return !!(ev.defaultPrevented||setRv);}}catch(_){{return false;}}}})\";\
            var wants=false;\
            for(var wi=0;wi<wins.length;wi++){{\
                var w=wins[wi];\
                try{{\
                    var oua=w.navigator&&w.navigator.userActivation;\
                    var outerAct=!!(oua&&oua.hasBeenActive);\
                    if(w===window){{\
                        if(oua&&!oua.hasBeenActive)continue;\
                        var ev=new Event('beforeunload',{{cancelable:true}});\
                        var rv='',setRv=false;\
                        try{{Object.defineProperty(ev,'returnValue',{{get:function(){{return rv;}},set:function(v){{rv=String(v);if(rv!=='')setRv=true;}},configurable:true}});}}catch(_){{}}\
                        window.dispatchEvent(ev);\
                        if(ev.defaultPrevented||setRv)wants=true;\
                    }}else if(c&&typeof c.evalInFrame==='function'){{\
                        if(c.evalInFrame(w,fireLocal+'('+(outerAct?'true':'false')+')'))wants=true;\
                    }}\
                }}catch(_){{}}\
            }}\
            return wants;\
        }}catch(_){{return false;}}}})()"
    );
    let wants_prompt = super::browsing_context::eval_quick(&ctx.engine_session, probe_js)
        .await
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !wants_prompt {
        return Ok(true);
    }
    let prompt_ctx = ctx.top_context_id.as_str();
    let (handler, wait_rx) = {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| super::envelope::BidiError::invalid_session_id("session not found"))?;
        let upb = session
            .extras
            .uc_unhandled_prompt
            .get(&ctx.user_context)
            .unwrap_or(&session.unhandled_prompt_behavior);
        let handler = super::push::resolve_prompt_handler(upb, "beforeunload");
        let opened = json!({
            "context": prompt_ctx,
            "type": "beforeunload",
            "message": "",
            "handler": handler,
            "userContext": ctx.user_context,
        });
        emit_event_locked(
            session,
            Some(prompt_ctx),
            Some(&ctx.user_context),
            "browsingContext.userPromptOpened",
            opened,
        );
        if handler == "ignore" {
            let (tx, rx) = std::sync::mpsc::sync_channel::<(bool, Option<String>)>(1);
            if let Ok(mut pending) = ctx.pending_dialog.lock() {
                *pending = Some(super::hub::BidiPendingDialog {
                    kind: "beforeunload".to_string(),
                    message: String::new(),
                    default_prompt: String::new(),
                    resolver: tx,
                });
            }
            (handler, Some(rx))
        } else {
            let accepted = handler == "accept";
            emit_event_locked(
                session,
                Some(prompt_ctx),
                Some(&ctx.user_context),
                "browsingContext.userPromptClosed",
                json!({
                    "context": prompt_ctx,
                    "accepted": accepted,
                    "type": "beforeunload",
                    "userContext": ctx.user_context,
                }),
            );
            (handler, None)
        }
    };
    if let Some(rx) = wait_rx {
        let accepted = tokio::task::spawn_blocking(move || rx.recv())
            .await
            .ok()
            .and_then(Result::ok)
            .is_some_and(|(acc, _)| acc);
        Ok(accepted)
    } else {
        Ok(handler == "accept")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coep_detection_blocks_cross_origin_without_corp_or_coep() {
        let mut coep_hdrs = HashMap::new();
        coep_hdrs.insert(
            "Cross-Origin-Embedder-Policy".to_string(),
            "require-corp".to_string(),
        );
        assert!(has_coep_require_corp(&coep_hdrs));

        let empty_hdrs = HashMap::new();
        assert!(!has_coep_require_corp(&empty_hdrs));

        // Same-origin iframe is allowed even without COEP/CORP.
        assert!(!iframe_blocked_by_coep(
            "http://web-platform.test:8000/a.html",
            "http://web-platform.test:8000/b.html",
            None,
        ));
        // Cross-origin iframe without COEP/CORP is blocked.
        let rows = vec![(
            "http://not-web-platform.test:8000/b.html".to_string(),
            Arc::new(empty_hdrs),
        )];
        assert!(iframe_blocked_by_coep(
            "http://web-platform.test:8000/a.html",
            "http://not-web-platform.test:8000/b.html",
            Some(&rows),
        ));
        // Cross-origin iframe with CORP: cross-origin is allowed.
        let mut corp_hdrs = HashMap::new();
        corp_hdrs.insert(
            "Cross-Origin-Resource-Policy".to_string(),
            "cross-origin".to_string(),
        );
        let rows_ok = vec![(
            "http://not-web-platform.test:8000/b.html".to_string(),
            Arc::new(corp_hdrs),
        )];
        assert!(!iframe_blocked_by_coep(
            "http://web-platform.test:8000/a.html",
            "http://not-web-platform.test:8000/b.html",
            Some(&rows_ok),
        ));
    }
}
