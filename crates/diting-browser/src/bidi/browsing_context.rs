//! W3C WebDriver BiDi `browsingContext` domain:
//! `activate`, `captureScreenshot`, `close`, `create`, `getTree`,
//! `handleUserPrompt`, `locateNodes`, `navigate`, `print`, `reload`,
//! `setViewport`, `traverseHistory`.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::collections::HashSet;
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(feature = "screenshot")]
use diting::diting_js::ops::blit_rgba_clipped;
#[cfg(feature = "screenshot")]
use diting::diting_layout::image::{DecodedImage, encode_jpeg_rgb, encode_png_rgba};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::session::{EmulateOp, PageOp, SameDocumentKind, SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{
    BidiContextRef, BidiHub, BidiSession, DEFAULT_USER_CONTEXT, close_bidi_context,
    create_bidi_context, emit_console_calls, emit_event, emit_event_locked, new_realm_id,
    now_millis, realm_info_json, resolve_context,
};
use super::remote_value::BIDI_SERIALIZE_HELPER_JS;

type Res = Result<Value, BidiError>;
type FrameTriple = (String, String, String);
type NetEvents = Vec<diting::diting_browser::page::NetworkEvent>;
type ConsoleCalls = Vec<(String, String, String)>;
const MAX_SAFE_UINT: u64 = 9_007_199_254_740_991;

struct NavGuard(Arc<watch::Sender<bool>>);
impl NavGuard {
    fn arm(tx: Arc<watch::Sender<bool>>) -> Self {
        let _ = tx.send_replace(true);
        Self(tx)
    }
}
impl Drop for NavGuard {
    fn drop(&mut self) {
        let _ = self.0.send_replace(false);
    }
}

/// Dispatch any `browsingContext.*` command for active session `sid`.
pub(crate) async fn dispatch(hub: &BidiHub, sid: &str, method: &str, p: &Value) -> Res {
    match method {
        "browsingContext.activate" => handle_activate(hub, sid, p).await,
        "browsingContext.captureScreenshot" => handle_capture_screenshot(hub, sid, p).await,
        "browsingContext.close" => handle_close(hub, sid, p).await,
        "browsingContext.create" => handle_create(hub, sid, p).await,
        "browsingContext.getTree" => handle_get_tree(hub, sid, p).await,
        "browsingContext.handleUserPrompt" => handle_user_prompt(hub, sid, p).await,
        "browsingContext.locateNodes" => handle_locate_nodes(hub, sid, p).await,
        "browsingContext.navigate" => handle_navigate(hub, sid, p).await,
        "browsingContext.print" => handle_print(hub, sid, p).await,
        "browsingContext.reload" => handle_reload(hub, sid, p).await,
        "browsingContext.setViewport" => handle_set_viewport(hub, sid, p).await,
        "browsingContext.traverseHistory" => handle_traverse_history(hub, sid, p).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown command: {method}"
        ))),
    }
}

fn bad_arg(m: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(m)
}
fn no_sess() -> BidiError {
    BidiError::invalid_session_id("session not found")
}
fn no_frame(id: &str) -> BidiError {
    BidiError::no_such_frame(format!("unknown context: {id}"))
}
#[cfg(feature = "screenshot")]
fn bad_cap(m: impl Into<String>) -> BidiError {
    BidiError::unable_to_capture_screen(m)
}

fn req_str<'a>(p: &'a Value, k: &str) -> Result<&'a str, BidiError> {
    p.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad_arg(format!("missing required string '{k}'")))
}
fn opt_as<'a, T>(
    p: &'a Value,
    k: &str,
    f: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, BidiError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => f(v)
            .map(Some)
            .ok_or_else(|| bad_arg(format!("invalid '{k}'"))),
    }
}
fn opt_str<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>, BidiError> {
    opt_as(p, k, Value::as_str)
}
fn opt_bool(p: &Value, k: &str) -> Result<Option<bool>, BidiError> {
    opt_as(p, k, Value::as_bool)
}
fn opt_u64(p: &Value, k: &str) -> Result<Option<u64>, BidiError> {
    opt_as(p, k, |v| v.as_u64().filter(|&n| n <= MAX_SAFE_UINT))
}
#[cfg(feature = "screenshot")]
fn opt_f64(p: &Value, k: &str) -> Result<Option<f64>, BidiError> {
    opt_as(p, k, Value::as_f64)
}
fn opt_obj<'a>(p: &'a Value, k: &str) -> Result<Option<&'a Value>, BidiError> {
    opt_as(p, k, |v| v.is_object().then_some(v))
}

fn parse_wait(p: &Value) -> Result<&'static str, BidiError> {
    match opt_str(p, "wait")? {
        None | Some("none") => Ok("none"),
        Some("interactive") => Ok("interactive"),
        Some("complete") => Ok("complete"),
        Some(o) => Err(bad_arg(format!("invalid wait: {o}"))),
    }
}

fn js_json(v: &Value) -> String {
    serde_json::to_string(v)
        .unwrap_or_else(|_| "null".into())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

async fn emit_ctx(hub: &BidiHub, sid: &str, c: &BidiContextRef, m: &str, p: Value) {
    emit_event(hub, sid, Some(&c.context_id), Some(&c.user_context), m, p).await;
}

async fn eval_quick(eng: &str, script: String) -> Option<Value> {
    let cmd = send_command(eng, |reply| SessionCommand::EvalPrivileged {
        script,
        timeout_ms: Some(1500),
        reply,
    });
    cmd.await.ok()
}

async fn eval_priv(hub: &BidiHub, sid: &str, cid: &str, eng: &str, script: String, ms: u64) -> Res {
    let cmd = send_command(eng, |reply| SessionCommand::EvalRemotePrivileged {
        script,
        await_promise: false,
        return_by_value: true,
        timeout_ms: Some(ms),
        reply,
    });
    let (out, _, calls, _) = cmd.await.map_err(BidiError::from_session_err)?;
    emit_console_calls(hub, sid, cid, calls).await;
    if let Some(exc) = out.exception {
        return Err(BidiError::unknown_error(exc.text()));
    }
    Ok(out.info.value.unwrap_or(Value::Null))
}

async fn query_viewport(eng: &str) -> (f32, f32, f64) {
    let js = "[window.innerWidth||1280,window.innerHeight||720,Number(window.devicePixelRatio)||1]";
    let v = eval_quick(eng, js.into()).await;
    let n = |i: usize, d: f64| {
        v.as_ref()
            .and_then(|a| a.get(i)?.as_f64())
            .filter(|x| x.is_finite() && *x > 0.0)
            .unwrap_or(d)
    };
    (n(0, 1280.0) as f32, n(1, 720.0) as f32, n(2, 1.0))
}

fn ctx_info(cid: &str, url: &str, uc: &str, parent: Option<&str>, kids: Value, win: &str) -> Value {
    let par = parent.map(Value::from).unwrap_or(Value::Null);
    json!({"context": cid, "url": url, "userContext": uc, "parent": par, "children": kids, "originalOpener": Value::Null, "clientWindow": win})
}

async fn list_child_frames(hub: &BidiHub, sid: &str, cid: &str, eng: &str) -> Vec<FrameTriple> {
    let js = "(function(){var c=globalThis.__diting_cdp;return c&&typeof c.listFrames==='function'?c.listFrames():[];})()";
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
        out.push((fid.to_string(), pid.to_string(), url.to_string()));
    }
    out
}

fn build_kids<'a>(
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
        out.push(ctx_info(fid, url, wu.1, Some(fpid), kids, wu.0));
    }
    Value::Array(out)
}

async fn top_node(
    hub: &BidiHub,
    sid: &str,
    t: &(String, String, String, String),
    max_d: Option<u64>,
) -> Value {
    let (cid, eng, uc, url) = t;
    let kids = if max_d == Some(0) {
        Value::Null
    } else {
        let fs = list_child_frames(hub, sid, cid, eng).await;
        let mut vis = HashSet::from([cid.as_str()]);
        build_kids(cid, (cid, uc), &fs, max_d, &mut vis)
    };
    ctx_info(cid, url, uc, None, kids, cid)
}

pub(crate) async fn handle_get_tree(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let (max_d, root) = (opt_u64(p, "maxDepth")?, opt_str(p, "root")?);
    let tops: Vec<(String, String, String, String)> = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        let mut v = Vec::with_capacity(s.context_order.len());
        for c in &s.context_order {
            if let Some(x) = s.contexts.get(c) {
                v.push((
                    x.context_id.clone(),
                    x.engine_session.clone(),
                    x.user_context.clone(),
                    x.url.clone(),
                ));
            }
        }
        v
    };
    if let Some(rid) = root {
        if let Some(top) = tops.iter().find(|t| t.0 == rid) {
            return Ok(json!({ "contexts": [top_node(hub, sid, top, max_d).await] }));
        }
        for (cid, eng, uc, _) in &tops {
            let fs = list_child_frames(hub, sid, cid, eng).await;
            if let Some((fid, fpid, url)) = fs.iter().find(|x| x.0 == rid) {
                let mut vis = HashSet::from([fid.as_str()]);
                let kids = build_kids(fid, (cid, uc), &fs, max_d, &mut vis);
                return Ok(json!({ "contexts": [ctx_info(fid, url, uc, Some(fpid), kids, cid)] }));
            }
        }
        return Err(no_frame(rid));
    }
    let mut contexts = Vec::with_capacity(tops.len());
    for top in &tops {
        contexts.push(top_node(hub, sid, top, max_d).await);
    }
    Ok(json!({ "contexts": contexts }))
}

pub(crate) async fn handle_create(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let kind = req_str(p, "type")?;
    if !matches!(kind, "tab" | "window") {
        return Err(bad_arg(format!("invalid type: {kind}")));
    }
    let ref_ctx = opt_str(p, "referenceContext")?;
    let uc_p = opt_str(p, "userContext")?;
    let bg = opt_bool(p, "background")?.unwrap_or(false);
    let uc = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        if let Some(rcid) = ref_ctx {
            let rs = s.contexts.get(rcid).ok_or_else(|| no_frame(rcid))?;
            if uc_p.is_some_and(|u| u != rs.user_context) {
                return Err(bad_arg("userContext conflicts with referenceContext"));
            }
            rs.user_context.clone()
        } else {
            uc_p.unwrap_or(DEFAULT_USER_CONTEXT).to_string()
        }
    };
    let (context_id, _) = create_bidi_context(hub, sid, &uc, bg).await?;
    Ok(json!({ "context": context_id }))
}

pub(crate) async fn handle_close(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let _ = opt_bool(p, "promptUnload")?;
    close_bidi_context(hub, sid, cid).await?;
    Ok(json!({}))
}

pub(crate) async fn handle_activate(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let ctx = resolve_context(hub, sid, req_str(p, "context")?).await?;
    let _ = eval_quick(
        &ctx.engine_session,
        "typeof window.focus==='function'&&window.focus()".into(),
    )
    .await;
    Ok(json!({}))
}

fn map_nav_err(err: &'static str) -> BidiError {
    if err.contains("file://") {
        BidiError::unsupported_operation(err)
    } else {
        bad_arg(err)
    }
}

fn resolve_nav_url(raw: &str, base_url: &str) -> Result<String, BidiError> {
    let t = raw.trim();
    if t.is_empty() {
        return Err(bad_arg("URL must not be empty"));
    }
    crate::server::validate_url_framing(t).map_err(bad_arg)?;
    let allow_file = diting::diting_net::client::allow_file_access();
    match crate::server::validate_nav_url(t, allow_file) {
        Ok(()) => Ok(t.to_string()),
        Err(err) => {
            let has_scheme = t
                .split(['/', '?', '#'])
                .next()
                .is_some_and(|h| h.contains(':'));
            if !has_scheme
                && let Ok(base) = url::Url::parse(base_url)
                && matches!(base.scheme(), "http" | "https")
                && let Ok(joined) = base.join(t)
            {
                let s = joined.to_string();
                crate::server::validate_nav_url(&s, allow_file).map_err(map_nav_err)?;
                return Ok(s);
            }
            Err(map_nav_err(err))
        }
    }
}

struct NavLanded {
    url: String,
    title: String,
    same_doc: bool,
    dcl: bool,
    load: bool,
    post_same_doc: Option<(String, SameDocumentKind)>,
}

async fn finish_nav(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    guard: NavGuard,
    meta: (String, String, bool),
    data: (Result<NavLanded, String>, NetEvents, ConsoleCalls),
) -> Res {
    let (nav, target_url, is_hist) = meta;
    let (nav_res, rows, calls) = data;
    let (ts, cid) = (now_millis(), &ctx.context_id);
    let emit = |s: &BidiSession, m: &str, p: Value| {
        emit_event_locked(s, Some(cid), Some(&ctx.user_context), m, p);
    };
    let out = {
        let mut g = hub.lock().await;
        let res = if let Some(s) = g.sessions.get_mut(sid) {
            if !is_hist {
                for row in &rows {
                    for (m, p) in super::network::project_network_event(row, cid, Some(&nav), ts) {
                        emit(s, m, p);
                    }
                }
            }
            match nav_res {
                Ok(landed) => {
                    let mut url = Some(landed.url)
                        .filter(|u| !u.is_empty())
                        .unwrap_or(target_url);
                    let (mut old_r, mut new_r) = (None, None);
                    if let Some(slot) = s.contexts.get_mut(cid) {
                        slot.url = url.clone();
                        slot.title = landed.title;
                        if !landed.same_doc {
                            old_r = Some(std::mem::replace(&mut slot.realm_id, new_realm_id()));
                            slot.sandbox_realms.clear();
                            new_r = Some(realm_info_json(slot, None));
                        }
                    }
                    if landed.same_doc {
                        let ev = json!({"context": cid, "timestamp": ts, "url": url});
                        emit(s, "browsingContext.historyUpdated", ev);
                    } else {
                        if let (Some(old), Some(rinfo)) = (old_r, new_r) {
                            emit(s, "script.realmDestroyed", json!({"realm": old}));
                            emit(s, "script.realmCreated", rinfo);
                        }
                        let b =
                            json!({"context": cid, "navigation": nav, "timestamp": ts, "url": url});
                        if landed.dcl {
                            emit(s, "browsingContext.domContentLoaded", b.clone());
                        }
                        if landed.load {
                            emit(s, "browsingContext.load", b);
                        }
                    }
                    if let Some((sd, kind)) = landed.post_same_doc {
                        if let Some(slot) = s.contexts.get_mut(cid) {
                            slot.url = sd.clone();
                        }
                        let (ev, p) = match kind {
                            SameDocumentKind::Fragment => (
                                "browsingContext.fragmentNavigated",
                                json!({"context": cid, "navigation": Value::Null, "timestamp": ts, "url": sd}),
                            ),
                            SameDocumentKind::History => (
                                "browsingContext.historyUpdated",
                                json!({"context": cid, "timestamp": ts, "url": sd}),
                            ),
                        };
                        emit(s, ev, p);
                        url = sd;
                    }
                    let res = if is_hist {
                        json!({})
                    } else {
                        json!({"navigation": nav, "url": url})
                    };
                    Ok(res)
                }
                Err(msg) => {
                    let ev = json!({"context": cid, "navigation": nav, "timestamp": ts, "url": target_url});
                    emit(s, "browsingContext.navigationFailed", ev);
                    Err(BidiError::unknown_error(msg))
                }
            }
        } else {
            Err(no_sess())
        };
        drop(guard);
        res
    };
    emit_console_calls(hub, sid, cid, calls).await;
    out
}

async fn drive_nav(hub: &BidiHub, sid: &str, ctx: &BidiContextRef, url: String, wait: &str) -> Res {
    let nav_id = uuid::Uuid::new_v4().to_string();
    let started = json!({"context": ctx.context_id, "navigation": nav_id, "timestamp": now_millis(), "url": url});
    emit_ctx(hub, sid, ctx, "browsingContext.navigationStarted", started).await;
    let guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
    let (park, eng) = (wait != "complete", &ctx.engine_session);
    let reply = send_command(eng, |reply| SessionCommand::NavigateCdp {
        url: url.clone(),
        park,
        reply,
    })
    .await;
    let data = match reply {
        Ok((r, rows, _, calls)) => (
            r.map(|resp| {
                let dcl = !resp.parser_parked;
                NavLanded {
                    url: resp.url,
                    title: resp.title.unwrap_or_default(),
                    same_doc: false,
                    dcl,
                    load: dcl && !resp.has_inflight_iframes && !resp.has_pending_parser_media,
                    post_same_doc: resp.post_load_same_doc,
                }
            }),
            rows,
            calls,
        ),
        Err(e) => (
            Err(BidiError::from_session_err(e).message),
            Vec::new(),
            Vec::new(),
        ),
    };
    finish_nav(hub, sid, ctx, guard, (nav_id, url, false), data).await
}

pub(crate) async fn handle_navigate(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let raw = p
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_arg("missing url"))?;
    let wait = parse_wait(p)?;
    let ctx = resolve_context(hub, sid, cid).await?;
    drive_nav(hub, sid, &ctx, resolve_nav_url(raw, &ctx.url)?, wait).await
}

async fn set_cache_disabled(eng: &str, disabled: bool) {
    let op = PageOp::CacheDisabled { disabled };
    let _ = send_command(eng, |reply| SessionCommand::Page { op, reply }).await;
}

pub(crate) async fn handle_reload(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let ic = opt_bool(p, "ignoreCache")?.unwrap_or(false);
    let wait = parse_wait(p)?;
    let ctx = resolve_context(hub, sid, cid).await?;
    let eng = &ctx.engine_session;
    let url = send_command(eng, |reply| SessionCommand::Url { reply })
        .await
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| ctx.url.clone());
    let bypass = |g: &super::hub::BidiHubState| {
        g.sessions
            .get(sid)
            .is_some_and(|s| s.cache_behavior_global == "bypass")
    };
    let toggled = ic && !bypass(&*hub.lock().await);
    if toggled {
        set_cache_disabled(eng, true).await;
    }
    let res = drive_nav(hub, sid, &ctx, url, wait).await;
    if toggled && !bypass(&*hub.lock().await) {
        set_cache_disabled(eng, false).await;
    }
    res
}

pub(crate) async fn handle_traverse_history(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let delta = p
        .get("delta")
        .and_then(Value::as_i64)
        .ok_or_else(|| bad_arg("invalid delta"))?;
    let ctx = resolve_context(hub, sid, cid).await?;
    let eng = &ctx.engine_session;
    let (entries, cur) = send_command(eng, |reply| SessionCommand::NavigationHistory { reply })
        .await
        .map_err(BidiError::from_session_err)?;
    let target = (cur as i128) + (delta as i128);
    if target < 0 || target >= (entries.len() as i128) {
        return Err(BidiError::no_such_history_entry(format!(
            "delta {delta} out of bounds"
        )));
    }
    if delta == 0 {
        return Ok(json!({}));
    }
    let idx = target as usize;
    let url = entries.get(idx).cloned().unwrap_or_else(|| ctx.url.clone());
    let nav_id = uuid::Uuid::new_v4().to_string();
    let guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
    let cmd = send_command(eng, |reply| SessionCommand::NavigateHistoryCdp {
        index: idx,
        reply,
    });
    let data = match cmd.await {
        Ok((r, _, _, calls)) => (
            r.map(|resp| NavLanded {
                url: resp.url,
                title: resp.title.unwrap_or_default(),
                same_doc: resp.same_document,
                dcl: true,
                load: true,
                post_same_doc: None,
            }),
            Vec::new(),
            calls,
        ),
        Err(e) => (
            Err(BidiError::from_session_err(e).message),
            Vec::new(),
            Vec::new(),
        ),
    };
    finish_nav(hub, sid, &ctx, guard, (nav_id, url, true), data).await
}

pub(crate) async fn handle_set_viewport(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let ctx_opt = opt_str(p, "context")?;
    let ucs_opt: Option<Vec<String>> = match p.get("userContexts") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let list: Vec<String> =
                serde_json::from_value(v.clone()).map_err(|_| bad_arg("invalid userContexts"))?;
            if list.is_empty() || list.iter().any(String::is_empty) {
                return Err(bad_arg("invalid userContexts"));
            }
            Some(list)
        }
    };
    if ctx_opt.is_some() == ucs_opt.is_some() {
        return Err(bad_arg("specify exactly one of context or userContexts"));
    }
    let vp: Option<Option<(u32, u32)>> = match p.get("viewport") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) if v.is_object() => {
            let dim = |k| {
                opt_u64(v, k)?
                    .filter(|&n| (1..=16_384).contains(&n))
                    .map(|n| n as u32)
                    .ok_or_else(|| bad_arg(k))
            };
            Some(Some((dim("width")?, dim("height")?)))
        }
        Some(_) => return Err(bad_arg("'viewport' must be object/null")),
    };
    let dpr: Option<Option<f64>> = match p.get("devicePixelRatio") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(
            v.as_f64()
                .filter(|n| n.is_finite() && *n > 0.0 && *n <= 16.0)
                .ok_or_else(|| bad_arg("devicePixelRatio"))?,
        )),
    };
    let engines: Vec<String> = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        if let Some(cid) = ctx_opt {
            vec![
                s.contexts
                    .get(cid)
                    .ok_or_else(|| no_frame(cid))?
                    .engine_session
                    .clone(),
            ]
        } else {
            let ucs = ucs_opt.as_deref().unwrap_or(&[]);
            if let Some(uc) = ucs.iter().find(|u| !s.user_contexts.contains_key(*u)) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown userContext: {uc}"
                )));
            }
            s.contexts
                .values()
                .filter(|x| ucs.iter().any(|u| u == &x.user_context))
                .map(|x| x.engine_session.clone())
                .collect()
        }
    };
    for eng in engines {
        if vp == Some(None) {
            let op = EmulateOp::ClearDeviceMetrics;
            send_command(&eng, |reply| SessionCommand::Emulate { op, reply })
                .await
                .map_err(BidiError::from_session_err)?;
        }
        if vp.flatten().is_some()
            || (vp != Some(None) && dpr.is_some())
            || matches!(dpr, Some(Some(_)))
        {
            let (cw, ch, cd) = query_viewport(&eng).await;
            let (width, height) = vp.flatten().map_or((cw, ch), |(w, h)| (w as f32, h as f32));
            let ratio = match dpr {
                Some(d) => d.unwrap_or(0.0),
                None => cd,
            };
            let op = EmulateOp::DeviceMetrics {
                width,
                height,
                mobile: false,
                ratio,
                panel: None,
                orientation: None,
            };
            send_command(&eng, |reply| SessionCommand::Emulate { op, reply })
                .await
                .map_err(BidiError::from_session_err)?;
        }
    }
    Ok(json!({}))
}

#[cfg(not(feature = "screenshot"))]
pub(crate) async fn handle_capture_screenshot(_: &BidiHub, _: &str, _: &Value) -> Res {
    Err(BidiError::unsupported_operation(
        "screenshot feature disabled",
    ))
}

#[cfg(feature = "screenshot")]
pub(crate) async fn handle_capture_screenshot(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let whole = match opt_str(p, "origin")? {
        None | Some("viewport") => false,
        Some("document") => true,
        Some(o) => return Err(bad_arg(format!("invalid origin: {o}"))),
    };
    let jpeg_q = match opt_obj(p, "format")? {
        None => None,
        Some(fv) => {
            let q = opt_f64(fv, "quality")?;
            if q.is_some_and(|n| !n.is_finite() || !(0.0..=1.0).contains(&n)) {
                return Err(bad_arg("format.quality must be in 0..=1"));
            }
            match req_str(fv, "type")? {
                "image/png" => None,
                "image/jpeg" => Some((q.unwrap_or(0.9) * 100.0).round().clamp(1.0, 100.0) as u8),
                "image/webp" => {
                    return Err(BidiError::unsupported_operation("image/webp not supported"));
                }
                o => return Err(bad_arg(format!("unsupported format.type: {o}"))),
            }
        }
    };
    let ctx = resolve_context(hub, sid, cid).await?;
    let eng = &ctx.engine_session;
    let dpr = query_viewport(eng).await.2.clamp(1.0, 3.0);
    let clip_rect = match opt_obj(p, "clip")? {
        None => None,
        Some(cv) => match req_str(cv, "type")? {
            "box" => {
                let nf = |k| {
                    opt_f64(cv, k)?
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| bad_arg(k))
                };
                let (x, y, w, h) = (nf("x")?, nf("y")?, nf("width")?, nf("height")?);
                if w < 0.0 || h < 0.0 {
                    return Err(bad_arg("clip size must be non-negative"));
                }
                if w == 0.0 || h == 0.0 {
                    return Err(bad_cap("zero-sized clip"));
                }
                Some((x, y, w, h))
            }
            "element" => {
                let sh = req_str(cv.get("element").unwrap_or(&Value::Null), "sharedId")?;
                let lit = js_json(&Value::String(sh.into()));
                let js = format!(
                    "(function(){{{BIDI_SERIALIZE_HELPER_JS}var e=__bidiLookupShared({lit});if(!e||e.nodeType!==1||typeof e.getBoundingClientRect!=='function')return{{__err:1}};var r=e.getBoundingClientRect();return{{x:r.left,y:r.top,w:r.width,h:r.height,sx:window.scrollX||0,sy:window.scrollY||0}};}})()"
                );
                let v = eval_priv(hub, sid, &ctx.context_id, eng, js, 5000).await?;
                if v.get("__err").is_some() {
                    return Err(BidiError::no_such_node(format!("unknown element: {sh}")));
                }
                let f = |k| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                let (w, h) = (f("w"), f("h"));
                if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                    return Err(bad_cap("element has zero dimensions"));
                }
                let (ox, oy) = if whole {
                    (f("sx"), f("sy"))
                } else {
                    (0.0, 0.0)
                };
                Some((f("x") + ox, f("y") + oy, w, h))
            }
            o => return Err(bad_arg(format!("invalid clip.type: {o}"))),
        },
    };
    let out_img = match clip_rect {
        None => capture_and_composite(eng, whole, dpr, None).await?,
        Some((cx, cy, cw, ch)) => {
            let (cut_x, cut_y) = ((cx * dpr).round() as i32, (cy * dpr).round() as i32);
            let cut_w = ((cw * dpr).round() as u32).max(1);
            let cut_h = ((ch * dpr).round() as u32).max(1);
            if u64::from(cut_w).saturating_mul(u64::from(cut_h)) > 64 * 1024 * 1024 {
                return Err(bad_cap("clip exceeds pixel limit"));
            }
            if whole {
                let (ix0, iy0) = (cx.max(0.0), cy.max(0.0));
                let (iw, ih) = (cx + cw - ix0, cy + ch - iy0);
                if iw <= 0.0 || ih <= 0.0 {
                    DecodedImage::new(cut_w, cut_h, vec![255u8; (cut_w * cut_h * 4) as usize])
                } else {
                    let c2 = iw.clamp(1.0, 16_000.0) as f32;
                    let c3 = ih.clamp(1.0, 16_000.0) as f32;
                    let cc = (ix0 as f32, iy0 as f32, c2, c3);
                    let img = capture_and_composite(eng, true, dpr, Some(cc)).await?;
                    let rx = cut_x - (cc.0 as f64 * dpr).round() as i32;
                    let ry = cut_y - (cc.1 as f64 * dpr).round() as i32;
                    if (rx, ry, img.width, img.height) == (0, 0, cut_w, cut_h) {
                        img
                    } else {
                        crop_rgba(&img, rx, ry, cut_w, cut_h)
                    }
                }
            } else {
                let img = capture_and_composite(eng, false, dpr, None).await?;
                crop_rgba(&img, cut_x, cut_y, cut_w, cut_h)
            }
        }
    };
    let b64 = tokio::task::spawn_blocking(move || encode_shot(out_img, jpeg_q))
        .await
        .map_err(|e| bad_cap(format!("encode task failed: {e}")))?
        .map_err(bad_cap)?;
    Ok(json!({ "data": b64 }))
}

#[cfg(feature = "screenshot")]
fn encode_shot(img: DecodedImage, jpeg_q: Option<u8>) -> Result<String, String> {
    let bytes = match jpeg_q {
        None => encode_png_rgba(img.width, img.height, &img.rgba)?,
        Some(q) => {
            let mut rgb = Vec::with_capacity((img.width * img.height * 3) as usize);
            for px in img.rgba.as_chunks::<4>().0 {
                let (a, inv) = (px[3] as u16, 255 - px[3] as u16);
                let c = |v: u8| ((v as u16 * a + 255 * inv) / 255) as u8;
                rgb.extend_from_slice(&[c(px[0]), c(px[1]), c(px[2])]);
            }
            let mut jpeg = Vec::new();
            encode_jpeg_rgb(&mut jpeg, &rgb, img.width, img.height, q)
                .map_err(|e| format!("jpeg encode failed: {e}"))?;
            jpeg
        }
    };
    Ok(STANDARD.encode(bytes))
}

#[cfg(feature = "screenshot")]
async fn capture_and_composite(
    eng: &str,
    full_page: bool,
    dpr: f64,
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<DecodedImage, BidiError> {
    let origin = clip.map_or((0.0, 0.0), |c| (c.0 as f64, c.1 as f64));
    let cap = send_command(eng, |reply| SessionCommand::CaptureRgba {
        full_page,
        scale: dpr as f32,
        clip,
        reply,
    })
    .await;
    let (w, h, rgba) = cap.map_err(|e| bad_cap(BidiError::from_session_err(e).message))?;
    let mut img = DecodedImage::new(w, h, rgba);
    let wjs = if full_page { "true" } else { "false" };
    let js = format!(
        "(function(){{var ls=document.querySelectorAll('iframe'),c=globalThis.__diting_cdp,sx=window.scrollX||0,sy=window.scrollY||0,out=[];for(var i=0;i<ls.length;i++){{var f=ls[i],d=null;try{{d=f.contentDocument;}}catch(_){{}}if(!d||!d.documentElement)continue;var r=f.getBoundingClientRect();if(!r||r.width<=0||r.height<=0)continue;var h=c&&c.iframeHandles?c.iframeHandles(f):null,id=(h&&h.doc)||d,re=(id&&id._root)||d.documentElement,n=re&&globalThis._nodeId?globalThis._nodeId(re):null;if(n!=null)out.push([r.left+({wjs}?sx:0),r.top+({wjs}?sy:0),Math.round(r.width),Math.round(r.height),n]);}}return out;}})()"
    );
    let rows: Vec<(f64, f64, f64, f64, u32)> = eval_quick(eng, js)
        .await
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let (bw, bh) = (img.width as usize, img.height as usize);
    for (x, y, cw, ch, nid) in rows.into_iter().take(32) {
        if !x.is_finite() || !y.is_finite() || cw <= 0.0 || ch <= 0.0 {
            continue;
        }
        let cwf = (cw as f32).clamp(1.0, 4096.0);
        let chf = (ch as f32).clamp(1.0, 4096.0);
        let mut eff = (dpr as f32).clamp(0.1, 4.0);
        let est = ((cwf * eff).ceil() as u64).saturating_mul((chf * eff).ceil() as u64);
        if est > 16_777_216 {
            eff = (eff as f64 * (16_777_216.0 / est as f64).sqrt()).max(0.1) as f32;
        }
        let cmd = send_command(eng, |reply| SessionCommand::SubdocRaster {
            root_nid: nid,
            width: cwf,
            height: chf,
            scale: eff,
            reply,
        });
        if let Ok(Some((sw, sh, src))) = cmd.await {
            let dst = Arc::make_mut(&mut img.rgba);
            let dx = ((x - origin.0) * dpr).round() as i64;
            let dy = ((y - origin.1) * dpr).round() as i64;
            blit_rgba_clipped(dst, bw, bh, &src, sw as usize, sh as usize, dx, dy);
        }
    }
    Ok(img)
}

#[cfg(feature = "screenshot")]
fn crop_rgba(src: &DecodedImage, cx: i32, cy: i32, cw: u32, ch: u32) -> DecodedImage {
    let (lx, ly) = (cx.min(0).unsigned_abs(), cy.min(0).unsigned_abs());
    let (sx, sy) = (cx.max(0) as usize, cy.max(0) as usize);
    let copy_w = cw
        .saturating_sub(lx)
        .min(src.width.saturating_sub(sx as u32)) as usize;
    let copy_h = ch
        .saturating_sub(ly)
        .min(src.height.saturating_sub(sy as u32)) as usize;
    let mut rgba = vec![255u8; (cw as usize).saturating_mul(ch as usize).saturating_mul(4)];
    let row_b = copy_w.saturating_mul(4);
    for r in 0..copy_h {
        let from = ((sy + r) * src.width as usize + sx) * 4;
        let to = ((ly as usize + r) * cw as usize + lx as usize) * 4;
        if row_b > 0 && from + row_b <= src.rgba.len() && to + row_b <= rgba.len() {
            rgba[to..to + row_b].copy_from_slice(&src.rgba[from..from + row_b]);
        }
    }
    DecodedImage::new(cw, ch, rgba)
}

#[cfg(not(all(feature = "screenshot", feature = "authoring")))]
pub(crate) async fn handle_print(_: &BidiHub, _: &str, _: &Value) -> Res {
    Err(BidiError::unsupported_operation(
        "print requires screenshot and authoring features",
    ))
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
pub(crate) async fn handle_print(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    use crate::session::PrintToPdfError;
    let cid = req_str(p, "context")?;
    let _ = (opt_bool(p, "background")?, opt_bool(p, "shrinkToFit")?);
    let landscape = match opt_str(p, "orientation")? {
        None | Some("portrait") => false,
        Some("landscape") => true,
        Some(o) => return Err(bad_arg(format!("invalid orientation: {o}"))),
    };
    let scale = opt_f64(p, "scale")?.unwrap_or(1.0);
    if !scale.is_finite() || !(0.1..=2.0).contains(&scale) {
        return Err(bad_arg("scale must be in 0.1..=2.0"));
    }
    let cm = |obj: Option<&Value>, k: &str, def: f64, pos: bool| -> Result<f64, BidiError> {
        let n = obj.map_or(Ok(None), |o| opt_f64(o, k))?.unwrap_or(def);
        if !n.is_finite() || n > 2540.0 || if pos { n <= 0.0 } else { n < 0.0 } {
            return Err(bad_arg(format!("invalid print '{k}'")));
        }
        Ok(n / 2.54)
    };
    let (m, pg) = (opt_obj(p, "margin")?, opt_obj(p, "page")?);
    let (mt, mb) = (cm(m, "top", 1.0, false)?, cm(m, "bottom", 1.0, false)?);
    let (ml, mr) = (cm(m, "left", 1.0, false)?, cm(m, "right", 1.0, false)?);
    let (pw, ph) = (
        cm(pg, "width", 21.59, true)?,
        cm(pg, "height", 27.94, true)?,
    );
    let page_ranges = match p.get("pageRanges") {
        None | Some(Value::Null) => String::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                let s = v.as_str().map(str::to_string).or_else(|| {
                    v.as_u64()
                        .filter(|&n| (1..=MAX_SAFE_UINT).contains(&n))
                        .map(|n| n.to_string())
                });
                out.push(s.ok_or_else(|| bad_arg("invalid pageRanges entry"))?);
            }
            out.join(",")
        }
        _ => return Err(bad_arg("pageRanges must be array")),
    };
    let (paper_w_in, paper_h_in) = if landscape { (ph, pw) } else { (pw, ph) };
    let ctx = resolve_context(hub, sid, cid).await?;
    let cmd = send_command(&ctx.engine_session, |reply| SessionCommand::PrintToPdf {
        paper_w_in,
        paper_h_in,
        margin_top: mt,
        margin_bottom: mb,
        margin_left: ml,
        margin_right: mr,
        scale,
        page_ranges,
        reply,
    });
    let pdf = cmd
        .await
        .map_err(BidiError::from_session_err)?
        .map_err(|e| match e {
            PrintToPdfError::InvalidParams(m) | PrintToPdfError::Refused(m) => bad_arg(m),
            PrintToPdfError::Failed(m) => BidiError::unknown_error(m),
        })?;
    let b64 = tokio::task::spawn_blocking(move || STANDARD.encode(&pdf))
        .await
        .map_err(|e| BidiError::unknown_error(format!("PDF encode failed: {e}")))?;
    Ok(json!({ "data": b64 }))
}

const LOCATE_JS: &str = concat!(
    "var roots=[];if(cfg.startNodes){for(var si=0;si<cfg.startNodes.length;si++){var sn=__bidiLookupShared(cfg.startNodes[si]);if(!sn)return{__err:'no_such_node',__msg:'unknown startNode'};roots.push(sn);}}else{roots.push(document);}",
    "var found=[],seen=new Set(),cap=cfg.maxNodeCount||0;function add(n){if(!n||seen.has(n))return;seen.add(n);found.push(n);}var loc=cfg.locator;",
    "if(loc.type==='css'){for(var ri=0;ri<roots.length;ri++){var r=roots[ri];if(typeof r.querySelectorAll!=='function')continue;var list;try{list=r.querySelectorAll(loc.value);}catch(e){return{__err:'invalid_selector',__msg:String(e&&e.message||e)};}for(var i=0;i<list.length;i++){add(list[i]);if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "else if(loc.type==='xpath'){for(var ri=0;ri<roots.length;ri++){var snap;try{snap=document.evaluate(loc.value,roots[ri],null,7,null);}catch(e){return{__err:'invalid_selector',__msg:String(e&&e.message||e)};}for(var i=0;i<snap.snapshotLength;i++){add(snap.snapshotItem(i));if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "else if(loc.type==='innerText'){var nd=loc.ignoreCase?loc.value.toLowerCase():loc.value,pt=loc.matchType==='partial',md=loc.maxDepth;function hit(el){var t=((typeof el.innerText==='string')?el.innerText:(el.textContent||'')).trim();if(loc.ignoreCase)t=t.toLowerCase();return pt?t.indexOf(nd)!==-1:t===nd;}function walk(n,d){if(!n||(cap&&found.length>=cap))return false;var ch=false,ks=n.children||[];if(md==null||d<md){for(var i=0;i<ks.length;i++){if(walk(ks[i],d+1))ch=true;}}if(ch)return true;if(n.nodeType===1&&hit(n)){add(n);return true;}return false;}for(var ri=0;ri<roots.length;ri++){var st=roots[ri].nodeType===9?(roots[ri].body||roots[ri].documentElement):roots[ri];if(st)walk(st,0);}}",
    "else if(loc.type==='context'){var tg=(__bidiC&&typeof __bidiC.findIframeById==='function')?__bidiC.findIframeById(loc.context):null;if(tg){for(var ri=0;ri<roots.length;ri++){var r=roots[ri];if(r===document||r===tg||(typeof r.contains==='function'&&r.contains(tg))){add(tg);break;}}}}",
    "else if(loc.type==='accessibility'){var rm={button:'button',textarea:'textbox',img:'img',nav:'navigation',main:'main',aside:'complementary',ul:'list',ol:'list',li:'listitem',table:'table',tr:'row',td:'cell',th:'columnheader',form:'form',dialog:'dialog',article:'article',option:'option',progressbar:'progressbar'},im={checkbox:'checkbox',radio:'radio',button:'button',submit:'button',reset:'button',search:'searchbox',number:'spinbutton',range:'slider'};function roleOf(e){var x=e.getAttribute&&e.getAttribute('role');if(x)return x.trim().split(/\\s+/)[0].toLowerCase();var t=(e.localName||'').toLowerCase();if(rm[t])return rm[t];if(t==='a'&&e.hasAttribute('href'))return'link';if(t==='select')return e.multiple?'listbox':'combobox';if(/^h[1-6]$/.test(t))return'heading';if(t==='input')return im[(e.getAttribute('type')||'text').toLowerCase()]||'textbox';return'';}function nameOf(e){var lb=e.getAttribute&&e.getAttribute('aria-labelledby');if(lb){var ps=lb.trim().split(/\\s+/).map(function(id){var x=document.getElementById(id);return x?(x.textContent||'').trim():'';}).filter(Boolean);if(ps.length)return ps.join(' ');}var al=e.getAttribute&&e.getAttribute('aria-label');if(al!=null&&al.trim()!=='')return al.trim();if(e.id){var l=document.querySelector('label[for='+JSON.stringify(e.id)+']');if(l)return(l.textContent||'').trim();}var alt=e.getAttribute&&e.getAttribute('alt');if(alt!=null&&alt.trim()!=='')return alt.trim();if((e.localName||'').toLowerCase()==='input'){var it=(e.getAttribute('type')||'text').toLowerCase();if((it==='button'||it==='submit'||it==='reset')&&e.value)return String(e.value).trim();var ph=e.getAttribute('placeholder');if(ph)return ph.trim();}var tl=e.getAttribute&&e.getAttribute('title');if(tl!=null&&tl.trim()!=='')return tl.trim();return(e.innerText!=null?e.innerText:(e.textContent||'')).trim();}var wr=loc.role!=null?String(loc.role).toLowerCase():null,wn=loc.name!=null?String(loc.name):null;for(var ri=0;ri<roots.length;ri++){var ls=typeof roots[ri].querySelectorAll==='function'?roots[ri].querySelectorAll('*'):[];for(var i=0;i<ls.length;i++){var e=ls[i];if(wr!==null&&roleOf(e)!==wr)continue;if(wn!==null&&nameOf(e)!==wn)continue;if(wr===null&&wn===null&&!roleOf(e))continue;add(e);if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "var nodes=[];for(var fi=0;fi<found.length;fi++)nodes.push(__bidiSerialize(found[fi],cfg.serOpts));return{nodes:nodes};"
);

pub(crate) async fn handle_locate_nodes(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let (cid, max_count) = (req_str(p, "context")?, opt_u64(p, "maxNodeCount")?);
    if max_count == Some(0) {
        return Err(bad_arg("maxNodeCount must be >= 1"));
    }
    let start_ids: Option<Vec<String>> = match p.get("startNodes") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) if !arr.is_empty() => Some(
            arr.iter()
                .map(|x| req_str(x, "sharedId").map(str::to_string))
                .collect::<Result<Vec<_>, _>>()?,
        ),
        _ => return Err(bad_arg("startNodes must be non-empty array")),
    };
    let loc = opt_obj(p, "locator")?.ok_or_else(|| bad_arg("missing locator"))?;
    let lv = || {
        loc.get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_arg("value"))
    };
    let loc_spec = match loc.get("type").and_then(Value::as_str) {
        Some(t @ ("css" | "xpath")) => json!({"type": t, "value": lv()?}),
        Some("innerText") => {
            let mt = match opt_str(loc, "matchType")? {
                None | Some("full") => "full",
                Some("partial") => "partial",
                Some(o) => return Err(bad_arg(format!("invalid matchType: {o}"))),
            };
            let ic = opt_bool(loc, "ignoreCase")?.unwrap_or(false);
            json!({"type": "innerText", "value": lv()?, "ignoreCase": ic, "matchType": mt, "maxDepth": opt_u64(loc, "maxDepth")?})
        }
        Some("context") => {
            let c = req_str(loc.get("value").unwrap_or(&Value::Null), "context")?;
            json!({"type": "context", "context": c})
        }
        Some("accessibility") => {
            let vv = opt_obj(loc, "value")?.ok_or_else(|| bad_arg("accessibility value"))?;
            json!({"type": "accessibility", "name": opt_str(vv, "name")?, "role": opt_str(vv, "role")?})
        }
        _ => return Err(bad_arg("unsupported or missing locator.type")),
    };
    let (mut md, mut mo, mut sh) = (Some(0u64), None, "none");
    if let Some(v) = opt_obj(p, "serializationOptions")? {
        md = match v.get("maxDomDepth") {
            None => Some(0),
            Some(Value::Null) => None,
            _ => opt_u64(v, "maxDomDepth")?,
        };
        mo = opt_u64(v, "maxObjectDepth")?;
        sh = match opt_str(v, "includeShadowTree")? {
            None | Some("none") => "none",
            Some("open") => "open",
            Some("all") => "all",
            Some(o) => return Err(bad_arg(format!("invalid includeShadowTree: {o}"))),
        };
    }
    let ctx = resolve_context(hub, sid, cid).await?;
    let cfg = js_json(&json!({
        "locator": loc_spec, "maxNodeCount": max_count, "startNodes": start_ids,
        "serOpts": {"maxDepth": mo, "maxDomDepth": md, "includeShadowTree": sh, "ownership": "none", "contextId": ctx.context_id}
    }));
    let js = format!("(function(){{{BIDI_SERIALIZE_HELPER_JS}var cfg={cfg};{LOCATE_JS}}})()");
    let val = eval_priv(hub, sid, &ctx.context_id, &ctx.engine_session, js, 10_000).await?;
    if let Some(err) = val.get("__err").and_then(Value::as_str) {
        let msg = val.get("__msg").and_then(Value::as_str).unwrap_or(err);
        return Err(match err {
            "no_such_node" => BidiError::no_such_node(msg),
            "invalid_selector" => BidiError::invalid_selector(msg),
            _ => BidiError::unknown_error(msg),
        });
    }
    Ok(json!({ "nodes": val.get("nodes").cloned().unwrap_or_else(|| Value::Array(Vec::new())) }))
}

pub(crate) async fn handle_user_prompt(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str(p, "context")?;
    let accept = opt_bool(p, "accept")?.unwrap_or(true);
    let text = opt_str(p, "userText")?.map(str::to_string);
    if text.as_deref().is_some_and(|s| s.len() > 1024 * 1024) {
        return Err(bad_arg("userText exceeds 1 MiB limit"));
    }
    let ctx = resolve_context(hub, sid, cid).await?;
    let dlg = ctx
        .pending_dialog
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| BidiError::no_such_alert("no active user prompt"))?;
    let _ = dlg.resolver.send((accept, text.clone()));
    let mut pl = json!({"context": ctx.context_id, "accepted": accept, "type": dlg.kind});
    if let Some(t) = text {
        pl["userText"] = json!(t);
    }
    emit_ctx(hub, sid, &ctx, "browsingContext.userPromptClosed", pl).await;
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_url_validation_and_relative_resolution() {
        assert_eq!(
            resolve_nav_url("https://example.com/a", "about:blank").unwrap(),
            "https://example.com/a"
        );
        assert_eq!(
            resolve_nav_url("about:blank", "about:blank").unwrap(),
            "about:blank"
        );
        assert_eq!(
            resolve_nav_url("/sub?x=1", "https://example.com/dir/page").unwrap(),
            "https://example.com/sub?x=1"
        );
        assert_eq!(
            resolve_nav_url("javascript:alert(1)", "https://example.com")
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            resolve_nav_url("not-a-url", "about:blank")
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(parse_wait(&json!({})).unwrap(), "none");
        assert_eq!(
            parse_wait(&json!({"wait": "interactive"})).unwrap(),
            "interactive"
        );
        assert_eq!(
            parse_wait(&json!({"wait": "complete"})).unwrap(),
            "complete"
        );
        assert_eq!(
            parse_wait(&json!({"wait": "bogus"})).unwrap_err().error,
            "invalid argument"
        );
    }

    #[test]
    fn frame_tree_respects_max_depth_and_cycles() {
        let frames = vec![
            ("f1".into(), "top".into(), "https://a/1".into()),
            ("f2".into(), "f1".into(), "https://a/2".into()),
        ];
        assert_eq!(
            build_kids(
                "top",
                ("top", "default"),
                &frames,
                Some(0),
                &mut HashSet::from(["top"])
            ),
            Value::Null
        );
        let d1 = build_kids(
            "top",
            ("top", "default"),
            &frames,
            Some(1),
            &mut HashSet::from(["top"]),
        );
        assert_eq!(d1[0]["context"], "f1");
        assert_eq!(d1[0]["children"], Value::Null);
        let d2 = build_kids(
            "top",
            ("top", "default"),
            &frames,
            None,
            &mut HashSet::from(["top"]),
        );
        assert_eq!(d2[0]["children"][0]["context"], "f2");
        assert_eq!(d2[0]["children"][0]["children"], json!([]));
    }
}
