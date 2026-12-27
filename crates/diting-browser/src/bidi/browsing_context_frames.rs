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
            try{if(fe&&typeof fe.getAttribute==='function')rawSrc=fe.getAttribute('src')||'';}catch(_){}\
            var intended='';\
            try{\
                if(rawSrc){\
                    var pdoc=(fe&&fe.ownerDocument)||document;\
                    var base=(pdoc&&pdoc.baseURI)||(globalThis.location&&globalThis.location.href)||'';\
                    intended=base?(''+new URL(rawSrc,base)):rawSrc;\
                }\
            }catch(_){intended=rawSrc;}\
            var itemUrl=(item&&item.url)||'';\
            var isDataSrc=/^\\s*data:/i.test(rawSrc);\
            var blockedXfo=(docUrl==='data:text/html,'||itemUrl==='data:text/html,')&&!isDataSrc&&!!intended;\
            var isHttp=/^https?:/i.test(intended);\
            var blockedCsp=!blockedXfo&&isHttp&&(!h||!h.doc||docUrl===''||docUrl==='about:blank');\
            if(typeof fh==='function'&&!blockedXfo&&!blockedCsp){\
                if(h&&h.win){try{fh(h.win,id);}catch(_){}}\
                else if(fe&&c.iframeHandles){try{var hl=c.iframeHandles(fe,true);if(hl&&hl.win)fh(hl.win,id);}catch(_){}}\
            }\
            out.push({\
                frameId:id,\
                parentFrameId:(item&&item.parentFrameId)||'',\
                url:itemUrl||'about:blank',\
                intendedUrl:intended||itemUrl||'about:blank',\
                blockedXfo:blockedXfo,\
                blockedCsp:blockedCsp\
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
        out.push(ChildFrameProbe {
            frame_id: fid.to_string(),
            parent_id: pid.to_string(),
            url: url.to_string(),
            intended_url: intended.to_string(),
            blocked_xfo,
            blocked_csp,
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
    for probe in &probes {
        if let Some(existing) = session.extras.child_frames.get_mut(&probe.frame_id) {
            existing.parent_context_id = probe.parent_id.clone();
            existing.top_context_id = top_cid.to_string();
            existing.user_context = uc.clone();
            existing.url = probe.url.clone();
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

    if emit_events && !newly_created.is_empty() {
        for probe in &newly_created {
            let blocked_coep =
                coep_req && iframe_blocked_by_coep(&top_url, &probe.intended_url, resp_headers);
            let is_blocked = probe.blocked_xfo || (settled && probe.blocked_csp) || blocked_coep;
            let nav_url = if is_blocked {
                probe.intended_url.as_str()
            } else {
                probe.url.as_str()
            };
            let planned = is_blocked || nav_url != "about:blank";
            let created = json!({
                "context": probe.frame_id, "url": "about:blank", "userContext": uc,
                "parent": probe.parent_id, "children": Value::Null,
                "originalOpener": Value::Null, "clientWindow": cw,
                "hasPlannedNavigation": planned,
            });
            emit_event_locked(
                session,
                Some(&probe.frame_id),
                Some(&uc),
                "browsingContext.contextCreated",
                created,
            );
            if is_blocked {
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
                let ev = json!({
                    "context": probe.frame_id, "navigation": child_nav, "timestamp": ts,
                    "url": nav_url, "userContext": uc,
                });
                for m in [
                    "browsingContext.navigationStarted",
                    "browsingContext.navigationCommitted",
                    "browsingContext.domContentLoaded",
                    "browsingContext.load",
                ] {
                    emit_event_locked(session, Some(&probe.frame_id), Some(&uc), m, ev.clone());
                }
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
            let planned = url != "about:blank";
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
        }
        _ => {}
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
