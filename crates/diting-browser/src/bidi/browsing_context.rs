//! W3C WebDriver BiDi `browsingContext` domain:
//! `activate`, `captureScreenshot`, `close`, `create`, `getTree`,
//! `handleUserPrompt`, `locateNodes`, `navigate`, `print`, `reload`,
//! `setViewport`, `traverseHistory`.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

#[path = "browsing_context_extra.rs"]
mod browsing_context_extra;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use serde_json::{Value, json};
use tokio::sync::watch;

use crate::session::{EmulateOp, PageOp, SameDocumentKind, SessionCommand, send_command};

use self::browsing_context_extra::{
    create_bidi_context_ex, drive_child_nav, handle_capture_screenshot, handle_locate_nodes,
    handle_print,
};
use super::browsing_context_frames::{
    build_kids, ctx_info_root, drain_old_child_frames_locked, has_coep_require_corp,
    sync_child_frames, sync_child_frames_with_resp,
};
use super::envelope::BidiError;
use super::hub::{
    BidiContextRef, BidiContextSlot, BidiHub, BidiSession, DEFAULT_USER_CONTEXT,
    close_bidi_context, emit_console_calls, emit_event, emit_event_locked, new_realm_id,
    now_millis, realm_info_json, resolve_context,
};

type Res = Result<Value, BidiError>;
type NetEvents = Vec<diting::diting_browser::page::NetworkEvent>;
type ConsoleCalls = Vec<(String, String, String)>;
const MAX_SAFE_UINT: u64 = 9_007_199_254_740_991;
const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
const MIN_SAFE_INT: i64 = -9_007_199_254_740_991;
const MAX_BIDI_NAV_URL_LEN: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
struct UcViewportOverride {
    viewport: Option<(u32, u32)>,
    dpr: Option<f64>,
}

type UcViewportMap = HashMap<(String, String), UcViewportOverride>;

fn uc_viewports() -> &'static StdMutex<UcViewportMap> {
    static MAP: OnceLock<StdMutex<UcViewportMap>> = OnceLock::new();
    MAP.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn uc_viewport_get(sid: &str, uc: &str) -> Option<UcViewportOverride> {
    let map = uc_viewports().lock().unwrap_or_else(|e| e.into_inner());
    map.get(&(sid.to_string(), uc.to_string())).copied()
}

fn uc_viewport_update(
    sid: &str,
    ucs: &[String],
    vp: Option<Option<(u32, u32)>>,
    dpr: Option<Option<f64>>,
    live_sids: &HashSet<String>,
) {
    let mut map = uc_viewports().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|(s, _), _| live_sids.contains(s));
    for uc in ucs {
        let key = (sid.to_string(), uc.clone());
        let entry = map.entry(key.clone()).or_default();
        if let Some(v) = vp {
            entry.viewport = v;
        }
        if let Some(d) = dpr {
            entry.dpr = d;
        }
        if entry.viewport.is_none() && entry.dpr.is_none() {
            map.remove(&key);
        }
    }
}

pub(crate) fn effective_cw(slot: &BidiContextSlot) -> String {
    if slot.meta.client_window.is_empty() {
        slot.context_id.clone()
    } else {
        slot.meta.client_window.clone()
    }
}

/// Update `document.visibilityState`, `document.hidden`, and `document.hasFocus`
/// on an engine session without clearing `document.activeElement`.
async fn set_doc_vis_focus(eng: &str, visible: Option<bool>, focused: bool) {
    let foc = if focused { "true" } else { "false" };
    let vis_js = match visible {
        Some(true) => {
            "var ns='visible',nh=false,ch=document.visibilityState!==ns;\
             Object.defineProperty(document,'visibilityState',{value:ns,configurable:true,enumerable:true});\
             Object.defineProperty(document,'hidden',{value:nh,configurable:true,enumerable:true});\
             if(ch)document.dispatchEvent(new Event('visibilitychange'));"
        }
        Some(false) => {
            "var ns='hidden',nh=true,ch=document.visibilityState!==ns;\
             Object.defineProperty(document,'visibilityState',{value:ns,configurable:true,enumerable:true});\
             Object.defineProperty(document,'hidden',{value:nh,configurable:true,enumerable:true});\
             if(ch)document.dispatchEvent(new Event('visibilitychange'));"
        }
        None => "",
    };
    let focus_call = if focused {
        "if(typeof window.focus==='function')window.focus();"
    } else {
        ""
    };
    let script = format!(
        "(function(){{try{{\
         Object.defineProperty(document,'hasFocus',{{value:function(){{return {foc};}},configurable:true,writable:true}});\
         {vis_js}{focus_call}\
         }}catch(e){{}}}})()"
    );
    let _ = eval_quick(eng, script).await;
}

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
        "browsingContext.startScreencast" => {
            super::screencast::handle_start_screencast(hub, sid, p).await
        }
        "browsingContext.stopScreencast" => {
            super::screencast::handle_stop_screencast(hub, sid, p).await
        }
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
fn req_str_any<'a>(p: &'a Value, k: &str) -> Result<&'a str, BidiError> {
    p.get(k)
        .and_then(Value::as_str)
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

pub(crate) async fn eval_priv(
    hub: &BidiHub,
    sid: &str,
    cid: &str,
    eng: &str,
    script: String,
    ms: u64,
) -> Res {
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

struct TopSnap {
    cid: String,
    eng: String,
    uc: String,
    url: String,
    cw: String,
    opener: Option<String>,
}

async fn top_node(hub: &BidiHub, sid: &str, t: &TopSnap, max_d: Option<u64>) -> Value {
    let kids = if max_d == Some(0) {
        Value::Null
    } else {
        let fs = sync_child_frames(hub, sid, &t.cid, &t.eng, false).await;
        let mut vis = HashSet::from([t.cid.as_str()]);
        build_kids(&t.cid, (&t.cw, &t.uc), &fs, max_d, &mut vis)
    };
    let mut info = ctx_info_root(&t.cid, &t.url, &t.uc, None, kids, &t.cw);
    if let Some(ref op) = t.opener {
        info["originalOpener"] = json!(op);
    }
    info
}

/// Drive a popup's planned initial navigation through the standard BiDi
/// `browsingContext.navigate` pipeline (`wait: "complete"`).
pub(crate) async fn navigate_popup_url(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    url: &str,
) -> Res {
    handle_navigate(
        hub,
        sid,
        &json!({ "context": context_id, "url": url, "wait": "complete" }),
    )
    .await
}

pub(crate) async fn handle_get_tree(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let (max_d, root) = (opt_u64(p, "maxDepth")?, opt_str(p, "root")?);
    let (tops, hint_top): (Vec<TopSnap>, Option<String>) = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        let hint = root
            .and_then(|r| s.extras.child_frames.get(r))
            .map(|cf| cf.top_context_id.clone());
        let mut v = Vec::with_capacity(s.context_order.len());
        for c in &s.context_order {
            if let Some(x) = s.contexts.get(c) {
                v.push(TopSnap {
                    cid: x.context_id.clone(),
                    eng: x.engine_session.clone(),
                    uc: x.user_context.clone(),
                    url: x.url.clone(),
                    cw: effective_cw(x),
                    opener: x.meta.original_opener.clone(),
                });
            }
        }
        (v, hint)
    };
    if let Some(rid) = root {
        if let Some(top) = tops.iter().find(|t| t.cid == rid) {
            return Ok(json!({ "contexts": [top_node(hub, sid, top, max_d).await] }));
        }
        let mut ordered: Vec<&TopSnap> = Vec::with_capacity(tops.len());
        if let Some(ref h) = hint_top
            && let Some(t) = tops.iter().find(|t| &t.cid == h)
        {
            ordered.push(t);
        }
        for t in &tops {
            if hint_top.as_deref() != Some(t.cid.as_str()) {
                ordered.push(t);
            }
        }
        for t in ordered {
            let fs = sync_child_frames(hub, sid, &t.cid, &t.eng, false).await;
            if let Some((fid, fpid, url)) = fs.iter().find(|x| x.0 == rid) {
                let mut vis = HashSet::from([fid.as_str()]);
                let kids = build_kids(fid, (&t.cw, &t.uc), &fs, max_d, &mut vis);
                return Ok(json!({
                    "contexts": [ctx_info_root(fid, url, &t.uc, Some(fpid), kids, &t.cw)]
                }));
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
    let (uc, ref_cw) = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        let (resolved_uc, cw_opt) = if let Some(rcid) = ref_ctx {
            if s.extras.child_frames.contains_key(rcid) {
                return Err(bad_arg("referenceContext must be a top-level context"));
            }
            let rs = s.contexts.get(rcid).ok_or_else(|| no_frame(rcid))?;
            let chosen_uc = uc_p.unwrap_or(&rs.user_context).to_string();
            let cw = if kind == "tab" {
                Some(effective_cw(rs))
            } else {
                None
            };
            (chosen_uc, cw)
        } else {
            (uc_p.unwrap_or(DEFAULT_USER_CONTEXT).to_string(), None)
        };
        if !s.user_contexts.contains_key(&resolved_uc) {
            return Err(BidiError::no_such_user_context(format!(
                "unknown userContext: {resolved_uc}"
            )));
        }
        (resolved_uc, cw_opt)
    };
    let context_id = create_bidi_context_ex(hub, sid, &uc, kind, ref_cw, bg).await?;
    Ok(json!({ "context": context_id, "userContext": uc }))
}

pub(crate) async fn handle_close(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let prompt_unload = opt_bool(p, "promptUnload")?.unwrap_or(false);
    let closed_cw = {
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        if s.extras.child_frames.contains_key(cid) {
            return Err(bad_arg("cannot close a non-top-level browsing context"));
        }
        s.contexts.get(cid).map(effective_cw)
    };
    if prompt_unload {
        let ctx = resolve_context(hub, sid, cid).await?;
        if !check_beforeunload_prompt(hub, sid, &ctx).await? {
            return Ok(json!({}));
        }
    }
    close_bidi_context(hub, sid, cid).await?;
    let reactivate_eng: Option<String> = {
        let mut g = hub.lock().await;
        if let Some(s) = g.sessions.get_mut(sid) {
            s.extras
                .child_frames
                .retain(|_, cf| cf.top_context_id != cid);
            let live_cws: HashSet<String> = s.contexts.values().map(effective_cw).collect();
            s.extras.client_windows.retain(|k, _| live_cws.contains(k));
            s.extras
                .client_window_order
                .retain(|k| live_cws.contains(k));
            if !s.contexts.values().any(|slot| slot.meta.active) {
                let pick = closed_cw
                    .as_deref()
                    .and_then(|cw| {
                        s.context_order
                            .iter()
                            .rev()
                            .find(|id| s.contexts.get(*id).is_some_and(|sl| effective_cw(sl) == cw))
                            .cloned()
                    })
                    .or_else(|| s.context_order.last().cloned());
                if let Some(next_id) = pick
                    && let Some(slot) = s.contexts.get_mut(&next_id)
                {
                    slot.meta.active = true;
                    let next_cw = effective_cw(slot);
                    let eng = slot.engine_session.clone();
                    for (wid, win) in &mut s.extras.client_windows {
                        win.active = wid == &next_cw;
                    }
                    Some(eng)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some(eng) = reactivate_eng {
        set_doc_vis_focus(&eng, Some(true), true).await;
    }
    Ok(json!({}))
}

pub(crate) async fn handle_activate(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let ctx = resolve_context(hub, sid, cid).await?;
    if ctx.frame_id.is_some() {
        return Err(bad_arg("cannot activate a non-top-level browsing context"));
    }
    let demotes: Vec<(String, bool)> = {
        let mut g = hub.lock().await;
        let s = g.sessions.get_mut(sid).ok_or_else(no_sess)?;
        let target_cw = s
            .contexts
            .get(&ctx.context_id)
            .map(effective_cw)
            .ok_or_else(|| no_frame(&ctx.context_id))?;
        let mut out = Vec::new();
        for (id, slot) in &mut s.contexts {
            if id == &ctx.context_id {
                slot.meta.active = true;
            } else {
                slot.meta.active = false;
                out.push((slot.engine_session.clone(), effective_cw(slot) == target_cw));
            }
        }
        for (wid, win) in &mut s.extras.client_windows {
            win.active = wid == &target_cw;
        }
        out
    };
    for (eng, same_win) in demotes {
        let vis = if same_win { Some(false) } else { None };
        set_doc_vis_focus(&eng, vis, false).await;
    }
    set_doc_vis_focus(&ctx.engine_session, Some(true), true).await;
    Ok(json!({}))
}

enum NavTarget {
    Load(String),
    UnsupportedScheme(String),
}

fn resolve_nav_target(raw: &str, base_url: &str) -> Result<NavTarget, BidiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad_arg("URL must not be empty"));
    }
    // WHATWG URL Standard §4.3: strip ASCII tabs and newlines (\t, \n, \r) before parsing.
    let cleaned: std::borrow::Cow<'_, str> =
        if trimmed.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
            std::borrow::Cow::Owned(
                trimmed
                    .chars()
                    .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
                    .collect(),
            )
        } else {
            std::borrow::Cow::Borrowed(trimmed)
        };
    let t = cleaned.trim();
    if t.is_empty() {
        return Err(bad_arg("URL must not be empty"));
    }
    if t.len() > MAX_BIDI_NAV_URL_LEN || t.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(bad_arg(
            "invalid URL: exceeds length limit or contains control characters",
        ));
    }
    if t.eq_ignore_ascii_case("about:blank")
        || t.get(..12)
            .is_some_and(|p| p.eq_ignore_ascii_case("about:blank#"))
    {
        return Ok(NavTarget::Load(t.to_string()));
    }
    let allow_file = diting::diting_net::client::allow_file_access();
    match url::Url::parse(t) {
        Ok(parsed) => match parsed.scheme() {
            "http" | "https" | "data" => Ok(NavTarget::Load(t.to_string())),
            "file" if allow_file => Ok(NavTarget::Load(t.to_string())),
            "file" => Err(BidiError::unsupported_operation(
                "file:// navigation is disabled",
            )),
            "javascript" | "vbscript" => Err(bad_arg("unsupported URL scheme")),
            _ => Ok(NavTarget::UnsupportedScheme(t.to_string())),
        },
        Err(_) => {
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
                if s.len() > MAX_BIDI_NAV_URL_LEN || s.bytes().any(|b| b < 0x20 || b == 0x7f) {
                    return Err(bad_arg(
                        "invalid URL: exceeds length limit or contains control characters",
                    ));
                }
                return Ok(NavTarget::Load(s));
            }
            Err(bad_arg("invalid navigation URL"))
        }
    }
}

#[cfg(test)]
fn resolve_nav_url(raw: &str, base_url: &str) -> Result<String, BidiError> {
    match resolve_nav_target(raw, base_url)? {
        NavTarget::Load(u) => Ok(u),
        NavTarget::UnsupportedScheme(_) => Err(bad_arg("unsupported URL scheme")),
    }
}

/// True when navigating from `cur_url` to `target_url` is a same-document
/// fragment navigation (`target_url` has `#...` and shares the pre-fragment URL).
fn is_same_doc_fragment(cur_url: &str, target_url: &str) -> bool {
    if cur_url.is_empty() || !target_url.contains('#') {
        return false;
    }
    let base_cur = cur_url.split('#').next().unwrap_or(cur_url);
    let base_tgt = target_url.split('#').next().unwrap_or(target_url);
    !base_cur.is_empty() && !base_cur.eq_ignore_ascii_case("about:blank") && base_cur == base_tgt
}

/// Perform a same-document fragment navigation on a top-level or child context.
async fn drive_fragment_nav(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    target_url: String,
) -> Res {
    let nav_id = uuid::Uuid::new_v4().to_string();
    let same_exact = ctx.url == target_url;
    let hash_part = target_url
        .find('#')
        .map(|i| &target_url[i..])
        .unwrap_or("#");
    let hash_lit = js_json(&Value::String(hash_part.to_string()));
    let url_lit = js_json(&Value::String(target_url.clone()));

    let script = if let Some(ref fid) = ctx.frame_id {
        let fid_lit = js_json(&Value::String(fid.clone()));
        format!(
            "(function(){{\
             var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
             if(!f)return false;\
             var h=c.iframeHandles?c.iframeHandles(f,true):null,w=(h&&h.win)||f.contentWindow;\
             if(!w||!w.location)return false;\
             globalThis.__diting_bidi_frag_cmd=true;\
             try{{if({same_exact}){{w.location.replace({url_lit});}}else{{w.location.hash={hash_lit};}}}}finally{{globalThis.__diting_bidi_frag_cmd=false;}}\
             return true;}})()"
        )
    } else {
        format!(
            "(function(){{globalThis.__diting_bidi_frag_cmd=true;try{{if({same_exact}){{window.location.replace({url_lit});}}else{{window.location.hash={hash_lit};}}return true;}}catch(e){{return false;}}finally{{globalThis.__diting_bidi_frag_cmd=false;}}}})()"
        )
    };
    let _nav_guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
    let _ = eval_quick(&ctx.engine_session, script).await;
    drop(_nav_guard);

    let ts = now_millis();
    {
        let mut g = hub.lock().await;
        if let Some(s) = g.sessions.get_mut(sid) {
            if let Some(ref fid) = ctx.frame_id {
                if let Some(cf) = s.extras.child_frames.get_mut(fid) {
                    cf.url = target_url.clone();
                }
            } else if let Some(slot) = s.contexts.get_mut(&ctx.context_id) {
                slot.url = target_url.clone();
                slot.meta.last_sd_url = target_url.clone();
                slot.meta.last_sd_ts_ms = ts;
            }
            let ev = json!({
                "context": ctx.context_id, "navigation": nav_id, "timestamp": ts,
                "url": target_url, "userContext": ctx.user_context,
            });
            emit_event_locked(
                s,
                Some(&ctx.context_id),
                Some(&ctx.user_context),
                "browsingContext.fragmentNavigated",
                ev,
            );
        }
    }
    Ok(json!({ "navigation": nav_id, "url": target_url }))
}

struct NavLanded {
    url: String,
    title: String,
    same_doc: bool,
    dcl: bool,
    load: bool,
    has_inflight_iframes: bool,
    post_same_doc: Option<(String, SameDocumentKind)>,
}

/// Extract distinct top-level `Document` navigation hops (`(epoch, request_url, final_url)`)
/// from the network rows collected during a single `NavigateCdp` call.
fn collect_doc_hops(rows: &NetEvents, target_url: &str) -> Vec<(u64, String, String)> {
    let mut seen_epochs: HashSet<u64> = HashSet::new();
    let start_idx = rows
        .iter()
        .position(|r| r.resource_type == "Document" && r.url == target_url)
        .unwrap_or(0);
    let mut hops = Vec::new();
    for r in &rows[start_idx..] {
        if r.resource_type == "Document" && seen_epochs.insert(r.nav) {
            let fin = if !r.final_url.is_empty() {
                r.final_url.clone()
            } else if let Some(last_redir) = r.redirects.last() {
                last_redir.url.clone()
            } else {
                r.url.clone()
            };
            hops.push((r.nav, r.url.clone(), fin));
        }
    }
    hops
}

fn calls_have_same_doc_ev(calls: &ConsoleCalls, url: &str) -> bool {
    calls.iter().any(|(_, text, _)| {
        text.strip_prefix(super::remote_value::BIDI_EV_PREFIX)
            .and_then(|rest| serde_json::from_str::<Value>(rest).ok())
            .is_some_and(|v| {
                matches!(
                    v.get("e").and_then(Value::as_str),
                    Some("historyUpdated" | "fragmentNavigated")
                ) && v.get("u").and_then(Value::as_str) == Some(url)
            })
    })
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
    let (ts, cid, uc) = (now_millis(), &ctx.context_id, &ctx.user_context);
    let emit = |s: &BidiSession, m: &str, p: Value| {
        emit_event_locked(s, Some(cid), Some(uc), m, p);
    };
    let doc_hops = if is_hist {
        Vec::new()
    } else {
        collect_doc_hops(&rows, &target_url)
    };
    let mut hop_nav_ids: Vec<String> = Vec::with_capacity(doc_hops.len().max(1));
    hop_nav_ids.push(nav.clone());
    for _ in 1..doc_hops.len() {
        hop_nav_ids.push(uuid::Uuid::new_v4().to_string());
    }
    let nav_by_epoch: HashMap<u64, &str> = doc_hops
        .iter()
        .zip(hop_nav_ids.iter())
        .map(|((epoch, _, _), nid)| (*epoch, nid.as_str()))
        .collect();
    let resp_hdr_pairs: Vec<(String, Arc<HashMap<String, String>>)> = rows
        .iter()
        .filter(|r| !r.response_headers.is_empty())
        .map(|r| {
            let u = if !r.final_url.is_empty() {
                r.final_url.clone()
            } else {
                r.url.clone()
            };
            (u, Arc::clone(&r.response_headers))
        })
        .collect();
    let mut should_sync_children = false;
    let mut children_settled = true;
    let out = {
        let mut g = hub.lock().await;
        let jar = g
            .sessions
            .get(sid)
            .and_then(|s| s.user_contexts.get(uc))
            .and_then(|rk| g.contexts_reg.jar(rk));
        let res = if let Some(s) = g.sessions.get_mut(sid) {
            if !is_hist {
                for row in &rows {
                    let row_nav = nav_by_epoch.get(&row.nav).copied().unwrap_or(nav.as_str());
                    for (m, p) in super::network::project_network_event_with_ctx(
                        row,
                        cid,
                        Some(uc),
                        Some(row_nav),
                        ts,
                        jar.as_deref(),
                    ) {
                        emit(s, m, p);
                    }
                }
            }
            let att_row = (!is_hist && nav_res.is_ok()).then(|| {
                rows.iter().rev().find(|r| {
                    r.resource_type == "Document"
                        && super::downloads::is_attachment_disposition(&r.response_headers)
                })
            });
            if let Some(Some(att)) = att_row {
                let opener_ctx = s.contexts.get(cid).and_then(|slot| {
                    (slot.url == "about:blank")
                        .then_some(slot.meta.original_opener.as_deref())
                        .flatten()
                        .filter(|op| s.contexts.contains_key(*op))
                        .map(str::to_string)
                });
                if let Some(slot) = s.contexts.get_mut(cid) {
                    slot.meta.pending_download_nav = Some(nav.clone());
                }
                if let Some(ref opener_id) = opener_ctx {
                    let started_url = if !target_url.is_empty() {
                        target_url.as_str()
                    } else {
                        att.url.as_str()
                    };
                    emit_event_locked(
                        s,
                        Some(opener_id),
                        Some(uc),
                        "browsingContext.navigationStarted",
                        json!({
                            "context": opener_id,
                            "navigation": nav,
                            "timestamp": ts,
                            "url": started_url,
                            "userContext": uc,
                        }),
                    );
                }
                Ok(json!({ "navigation": nav, "url": target_url }))
            } else {
                match nav_res {
                    Ok(landed) => {
                        children_settled = !landed.has_inflight_iframes;
                        let mut url = Some(landed.url)
                            .filter(|u| !u.is_empty())
                            .unwrap_or(target_url.clone());
                        let top_coep = !landed.same_doc
                            && rows
                                .iter()
                                .rev()
                                .find(|r| r.resource_type == "Document")
                                .is_some_and(|r| has_coep_require_corp(&r.response_headers));
                        let (mut old_r, mut old_sbs, mut new_r) = (None, Vec::new(), None);
                        if !landed.same_doc {
                            let cw = s
                                .contexts
                                .get(cid)
                                .map(effective_cw)
                                .unwrap_or_else(|| cid.clone());
                            let mut cleared = drain_old_child_frames_locked(s, cid, uc, &cw);
                            cleared.push(cid.clone());
                            super::input::clear_input_state_for_contexts(sid, &cleared);
                        }
                        if let Some(slot) = s.contexts.get_mut(cid) {
                            slot.url = url.clone();
                            slot.title = landed.title;
                            if !landed.same_doc {
                                slot.meta.coep_require_corp = top_coep;
                                old_r = Some(std::mem::replace(&mut slot.realm_id, new_realm_id()));
                                old_sbs = slot.sandbox_realms.drain().map(|(_, r)| r).collect();
                                new_r = Some(realm_info_json(slot, None));
                            }
                        }
                        if landed.same_doc {
                            let ev = json!({
                                "context": cid, "timestamp": ts, "url": url, "userContext": uc,
                            });
                            emit(s, "browsingContext.historyUpdated", ev);
                        } else {
                            for sb_r in old_sbs {
                                emit(s, "script.realmDestroyed", json!({"realm": sb_r}));
                            }
                            if let (Some(old), Some(rinfo)) = (old_r, new_r) {
                                emit(s, "script.realmDestroyed", json!({"realm": old}));
                                emit(s, "script.realmCreated", rinfo);
                            }
                            if doc_hops.len() >= 2 {
                                let last_idx = doc_hops.len() - 1;
                                // Hop 0 already emitted `navigationStarted` before fetch;
                                // emit its commit + abort before starting subsequent client hops.
                                let hop0_url = &doc_hops[0].2;
                                emit(
                                    s,
                                    "browsingContext.navigationCommitted",
                                    json!({"context": cid, "navigation": hop_nav_ids[0], "timestamp": ts, "url": hop0_url, "userContext": uc}),
                                );
                                emit(
                                    s,
                                    "browsingContext.navigationAborted",
                                    json!({"context": cid, "navigation": hop_nav_ids[0], "timestamp": ts, "url": target_url, "userContext": uc}),
                                );
                                for idx in 1..last_idx {
                                    let (_, ref req_u, ref fin_u) = doc_hops[idx];
                                    let hid = &hop_nav_ids[idx];
                                    emit(
                                        s,
                                        "browsingContext.navigationStarted",
                                        json!({"context": cid, "navigation": hid, "timestamp": ts, "url": req_u, "userContext": uc}),
                                    );
                                    emit(
                                        s,
                                        "browsingContext.navigationCommitted",
                                        json!({"context": cid, "navigation": hid, "timestamp": ts, "url": fin_u, "userContext": uc}),
                                    );
                                    emit(
                                        s,
                                        "browsingContext.navigationAborted",
                                        json!({"context": cid, "navigation": hid, "timestamp": ts, "url": req_u, "userContext": uc}),
                                    );
                                }
                                let final_id = &hop_nav_ids[last_idx];
                                let final_req_url = &doc_hops[last_idx].1;
                                emit(
                                    s,
                                    "browsingContext.navigationStarted",
                                    json!({"context": cid, "navigation": final_id, "timestamp": ts, "url": final_req_url, "userContext": uc}),
                                );
                                let b = json!({"context": cid, "navigation": final_id, "timestamp": ts, "url": url, "userContext": uc});
                                emit(s, "browsingContext.navigationCommitted", b.clone());
                                if landed.dcl {
                                    emit(s, "browsingContext.domContentLoaded", b.clone());
                                    should_sync_children = true;
                                }
                                if landed.load {
                                    emit(s, "browsingContext.load", b);
                                }
                            } else {
                                let b = json!({"context": cid, "navigation": nav, "timestamp": ts, "url": url, "userContext": uc});
                                emit(s, "browsingContext.navigationCommitted", b.clone());
                                if landed.dcl {
                                    emit(s, "browsingContext.domContentLoaded", b.clone());
                                    should_sync_children = true;
                                }
                                if landed.load {
                                    emit(s, "browsingContext.load", b);
                                }
                            }
                        }
                        if let Some((sd, kind)) = landed.post_same_doc {
                            if let Some(slot) = s.contexts.get_mut(cid) {
                                slot.url = sd.clone();
                            }
                            if !calls_have_same_doc_ev(&calls, &sd) {
                                let (ev, p) = match kind {
                                    SameDocumentKind::Fragment => (
                                        "browsingContext.fragmentNavigated",
                                        json!({"context": cid, "navigation": Value::Null, "timestamp": ts, "url": sd, "userContext": uc}),
                                    ),
                                    SameDocumentKind::History => (
                                        "browsingContext.historyUpdated",
                                        json!({"context": cid, "timestamp": ts, "url": sd, "userContext": uc}),
                                    ),
                                };
                                emit(s, ev, p);
                            }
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
                        let ev = json!({"context": cid, "navigation": nav, "timestamp": ts, "url": target_url, "userContext": uc});
                        emit(s, "browsingContext.navigationFailed", ev);
                        Err(BidiError::unknown_error(msg))
                    }
                }
            }
        } else {
            Err(no_sess())
        };
        drop(guard);
        res
    };
    let has_dialog = ctx
        .pending_dialog
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    if should_sync_children && !has_dialog {
        let _ = sync_child_frames_with_resp(
            hub,
            sid,
            cid,
            &ctx.engine_session,
            !is_hist,
            children_settled,
            Some(&resp_hdr_pairs),
        )
        .await;
    }
    emit_console_calls(hub, sid, cid, calls).await;
    out
}

/// HTML §7.4.6.4 + W3C BiDi `beforeunload` prompt check. Returns `Ok(true)` if
/// unloading should proceed, `Ok(false)` if canceled by the user prompt.
async fn check_beforeunload_prompt(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
) -> Result<bool, BidiError> {
    if ctx.url.is_empty()
        || ctx.url.eq_ignore_ascii_case("about:blank")
        || *ctx.nav_commit_in_flight.borrow()
    {
        return Ok(true);
    }
    let probe_js = "(function(){try{\
        var ua=navigator&&navigator.userActivation;\
        if(ua&&!ua.hasBeenActive)return false;\
        var ev=new Event('beforeunload',{cancelable:true});\
        var rv='';var setRv=false;\
        try{Object.defineProperty(ev,'returnValue',{get:function(){return rv;},set:function(v){rv=String(v);if(rv!=='')setRv=true;},configurable:true});}catch(_){}\
        window.dispatchEvent(ev);\
        return !!(ev.defaultPrevented||setRv);\
    }catch(_){return false;}})()";
    let wants_prompt = eval_quick(&ctx.engine_session, probe_js.into())
        .await
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !wants_prompt {
        return Ok(true);
    }
    let (handler, wait_rx) = {
        let guard = hub.lock().await;
        let session = guard.sessions.get(sid).ok_or_else(no_sess)?;
        let upb = session
            .extras
            .uc_unhandled_prompt
            .get(&ctx.user_context)
            .unwrap_or(&session.unhandled_prompt_behavior);
        let handler = super::push::resolve_prompt_handler(upb, "beforeunload");
        let opened = json!({
            "context": ctx.context_id,
            "type": "beforeunload",
            "message": "",
            "handler": handler,
            "userContext": ctx.user_context,
        });
        emit_event_locked(
            session,
            Some(&ctx.context_id),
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
                Some(&ctx.context_id),
                Some(&ctx.user_context),
                "browsingContext.userPromptClosed",
                json!({
                    "context": ctx.context_id,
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

async fn run_top_nav_cdp(
    eng: &str,
    url: &str,
    park: bool,
) -> (Result<NavLanded, String>, NetEvents, ConsoleCalls) {
    let reply = send_command(eng, |reply| SessionCommand::NavigateCdp {
        url: url.to_string(),
        park,
        reply,
    })
    .await;
    match reply {
        Ok((r, rows, _, calls)) => (
            r.map(|resp| {
                let dcl = !resp.parser_parked;
                NavLanded {
                    url: resp.url,
                    title: resp.title.unwrap_or_default(),
                    same_doc: resp.same_document,
                    dcl,
                    load: dcl && !resp.has_inflight_iframes && !resp.has_pending_parser_media,
                    has_inflight_iframes: resp.has_inflight_iframes,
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
    }
}

async fn drive_nav(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    url: String,
    wait: &str,
    reset_cache_after: bool,
) -> Res {
    let nav_id = uuid::Uuid::new_v4().to_string();
    let started = json!({
        "context": ctx.context_id, "navigation": nav_id, "timestamp": now_millis(),
        "url": url, "userContext": ctx.user_context,
    });
    emit_ctx(hub, sid, ctx, "browsingContext.navigationStarted", started).await;
    if !check_beforeunload_prompt(hub, sid, ctx).await? {
        let failed = json!({
            "context": ctx.context_id, "navigation": nav_id, "timestamp": now_millis(),
            "url": url, "userContext": ctx.user_context,
        });
        emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", failed).await;
        if reset_cache_after {
            set_cache_disabled(&ctx.engine_session, false).await;
        }
        return Err(BidiError::unknown_error(
            "navigation canceled by beforeunload prompt",
        ));
    }
    if wait == "none" {
        let guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let hub_bg = hub.clone();
        let sid_bg = sid.to_string();
        let ctx_bg = ctx.clone();
        let nav_bg = nav_id.clone();
        let url_bg = url.clone();
        tokio::spawn(async move {
            let data = run_top_nav_cdp(&ctx_bg.engine_session, &url_bg, true).await;
            let res = finish_nav(
                &hub_bg,
                &sid_bg,
                &ctx_bg,
                guard,
                (nav_bg, url_bg, false),
                data,
            )
            .await;
            if reset_cache_after {
                let still_bypass = hub_bg
                    .lock()
                    .await
                    .sessions
                    .get(&sid_bg)
                    .is_some_and(|s| s.cache_behavior_global == "bypass");
                if !still_bypass {
                    set_cache_disabled(&ctx_bg.engine_session, false).await;
                }
            }
            let _ = tx.send(res);
        });
        return match tokio::time::timeout(std::time::Duration::from_millis(80), rx).await {
            Ok(Ok(res)) => res,
            _ => Ok(json!({ "navigation": nav_id, "url": url })),
        };
    }

    let load_fut = ctx.nav_barrier.notified();
    tokio::pin!(load_fut);
    if wait == "complete" {
        load_fut.as_mut().enable();
    }
    let guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
    let data = run_top_nav_cdp(&ctx.engine_session, &url, false).await;
    let need_wait_load =
        wait == "complete" && matches!(&data.0, Ok(l) if !l.same_doc && l.dcl && !l.load);
    let out = finish_nav(hub, sid, ctx, guard, (nav_id, url, false), data).await;
    if reset_cache_after {
        let still_bypass = hub
            .lock()
            .await
            .sessions
            .get(sid)
            .is_some_and(|s| s.cache_behavior_global == "bypass");
        if !still_bypass {
            set_cache_disabled(&ctx.engine_session, false).await;
        }
    }
    if out.is_ok() && need_wait_load {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(30), load_fut).await;
    }
    out
}

pub(crate) async fn handle_navigate(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let raw = p
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_arg("missing url"))?;
    let wait = parse_wait(p)?;
    let ctx = resolve_context(hub, sid, cid).await?;
    let target_url = match resolve_nav_target(raw, &ctx.url)? {
        NavTarget::Load(u) => u,
        NavTarget::UnsupportedScheme(u) => {
            let nav_id = uuid::Uuid::new_v4().to_string();
            let ev = json!({
                "context": ctx.context_id, "navigation": nav_id, "timestamp": now_millis(),
                "url": u, "userContext": ctx.user_context,
            });
            emit_ctx(
                hub,
                sid,
                &ctx,
                "browsingContext.navigationStarted",
                ev.clone(),
            )
            .await;
            emit_ctx(hub, sid, &ctx, "browsingContext.navigationFailed", ev).await;
            return Err(BidiError::unknown_error(format!(
                "unsupported URL scheme: {u}"
            )));
        }
    };
    if let Some(ref fid) = ctx.frame_id {
        return drive_child_nav(hub, sid, &ctx, fid, target_url, wait, false).await;
    }
    if is_same_doc_fragment(&ctx.url, &target_url) {
        return drive_fragment_nav(hub, sid, &ctx, target_url).await;
    }
    drive_nav(hub, sid, &ctx, target_url, wait, false).await
}

async fn set_cache_disabled(eng: &str, disabled: bool) {
    let op = PageOp::CacheDisabled { disabled };
    let _ = send_command(eng, |reply| SessionCommand::Page { op, reply }).await;
}

pub(crate) async fn handle_reload(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let ic = opt_bool(p, "ignoreCache")?.unwrap_or(false);
    let wait = parse_wait(p)?;
    let ctx = resolve_context(hub, sid, cid).await?;
    let eng = &ctx.engine_session;
    if let Some(ref fid) = ctx.frame_id {
        let fid_lit = js_json(&Value::String(fid.clone()));
        let js = format!(
            "(function(){{var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
             if(!f)return null;var h=c.iframeHandles?c.iframeHandles(f,true):null;\
             return (h&&h.win&&h.win.location&&h.win.location.href)||(h&&h.doc&&h.doc.URL)||'';}})()"
        );
        let probed = eval_quick(eng, js).await;
        if matches!(probed, Some(Value::Null)) {
            return Err(no_frame(fid));
        }
        let url = probed
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| ctx.url.clone());
        return drive_child_nav(hub, sid, &ctx, fid, url, wait, true).await;
    }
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
    drive_nav(hub, sid, &ctx, url, wait, toggled).await
}

pub(crate) async fn handle_traverse_history(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let delta = p
        .get("delta")
        .and_then(Value::as_i64)
        .filter(|&n| (MIN_SAFE_INT..=MAX_SAFE_INT).contains(&n))
        .ok_or_else(|| bad_arg("invalid delta"))?;
    let ctx = resolve_context(hub, sid, cid).await?;
    if ctx.frame_id.is_some() {
        return Err(bad_arg(
            "cannot traverse history on a non-top-level browsing context",
        ));
    }
    let eng = &ctx.engine_session;
    let (entries, cur) = send_command(eng, |reply| SessionCommand::NavigationHistory { reply })
        .await
        .map_err(BidiError::from_session_err)?;
    let target = (cur as i128) + (delta as i128);
    if !(0..entries.len() as i128).contains(&target) {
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
                has_inflight_iframes: false,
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
            if list.is_empty() {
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
            if s.extras.child_frames.contains_key(cid) {
                return Err(bad_arg("setViewport requires a top-level browsing context"));
            }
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
            let live_sids: HashSet<String> = g.sessions.keys().cloned().collect();
            uc_viewport_update(sid, ucs, vp, dpr, &live_sids);
            s.contexts
                .values()
                .filter(|x| ucs.iter().any(|u| u == &x.user_context))
                .map(|x| x.engine_session.clone())
                .collect()
        }
    };
    for eng in engines {
        let (cw, ch, cd) = query_viewport(&eng).await;
        let (width, height) = match vp {
            Some(Some((w, h))) => (w as f32, h as f32),
            Some(None) => (1280.0f32, 720.0f32),
            None => (cw, ch),
        };
        let ratio = match dpr {
            Some(Some(d)) => d,
            Some(None) => 1.0,
            None => cd,
        };
        if vp.is_some() || dpr.is_some() {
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

pub(crate) async fn handle_user_prompt(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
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
    let send_text = if accept && dlg.kind == "prompt" {
        Some(text.clone().unwrap_or_default())
    } else {
        text.clone()
    };
    let _ = dlg.resolver.send((accept, send_text));
    let mut pl = json!({
        "context": ctx.context_id, "accepted": accept, "type": dlg.kind,
        "userContext": ctx.user_context,
    });
    if accept
        && dlg.kind == "prompt"
        && let Some(t) = text
    {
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
        assert!(matches!(
            resolve_nav_target("thisprotocoldoesnotexist://", "about:blank").unwrap(),
            NavTarget::UnsupportedScheme(_)
        ));
        assert!(is_same_doc_fragment(
            "https://example.com/p",
            "https://example.com/p#foo"
        ));
        assert!(!is_same_doc_fragment(
            "https://example.com/p#foo",
            "https://example.com/p"
        ));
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
        assert!(d1[0].get("parent").is_none());
        assert_eq!(d1[0]["children"], Value::Null);
        let d2 = build_kids(
            "top",
            ("top", "default"),
            &frames,
            None,
            &mut HashSet::from(["top"]),
        );
        assert_eq!(d2[0]["children"][0]["context"], "f2");
        assert!(d2[0]["children"][0].get("parent").is_none());
        assert_eq!(d2[0]["children"][0]["children"], json!([]));
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn screenshot_image_size_and_format_helpers() {
        use super::browsing_context_extra::{
            compute_scaled_size, parse_screenshot_format, resize_rgba,
        };
        use diting::diting_layout::image::DecodedImage;

        assert_eq!(
            compute_scaled_size(1920, 2000, Some(960), None),
            (960, 1000)
        );
        assert_eq!(
            compute_scaled_size(1920, 2000, None, Some(1000)),
            (960, 1000)
        );
        assert_eq!(
            compute_scaled_size(1920, 2000, Some(960), Some(500)),
            (480, 500)
        );
        assert_eq!(compute_scaled_size(100, 80, Some(50), None), (50, 40));
        assert_eq!(compute_scaled_size(100, 80, Some(101), Some(81)), (100, 80));

        let src = DecodedImage::new(4, 4, vec![120u8; 4 * 4 * 4]);
        let dst = resize_rgba(&src, 2, 2);
        assert_eq!((dst.width, dst.height), (2, 2));
        assert_eq!(dst.rgba.len(), 2 * 2 * 4);
        assert_eq!(dst.rgba[0], 120);

        assert_eq!(
            parse_screenshot_format(&json!({"format": {"type": "IMAGE/JPEG"}})).unwrap(),
            Some(90)
        );
        assert_eq!(
            parse_screenshot_format(&json!({"format": {"type": "image/invalid"}})).unwrap(),
            None
        );
        assert!(parse_screenshot_format(&json!({"format": {}})).is_err());
    }

    #[test]
    fn resolve_nav_target_strips_whatwg_tab_cr_lf_and_rejects_other_controls() {
        let multiline_data = "data:text/html,\n  <p>hi</p>\r\n\t";
        let NavTarget::Load(resolved) = resolve_nav_target(multiline_data, "about:blank").unwrap()
        else {
            panic!("expected NavTarget::Load");
        };
        assert!(!resolved.contains('\n'));
        assert!(!resolved.contains('\r'));
        assert!(!resolved.contains('\t'));
        assert!(resolved.starts_with("data:text/html,"));
        assert!(resolve_nav_target("https://example.com/\x07bad", "about:blank").is_err());
    }
}
