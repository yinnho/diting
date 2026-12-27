//! Extended handlers for W3C WebDriver BiDi `browsingContext` domain:
//! context creation (`clientWindow`, `background`, userContext viewport
//! inheritance), child iframe navigation/reload, screenshot capture (`imageSize`
//! scaling, child navigables), PDF printing, and `locateNodes`.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::sync::Arc;

#[cfg(feature = "screenshot")]
use base64::{Engine as _, engine::general_purpose::STANDARD};
#[cfg(feature = "screenshot")]
use diting::diting_js::ops::blit_rgba_clipped;
#[cfg(feature = "screenshot")]
use diting::diting_layout::image::{DecodedImage, encode_jpeg_rgb, encode_png_rgba};
use serde_json::{Value, json};

use crate::session::{EmulateOp, PageOp, SESSIONS, SessionCommand, send_command};

use super::super::browsing_context_frames::{iframe_blocked_by_coep, sync_child_frames};
use super::super::envelope::BidiError;
use super::super::hub::{
    BidiClientWindow, BidiContextRef, BidiEngineCancelGuard, BidiHub, BidiQuotaGuard,
    MAX_BIDI_TOTAL_CONTEXTS, build_armed_context_slot, child_realm_info_json_hub,
    emit_console_calls, emit_event_locked, install_bidi_init_script_on_context, new_context_id,
    new_realm_id, now_millis, realm_info_json, resolve_context, teardown_context_slot,
};
use super::super::remote_value::BIDI_SERIALIZE_HELPER_JS;
#[cfg(feature = "screenshot")]
use super::{MAX_SAFE_UINT, bad_cap, eval_quick, opt_f64};
use super::{
    Res, bad_arg, drive_fragment_nav, effective_cw, emit_ctx, eval_priv, is_same_doc_fragment,
    js_json, no_frame, no_sess, opt_bool, opt_obj, opt_str, opt_u64, query_viewport, req_str,
    req_str_any, set_doc_vis_focus, uc_viewport_get,
};

/// Minimum print page dimension in centimetres (`1 pt = 2.54 / 72 cm`).
#[cfg(all(feature = "screenshot", feature = "authoring"))]
const MIN_PRINT_PAGE_CM: f64 = 2.54 / 72.0;

/// Create a new top-level browsing context with explicit `clientWindow`,
/// `background` visibility/focus handling, per-userContext viewport inheritance,
/// and spec-compliant `contextCreated` (`children: null`, `hasPlannedNavigation: false`).
pub(super) async fn create_bidi_context_ex(
    hub: &BidiHub,
    sid: &str,
    user_context: &str,
    kind: &str,
    ref_cw: Option<String>,
    background: bool,
) -> Result<String, BidiError> {
    struct CreatePrep {
        _quota: BidiQuotaGuard,
        cookie_jar: Arc<diting::diting_net::CookieJar>,
        http_cache: Arc<diting::diting_net::HttpCache>,
        origin_ctx: diting::SharedOriginContext,
        storage_partition: String,
        proxy: Option<String>,
        proxy_bypass: Option<String>,
        accept_insecure_certs: bool,
        cache_bypass: bool,
        has_intercepts: bool,
        init_scripts: Vec<(String, String, bool)>,
        inherited_cw: Option<String>,
    }

    let prep = {
        let guard = hub.lock().await;
        let session = guard.sessions.get(sid).ok_or_else(no_sess)?;
        let reg_key = session.user_contexts.get(user_context).ok_or_else(|| {
            BidiError::no_such_user_context(format!("unknown user context: {user_context}"))
        })?;
        let iso = guard.contexts_reg.get(reg_key).ok_or_else(|| {
            BidiError::no_such_user_context(format!(
                "missing context registry entry: {user_context}"
            ))
        })?;
        let quota = BidiQuotaGuard::reserve_context(&guard)?;
        let init_scripts: Vec<(String, String, bool)> = session
            .bidi_init_scripts
            .values()
            .filter(|sc| {
                sc.contexts.is_none()
                    && sc
                        .user_contexts
                        .as_ref()
                        .is_none_or(|ucs| ucs.iter().any(|u| u == user_context))
            })
            .map(|sc| (sc.id.clone(), sc.compiled_source.clone(), sc.needs_priv))
            .collect();
        let inherited_cw = if kind == "tab" {
            ref_cw.or_else(|| {
                session
                    .contexts
                    .values()
                    .find(|s| s.meta.active)
                    .or_else(|| {
                        session
                            .context_order
                            .first()
                            .and_then(|c| session.contexts.get(c))
                    })
                    .map(effective_cw)
            })
        } else {
            None
        };
        let accept_insecure_certs = session
            .extras
            .uc_accept_insecure
            .get(user_context)
            .copied()
            .unwrap_or(session.accept_insecure_certs);
        CreatePrep {
            _quota: quota,
            cookie_jar: iso.cookie_jar.clone(),
            http_cache: iso.http_cache.clone(),
            origin_ctx: iso.origin_ctx.clone(),
            storage_partition: iso.storage_partition.clone(),
            proxy: iso.proxy.clone(),
            proxy_bypass: iso.proxy_bypass_list.clone(),
            accept_insecure_certs,
            cache_bypass: session.cache_behavior_global == "bypass",
            has_intercepts: !session.intercepts.is_empty(),
            init_scripts,
            inherited_cw,
        }
    };

    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some("about:blank"),
            Some(prep.cookie_jar),
            Some(prep.http_cache),
            Some(prep.origin_ctx),
            Some(prep.storage_partition),
            prep.proxy,
            prep.proxy_bypass,
        )
    };
    let mut engine_guard = BidiEngineCancelGuard::new(engine.clone());

    if let Err(err) =
        send_command(&engine, |reply| SessionCommand::InitialNavigation { reply }).await
    {
        return Err(BidiError::from_session_err(err));
    }
    if prep.accept_insecure_certs {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::IgnoreCertErrors { ignore: true },
            reply,
        })
        .await;
    }
    if prep.cache_bypass {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::CacheDisabled { disabled: true },
            reply,
        })
        .await;
    }

    let (width, height, ratio) = if let Some(ov) = uc_viewport_get(sid, user_context) {
        let (w, h) = ov
            .viewport
            .map_or((1280.0, 720.0), |(w, h)| (w as f32, h as f32));
        (w, h, ov.dpr.unwrap_or(1.0))
    } else {
        (1280.0, 720.0, 1.0)
    };
    let op = EmulateOp::DeviceMetrics {
        width,
        height,
        mobile: false,
        ratio,
        panel: None,
        orientation: None,
    };
    let _ = send_command(&engine, |reply| SessionCommand::Emulate { op, reply }).await;

    let context_id = new_context_id();
    let mut installed_scripts = Vec::new();
    for (script_id, src, needs_priv) in prep.init_scripts {
        let pfx = if needs_priv {
            "__diting_bidi_preload"
        } else {
            "bidi"
        };
        let eng_script_id = format!("{pfx}:{script_id}:{context_id}");
        if install_bidi_init_script_on_context(&engine, eng_script_id.clone(), src)
            .await
            .is_ok()
        {
            installed_scripts.push((script_id, eng_script_id));
        }
    }

    let mut slot = build_armed_context_slot(
        hub,
        sid,
        context_id.clone(),
        engine.clone(),
        user_context,
        prep.has_intercepts,
    )
    .await;

    if background {
        set_doc_vis_focus(&engine, Some(false), false).await;
    }

    let cw = prep.inherited_cw.unwrap_or_else(|| context_id.clone());
    slot.meta.client_window = cw.clone();
    slot.meta.active = !background;

    let (commit_err, demote_engines) = {
        let mut guard = hub.lock().await;
        if guard.total_contexts() >= MAX_BIDI_TOTAL_CONTEXTS {
            (
                Some((
                    slot,
                    BidiError::unknown_error("maximum WebDriver BiDi browsing contexts reached"),
                )),
                Vec::new(),
            )
        } else if let Some(session) = guard.sessions.get_mut(sid) {
            let _ = engine_guard.disarm();
            let mut demotes = Vec::new();
            if !background {
                for other in session.contexts.values_mut() {
                    other.meta.active = false;
                    demotes.push((other.engine_session.clone(), effective_cw(other) == cw));
                }
                for w in session.extras.client_windows.values_mut() {
                    w.active = false;
                }
            }
            if let Some(w) = session.extras.client_windows.get_mut(&cw) {
                if !background {
                    w.active = true;
                }
            } else {
                session.extras.client_windows.insert(
                    cw.clone(),
                    BidiClientWindow {
                        id: cw.clone(),
                        active: !background,
                        state: "normal".to_string(),
                        x: 0,
                        y: 0,
                        width: 1280,
                        height: 720,
                    },
                );
                session.extras.client_window_order.push(cw.clone());
            }
            let info = json!({
                "context": slot.context_id, "url": slot.url, "userContext": slot.user_context,
                "parent": Value::Null, "children": Value::Null, "originalOpener": Value::Null,
                "clientWindow": cw, "hasPlannedNavigation": false,
            });
            let r_info = realm_info_json(&slot, None);
            let uc = slot.user_context.clone();
            session.contexts.insert(context_id.clone(), slot);
            session.context_order.push(context_id.clone());
            for (sc_id, eng_sc_id) in installed_scripts {
                if let Some(sc) = session.bidi_init_scripts.get_mut(&sc_id) {
                    sc.engine_script_ids.insert(context_id.clone(), eng_sc_id);
                }
            }
            emit_event_locked(
                session,
                Some(&context_id),
                Some(&uc),
                "browsingContext.contextCreated",
                info,
            );
            emit_event_locked(
                session,
                Some(&context_id),
                Some(&uc),
                "script.realmCreated",
                r_info,
            );
            (None, demotes)
        } else {
            (Some((slot, no_sess())), Vec::new())
        }
    };

    if let Some((slot, err)) = commit_err {
        let _ = engine_guard.disarm();
        teardown_context_slot(slot, true).await;
        return Err(err);
    }

    for (other_eng, same_win) in demote_engines {
        let vis = if same_win { Some(false) } else { None };
        set_doc_vis_focus(&other_eng, vis, false).await;
    }

    Ok(context_id)
}

async fn clear_child_pending_nav(hub: &BidiHub, sid: &str, fid: &str, nav_id: &str) {
    let mut g = hub.lock().await;
    if let Some(cf) = g
        .sessions
        .get_mut(sid)
        .and_then(|s| s.extras.child_frames.get_mut(fid))
        && cf
            .pending_nav
            .as_ref()
            .is_some_and(|(id, _, _)| id == nav_id)
    {
        cf.pending_nav = None;
    }
}

/// Navigate or reload a child `<iframe>` browsing context and emit navigation
/// lifecycle events with `context: fid`.
pub(super) async fn drive_child_nav(
    hub: &BidiHub,
    sid: &str,
    ctx: &BidiContextRef,
    fid: &str,
    target_url: String,
    wait: &str,
    is_reload: bool,
) -> Res {
    if !is_reload && is_same_doc_fragment(&ctx.url, &target_url) {
        return drive_fragment_nav(hub, sid, ctx, target_url).await;
    }

    let nav_id = uuid::Uuid::new_v4().to_string();
    let (top_url, top_coep) = {
        let mut g = hub.lock().await;
        if let Some(s) = g.sessions.get_mut(sid) {
            let old_pending = s.extras.child_frames.get_mut(fid).and_then(|cf| {
                let prev = cf.pending_nav.take();
                cf.pending_nav = Some((nav_id.clone(), target_url.clone(), true));
                prev
            });
            if let Some((old_nav, old_url, _)) = old_pending {
                emit_event_locked(
                    s,
                    Some(fid),
                    Some(&ctx.user_context),
                    "browsingContext.navigationFailed",
                    json!({
                        "context": fid, "navigation": old_nav, "timestamp": now_millis(),
                        "url": old_url, "userContext": ctx.user_context,
                    }),
                );
            }
            let started = json!({
                "context": fid, "navigation": nav_id, "timestamp": now_millis(),
                "url": target_url, "userContext": ctx.user_context,
            });
            emit_event_locked(
                s,
                Some(fid),
                Some(&ctx.user_context),
                "browsingContext.navigationStarted",
                started,
            );
            s.contexts
                .get(&ctx.top_context_id)
                .map(|sl| (sl.url.clone(), sl.meta.coep_require_corp))
                .unwrap_or_default()
        } else {
            return Err(no_sess());
        }
    };

    let fid_lit = js_json(&Value::String(fid.to_string()));
    let nav_lit = js_json(&Value::String(nav_id.clone()));
    let url_lit = js_json(&Value::String(target_url.clone()));
    let wait_lit = js_json(&Value::String(wait.to_string()));
    let reload_lit = if is_reload { "true" } else { "false" };

    let script = format!(
        "(function(){{\
         var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
         if(!f)return{{__err:'no_such_frame'}};\
         var h0=c.iframeHandles?c.iframeHandles(f,false):null;\
         var prevUrl='';try{{if(h0&&h0.doc&&h0.doc.URL)prevUrl=''+h0.doc.URL;}}catch(_){{}}\
         var h=c.iframeHandles?c.iframeHandles(f,true):null,w=(h&&h.win)||f.contentWindow;\
         var waitMode={wait_lit},isReload={reload_lit},target={url_lit},navId={nav_lit},fid={fid_lit};\
         var isDataTgt=/^\\s*data:/i.test(target),isHttpTgt=/^https?:/i.test(target);\
         var checkBlocked=function(){{\
           var hc=c.iframeHandles?c.iframeHandles(f,false):null;\
           var du='';try{{if(hc&&hc.doc&&hc.doc.URL)du=''+hc.doc.URL;}}catch(_){{}}\
           if(du==='data:text/html,'&&!isDataTgt)return true;\
           var cd=null;try{{cd=f.contentDocument;}}catch(_){{cd=null;}}\
           if(cd===null&&isHttpTgt&&du!==target&&(du===''||du==='about:blank'||(du===prevUrl&&prevUrl!==target)))return true;\
           return false;\
         }};\
         var startNav=function(){{\
           globalThis.__diting_bidi_child_nav_cmd=true;\
           try{{\
             if(isReload){{if(w&&w.location&&typeof w.location.reload==='function')w.location.reload();else f.src=target;}}\
             else if(w&&w.location&&typeof w.location.assign==='function')w.location.assign(target);\
             else f.src=target;\
           }}catch(_){{f.src=target;}}\
           finally{{globalThis.__diting_bidi_child_nav_cmd=false;}}\
         }};\
         if(waitMode==='none'){{\
           var emitDone=function(failed){{\
             try{{\
               var em=c&&c.wdReg&&c.wdReg.__bidiEmit,toJ=(c&&c.wdReg&&c.wdReg.__bidiToJson)||JSON.stringify;\
               if(typeof em==='function'){{\
                 var hc=c.iframeHandles?c.iframeHandles(f,false):null;\
                 var du='';try{{if(hc&&hc.doc&&hc.doc.URL)du=''+hc.doc.URL;}}catch(_){{}}\
                 em('\\x00__diting_bidi_ev__:'+toJ({{e:'childNavDone',c:fid,n:navId,u:du||target,b:!!(failed||checkBlocked())}}));\
               }}\
             }}catch(_){{}}\
           }};\
           try{{\
             f.addEventListener('load',function(){{emitDone(false);}},{{once:true}});\
             f.addEventListener('error',function(){{emitDone(true);}},{{once:true}});\
           }}catch(_){{}}\
           startNav();\
           return{{ok:true}};\
         }}\
         var done=false;\
         return new Promise(function(resolve){{\
           var timer=null;\
           var finish=function(res){{\
             if(done)return;done=true;if(timer)clearTimeout(timer);\
             try{{f.removeEventListener('load',onLoad);f.removeEventListener('error',onErr);}}catch(_){{}}\
             if(!f.isConnected){{resolve({{__err:'aborted'}});return;}}\
             if(!res||!res.__err){{if(checkBlocked()){{resolve({{__err:'blocked'}});return;}}}}\
             resolve(res||{{ok:true}});\
           }};\
           var onLoad=function(){{setTimeout(function(){{finish({{ok:true}});}},0);}};\
           var onErr=function(){{finish({{__err:'failed'}});}};\
           try{{f.addEventListener('load',onLoad,{{once:true}});f.addEventListener('error',onErr,{{once:true}});}}catch(_){{}}\
           startNav();if(done)return;\
           if(target==='about:blank'){{setTimeout(function(){{finish({{ok:true}});}},10);return;}}\
           timer=setTimeout(function(){{finish({{ok:true}});}},4000);\
         }});}})()"
    );

    let eval_res = send_command(&ctx.engine_session, |reply| {
        SessionCommand::EvalRemotePrivileged {
            script,
            await_promise: true,
            return_by_value: true,
            timeout_ms: Some(10_000),
            reply,
        }
    })
    .await;

    let ts = now_millis();
    let fail_ev = || {
        json!({
            "context": fid, "navigation": nav_id, "timestamp": ts,
            "url": target_url, "userContext": ctx.user_context,
        })
    };
    let calls = match eval_res {
        Ok((out, _, calls, _)) => {
            if let Some(exc) = out.exception {
                clear_child_pending_nav(hub, sid, fid, &nav_id).await;
                emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
                emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", fail_ev()).await;
                return Err(BidiError::unknown_error(exc.text()));
            }
            let val = out.info.value.unwrap_or(Value::Null);
            if let Some(err) = val.get("__err").and_then(Value::as_str) {
                clear_child_pending_nav(hub, sid, fid, &nav_id).await;
                emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
                emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", fail_ev()).await;
                return Err(if err == "no_such_frame" {
                    no_frame(fid)
                } else {
                    BidiError::unknown_error(format!("child frame navigation {err}"))
                });
            }
            calls
        }
        Err(e) => {
            clear_child_pending_nav(hub, sid, fid, &nav_id).await;
            emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", fail_ev()).await;
            return Err(BidiError::from_session_err(e));
        }
    };

    if wait == "none" {
        emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
        return Ok(json!({ "navigation": nav_id, "url": target_url }));
    }

    let probe_js = format!(
        "(function(){{\
         var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
         if(!f)return{{__err:'aborted'}};\
         var h=c.iframeHandles?c.iframeHandles(f,false):null;\
         var u=(h&&h.doc&&h.doc.URL)||(h&&h.win&&h.win.location&&h.win.location.href)||'';\
         if(u==='data:text/html,'&&!/^\\s*data:/i.test({url_lit}))return{{__err:'blocked'}};\
         return{{url:u}};}})()"
    );
    let probe = eval_quick(&ctx.engine_session, probe_js).await;
    if let Some(err) = probe
        .as_ref()
        .and_then(|v| v.get("__err"))
        .and_then(Value::as_str)
    {
        clear_child_pending_nav(hub, sid, fid, &nav_id).await;
        emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
        emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", fail_ev()).await;
        return Err(BidiError::unknown_error(format!(
            "child frame navigation {err}"
        )));
    }
    if top_coep && iframe_blocked_by_coep(&top_url, &target_url, None) {
        clear_child_pending_nav(hub, sid, fid, &nav_id).await;
        emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
        emit_ctx(hub, sid, ctx, "browsingContext.navigationFailed", fail_ev()).await;
        return Err(BidiError::unknown_error(
            "child frame navigation blocked by COEP",
        ));
    }
    let landed_url = probe
        .as_ref()
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| target_url.clone());

    {
        let mut g = hub.lock().await;
        if let Some(s) = g.sessions.get_mut(sid) {
            let (old_r, old_sbs, new_r) = if let Some(cf) = s.extras.child_frames.get_mut(fid) {
                cf.pending_nav = None;
                cf.url = landed_url.clone();
                let old = std::mem::replace(&mut cf.realm_id, new_realm_id());
                let sbs: Vec<String> = cf.sandbox_realms.drain().map(|(_, r)| r).collect();
                let rinfo = child_realm_info_json_hub(cf, None);
                (Some(old), sbs, Some(rinfo))
            } else {
                (None, Vec::new(), None)
            };
            for sb_r in old_sbs {
                emit_event_locked(
                    s,
                    Some(fid),
                    Some(&ctx.user_context),
                    "script.realmDestroyed",
                    json!({ "realm": sb_r }),
                );
            }
            if let (Some(old), Some(rinfo)) = (old_r, new_r) {
                emit_event_locked(
                    s,
                    Some(fid),
                    Some(&ctx.user_context),
                    "script.realmDestroyed",
                    json!({ "realm": old }),
                );
                emit_event_locked(
                    s,
                    Some(fid),
                    Some(&ctx.user_context),
                    "script.realmCreated",
                    rinfo,
                );
            }
            let ev = json!({
                "context": fid, "navigation": nav_id, "timestamp": ts,
                "url": landed_url, "userContext": ctx.user_context,
            });
            for m in [
                "browsingContext.navigationCommitted",
                "browsingContext.domContentLoaded",
                "browsingContext.load",
            ] {
                emit_event_locked(s, Some(fid), Some(&ctx.user_context), m, ev.clone());
            }
        }
    }
    emit_console_calls(hub, sid, &ctx.top_context_id, calls).await;
    let has_dialog = ctx
        .pending_dialog
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    if !has_dialog {
        let _ = sync_child_frames(hub, sid, &ctx.top_context_id, &ctx.engine_session, false).await;
    }
    Ok(json!({ "navigation": nav_id, "url": landed_url }))
}

// ---------------------------------------------------------------------------
// Screenshot capture (`browsingContext.captureScreenshot`)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "screenshot"))]
pub(super) async fn handle_capture_screenshot(_: &BidiHub, _: &str, _: &Value) -> Res {
    Err(BidiError::unsupported_operation(
        "screenshot feature disabled",
    ))
}

#[cfg(feature = "screenshot")]
fn parse_image_size(p: &Value) -> Result<(Option<u64>, Option<u64>), BidiError> {
    let Some(obj) = opt_obj(p, "imageSize")? else {
        return Ok((None, None));
    };
    let pos_int = |k: &str| -> Result<Option<u64>, BidiError> {
        match obj.get(k) {
            None => Ok(None),
            Some(v) => v
                .as_u64()
                .filter(|&n| (1..=MAX_SAFE_UINT).contains(&n))
                .map(Some)
                .ok_or_else(|| bad_arg(format!("invalid imageSize.{k}"))),
        }
    };
    Ok((pos_int("maxWidth")?, pos_int("maxHeight")?))
}

#[cfg(feature = "screenshot")]
pub(super) fn compute_scaled_size(
    w: u32,
    h: u32,
    max_w: Option<u64>,
    max_h: Option<u64>,
) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    let (wf, hf) = (w as f64, h as f64);
    let sw = max_w
        .filter(|&m| (m as f64) < wf)
        .map_or(1.0, |m| (m as f64) / wf);
    let sh = max_h
        .filter(|&m| (m as f64) < hf)
        .map_or(1.0, |m| (m as f64) / hf);
    if sw >= 1.0 && sh >= 1.0 {
        return (w, h);
    }
    if sw <= sh {
        let nw = (max_w.unwrap_or(u64::from(w)).min(u64::from(w)) as u32).max(1);
        let mut nh = (hf * (nw as f64) / wf).round().max(1.0) as u32;
        if let Some(mh) = max_h {
            nh = nh.min((mh.min(u64::from(h)) as u32).max(1));
        }
        (nw, nh.clamp(1, h))
    } else {
        let nh = (max_h.unwrap_or(u64::from(h)).min(u64::from(h)) as u32).max(1);
        let mut nw = (wf * (nh as f64) / hf).round().max(1.0) as u32;
        if let Some(mw) = max_w {
            nw = nw.min((mw.min(u64::from(w)) as u32).max(1));
        }
        (nw.clamp(1, w), nh)
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn resize_rgba(src: &DecodedImage, dst_w: u32, dst_h: u32) -> DecodedImage {
    if src.width == dst_w && src.height == dst_h {
        return src.clone();
    }
    let (sw, sh) = (src.width as usize, src.height as usize);
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.rgba.len() < sw.saturating_mul(sh) * 4 {
        return DecodedImage::new(dst_w, dst_h, out);
    }
    let (scale_x, scale_y) = ((sw as f64) / (dw as f64), (sh as f64) / (dh as f64));
    for y in 0..dh {
        let sy0 = ((y as f64) * scale_y).floor() as usize;
        let sy1 = ((((y + 1) as f64) * scale_y).ceil() as usize).clamp(sy0 + 1, sh);
        for x in 0..dw {
            let sx0 = ((x as f64) * scale_x).floor() as usize;
            let sx1 = ((((x + 1) as f64) * scale_x).ceil() as usize).clamp(sx0 + 1, sw);
            let mut acc = [0u64; 4];
            let mut count = 0u64;
            for sy in sy0..sy1 {
                let row = sy * sw;
                for sx in sx0..sx1 {
                    let i = (row + sx) * 4;
                    for (a, &v) in acc.iter_mut().zip(&src.rgba[i..i + 4]) {
                        *a += u64::from(v);
                    }
                    count += 1;
                }
            }
            let di = (y * dw + x) * 4;
            let half = count / 2;
            for (dst, &sum) in out[di..di + 4].iter_mut().zip(&acc) {
                *dst = ((sum + half) / count) as u8;
            }
        }
    }
    DecodedImage::new(dst_w, dst_h, out)
}

#[cfg(feature = "screenshot")]
pub(super) fn parse_screenshot_format(p: &Value) -> Result<Option<u8>, BidiError> {
    let Some(fv) = opt_obj(p, "format")? else {
        return Ok(None);
    };
    let q = opt_f64(fv, "quality")?;
    if q.is_some_and(|n| !n.is_finite() || !(0.0..=1.0).contains(&n)) {
        return Err(bad_arg("format.quality must be in 0..=1"));
    }
    let raw_ty = req_str_any(fv, "type")?;
    if raw_ty.eq_ignore_ascii_case("image/jpeg") {
        Ok(Some(
            (q.unwrap_or(0.9) * 100.0).round().clamp(1.0, 100.0) as u8
        ))
    } else {
        Ok(None)
    }
}

#[cfg(feature = "screenshot")]
pub(super) async fn handle_capture_screenshot(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let whole = match opt_str(p, "origin")? {
        None | Some("viewport") => false,
        Some("document") => true,
        Some(o) => return Err(bad_arg(format!("invalid origin: {o}"))),
    };
    let jpeg_q = parse_screenshot_format(p)?;
    let (max_w, max_h) = parse_image_size(p)?;

    enum ParsedClip {
        None,
        Box(f64, f64, f64, f64),
        Element(String),
    }
    let parsed_clip = match opt_obj(p, "clip")? {
        None => ParsedClip::None,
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
                ParsedClip::Box(x, y, w, h)
            }
            "element" => {
                let el_obj = opt_obj(cv, "element")?.ok_or_else(|| bad_arg("clip.element"))?;
                ParsedClip::Element(req_str_any(el_obj, "sharedId")?.to_string())
            }
            o => return Err(bad_arg(format!("invalid clip.type: {o}"))),
        },
    };

    let ctx = resolve_context(hub, sid, cid).await?;
    let eng = &ctx.engine_session;
    let dpr = query_viewport(eng).await.2.clamp(0.1, 4.0);

    let clip_rect = match parsed_clip {
        ParsedClip::None => None,
        ParsedClip::Box(x, y, w, h) => Some((x, y, w, h)),
        ParsedClip::Element(sh) => {
            let lit = js_json(&Value::String(sh.clone()));
            let js = format!(
                "(function(){{{BIDI_SERIALIZE_HELPER_JS}\
                 var e=__bidiLookupShared({lit});if(!e)return{{__err:1}};\
                 if(e.nodeType!==1||typeof e.getBoundingClientRect!=='function')return{{__err:2}};\
                 var r=e.getBoundingClientRect(),w=(e.ownerDocument&&e.ownerDocument.defaultView)||window;\
                 return{{x:r.left,y:r.top,w:r.width,h:r.height,sx:w.scrollX||0,sy:w.scrollY||0}};}})()"
            );
            let v = eval_priv(hub, sid, &ctx.top_context_id, eng, js, 5000).await?;
            match v.get("__err").and_then(Value::as_u64) {
                Some(1) => return Err(BidiError::no_such_node(format!("unknown element: {sh}"))),
                Some(2) => {
                    return Err(BidiError::new(
                        "no such element",
                        format!("node is not an element: {sh}"),
                    ));
                }
                _ => {}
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
    };

    let mut out_img = if let Some(ref fid) = ctx.frame_id {
        capture_child_frame(eng, fid, whole, dpr, clip_rect).await?
    } else {
        capture_top_frame(eng, whole, dpr, clip_rect).await?
    };

    if max_w.is_some() || max_h.is_some() {
        let (nw, nh) = compute_scaled_size(out_img.width, out_img.height, max_w, max_h);
        if (nw, nh) != (out_img.width, out_img.height) {
            out_img = tokio::task::spawn_blocking(move || resize_rgba(&out_img, nw, nh))
                .await
                .map_err(|e| bad_cap(format!("resize task failed: {e}")))?;
        }
    }

    let b64 = tokio::task::spawn_blocking(move || encode_shot(out_img, jpeg_q))
        .await
        .map_err(|e| bad_cap(format!("encode task failed: {e}")))?
        .map_err(bad_cap)?;
    Ok(json!({ "data": b64 }))
}

#[cfg(feature = "screenshot")]
async fn capture_top_frame(
    eng: &str,
    whole: bool,
    dpr: f64,
    clip_rect: Option<(f64, f64, f64, f64)>,
) -> Result<DecodedImage, BidiError> {
    if whole && clip_rect.is_none() {
        let js = "(function(){var de=document.documentElement,b=document.body;return[\
            Math.max(de?de.scrollWidth||0:0,b?b.scrollWidth||0:0,window.innerWidth||0),\
            Math.max(de?de.scrollHeight||0:0,b?b.scrollHeight||0:0,window.innerHeight||0)];})()";
        if let Some(arr) = eval_quick(eng, js.into()).await
            && let (Some(dw), Some(dh)) = (
                arr.get(0).and_then(Value::as_f64),
                arr.get(1).and_then(Value::as_f64),
            )
        {
            let (pw, ph) = (dw * dpr, dh * dpr);
            if pw > 32_767.0 || ph > 32_767.0 || pw * ph > 256_000_000.0 {
                return Err(BidiError::unsupported_operation(
                    "document dimensions exceed screenshot limit",
                ));
            }
        }
    }
    match clip_rect {
        None => capture_and_composite(eng, whole, dpr, None).await,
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
                    return Err(bad_cap("clip rect is outside document bounds"));
                }
                let cc = (
                    ix0 as f32,
                    iy0 as f32,
                    iw.clamp(1.0, 16_000.0) as f32,
                    ih.clamp(1.0, 16_000.0) as f32,
                );
                let img = capture_and_composite(eng, true, dpr, Some(cc)).await?;
                let rx = cut_x - (cc.0 as f64 * dpr).round() as i32;
                let ry = cut_y - (cc.1 as f64 * dpr).round() as i32;
                if (rx, ry, img.width, img.height) == (0, 0, cut_w, cut_h) {
                    Ok(img)
                } else {
                    Ok(crop_rgba(&img, rx, ry, cut_w, cut_h))
                }
            } else {
                let img = capture_and_composite(eng, false, dpr, None).await?;
                crop_viewport_intersect(&img, cut_x, cut_y, cut_w, cut_h)
            }
        }
    }
}

#[cfg(feature = "screenshot")]
fn crop_viewport_intersect(
    img: &DecodedImage,
    cut_x: i32,
    cut_y: i32,
    cut_w: u32,
    cut_h: u32,
) -> Result<DecodedImage, BidiError> {
    let x0 = cut_x.max(0);
    let y0 = cut_y.max(0);
    let x1 = cut_x.saturating_add(cut_w as i32).min(img.width as i32);
    let y1 = cut_y.saturating_add(cut_h as i32).min(img.height as i32);
    if x1 <= x0 || y1 <= y0 {
        return Err(bad_cap("clip rect is outside the viewport"));
    }
    Ok(crop_rgba(img, x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

#[cfg(feature = "screenshot")]
async fn capture_child_frame(
    eng: &str,
    fid: &str,
    whole: bool,
    dpr: f64,
    clip_rect: Option<(f64, f64, f64, f64)>,
) -> Result<DecodedImage, BidiError> {
    let fid_lit = js_json(&Value::String(fid.to_string()));
    let wjs = if whole { "true" } else { "false" };
    let js = format!(
        "(function(){{\
         var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
         if(!f)return{{__err:1}};\
         var h=c.iframeHandles?c.iframeHandles(f,true):null,d=(h&&h.doc)||null;\
         if(!d){{try{{d=f.contentDocument;}}catch(_){{}}}}\
         var re=(d&&d._root)||(d&&d.documentElement)||null,nid=re&&globalThis._nodeId?globalThis._nodeId(re):null;\
         if(nid==null)return{{__err:2}};\
         var g=c.iframeHostGeom?c.iframeHostGeom(f,''):null,cw=0,ch=0,scx=1;\
         if(g&&g.length>=15&&g[2]>0&&g[3]>0){{cw=g[2];ch=g[3];scx=Math.hypot(g[4],g[5])||1;}}\
         else{{var r=f.getBoundingClientRect();cw=r.width;ch=r.height;}}\
         try{{for(var pz=f;pz&&pz.nodeType===1;pz=pz.parentElement){{var zcs=getComputedStyle(pz),zv=parseFloat(zcs&&zcs.zoom);if(zv&&isFinite(zv)&&zv>0&&zv!==1)scx*=zv;}}}}catch(_){{}}\
         if(cw<=0||ch<=0)return{{__err:2}};\
         var de=d.documentElement,bd=d.body;\
         var dw=Math.max(cw,de?de.scrollWidth||0:0,bd?bd.scrollWidth||0:0);\
         var dh=Math.max(ch,de?de.scrollHeight||0:0,bd?bd.scrollHeight||0:0),kids=[];\
         function walkKids(doc,ox,oy,osc,depth){{\
           if(!doc||depth>4||kids.length>=32)return;\
           var ls=doc.querySelectorAll?doc.querySelectorAll('iframe'):[];\
           for(var i=0;i<ls.length;i++){{\
             var kf=ls[i],kh=c.iframeHandles?c.iframeHandles(kf,true):null,kd=(kh&&kh.doc)||null;\
             if(!kd){{try{{kd=kf.contentDocument;}}catch(_){{}}}}\
             var kre=(kd&&kd._root)||(kd&&kd.documentElement)||null,knid=kre&&globalThis._nodeId?globalThis._nodeId(kre):null;\
             if(knid==null)continue;\
             var kg=c.iframeHostGeom?c.iframeHostGeom(kf,''):null,kx,ky,kcw,kch,ksc=1;\
             if(kg&&kg.length>=15&&kg[2]>0&&kg[3]>0){{\
               var lx=kg[0]+kg[12],ly=kg[1]+kg[13];\
               kx=kg[4]*lx+kg[6]*ly+kg[8]+kg[10];ky=kg[5]*lx+kg[7]*ly+kg[9]+kg[11];\
               kcw=Math.round(kg[2]);kch=Math.round(kg[3]);ksc=Math.hypot(kg[4],kg[5])||1;\
             }}else{{var kr=kf.getBoundingClientRect();if(!kr||kr.width<=0||kr.height<=0)continue;\
               kx=kr.left;ky=kr.top;kcw=Math.round(kr.width);kch=Math.round(kr.height);}}\
             var ax=ox+kx*osc,ay=oy+ky*osc,asc=osc*ksc;\
             kids.push([ax,ay,kcw,kch,asc,knid]);walkKids(kd,ax,ay,asc,depth+1);\
           }}\
         }}\
         walkKids(d,0,0,1,0);\
         return{{nid:nid,cw:{wjs}?dw:cw,ch:{wjs}?dh:ch,scx:scx,kids:kids}};}})()"
    );
    let Some(info) = eval_quick(eng, js).await else {
        return Err(bad_cap("failed to inspect child frame"));
    };
    match info.get("__err").and_then(Value::as_u64) {
        Some(1) => return Err(no_frame(fid)),
        Some(_) => return Err(bad_cap("child frame has no paintable document")),
        None => {}
    }
    let nid = info
        .get("nid")
        .and_then(Value::as_u64)
        .ok_or_else(|| bad_cap("missing frame root node"))? as u32;
    let cw = info.get("cw").and_then(Value::as_f64).unwrap_or(0.0);
    let ch = info.get("ch").and_then(Value::as_f64).unwrap_or(0.0);
    let scx = info
        .get("scx")
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    if cw <= 0.0 || ch <= 0.0 {
        return Err(bad_cap("child frame has zero dimensions"));
    }
    let eff = (dpr * scx).clamp(0.1, 4.0);
    let (w, h, rgba) = send_command(eng, |reply| SessionCommand::SubdocRaster {
        root_nid: nid,
        width: (cw as f32).clamp(1.0, 8192.0),
        height: (ch as f32).clamp(1.0, 8192.0),
        scale: eff as f32,
        reply,
    })
    .await
    .map_err(|e| bad_cap(BidiError::from_session_err(e).message))?
    .ok_or_else(|| bad_cap("failed to rasterize child frame"))?;

    let mut img = DecodedImage::new(w, h, rgba);
    let kids: Vec<(f64, f64, f64, f64, f64, u32)> = info
        .get("kids")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    composite_rows(eng, &mut img, kids, eff, (0.0, 0.0)).await;

    match clip_rect {
        None => Ok(img),
        Some((cx, cy, clw, clh)) => {
            let (cut_x, cut_y) = ((cx * eff).round() as i32, (cy * eff).round() as i32);
            let cut_w = ((clw * eff).round() as u32).max(1);
            let cut_h = ((clh * eff).round() as u32).max(1);
            if u64::from(cut_w).saturating_mul(u64::from(cut_h)) > 64 * 1024 * 1024 {
                return Err(bad_cap("clip exceeds pixel limit"));
            }
            if whole {
                Ok(crop_rgba(&img, cut_x, cut_y, cut_w, cut_h))
            } else {
                crop_viewport_intersect(&img, cut_x, cut_y, cut_w, cut_h)
            }
        }
    }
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
async fn composite_rows(
    eng: &str,
    img: &mut DecodedImage,
    rows: Vec<(f64, f64, f64, f64, f64, u32)>,
    base_scale: f64,
    origin: (f64, f64),
) {
    let (bw, bh) = (img.width as usize, img.height as usize);
    for (x, y, cw, ch, scx, nid) in rows.into_iter().take(32) {
        if !x.is_finite() || !y.is_finite() || cw <= 0.0 || ch <= 0.0 || !scx.is_finite() {
            continue;
        }
        let (cwf, chf) = (
            (cw as f32).clamp(1.0, 4096.0),
            (ch as f32).clamp(1.0, 4096.0),
        );
        let mut eff = ((base_scale * scx) as f32).clamp(0.1, 4.0);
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
            let dx = ((x - origin.0) * base_scale).round() as i64;
            let dy = ((y - origin.1) * base_scale).round() as i64;
            blit_rgba_clipped(dst, bw, bh, &src, sw as usize, sh as usize, dx, dy);
        }
    }
}

#[cfg(feature = "screenshot")]
async fn capture_and_composite(
    eng: &str,
    full_page: bool,
    dpr: f64,
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<DecodedImage, BidiError> {
    let raster_scale = dpr.max(1.0);
    let origin = clip.map_or((0.0, 0.0), |c| (c.0 as f64, c.1 as f64));
    let cap = send_command(eng, |reply| SessionCommand::CaptureRgba {
        full_page,
        scale: raster_scale as f32,
        clip,
        reply,
    })
    .await;
    let (w, h, rgba) = cap.map_err(|e| bad_cap(BidiError::from_session_err(e).message))?;
    let mut img = DecodedImage::new(w, h, rgba);
    let wjs = if full_page { "true" } else { "false" };
    let js = format!(
        "(function(){{\
         var c=globalThis.__diting_cdp,sx=window.scrollX||0,sy=window.scrollY||0,out=[];\
         function walk(doc,ox,oy,osc,depth){{\
           if(!doc||depth>4||out.length>=32)return;\
           var ls=doc.querySelectorAll?doc.querySelectorAll('iframe'):[];\
           for(var i=0;i<ls.length;i++){{\
             var f=ls[i],h=c&&c.iframeHandles?c.iframeHandles(f,true):null,d=(h&&h.doc)||null;\
             if(!d){{try{{d=f.contentDocument;}}catch(_){{}}}}\
             var re=(d&&d._root)||(d&&d.documentElement)||null,n=re&&globalThis._nodeId?globalThis._nodeId(re):null;\
             if(n==null)continue;\
             var g=c&&c.iframeHostGeom?c.iframeHostGeom(f,''):null,x,y,cw,ch,sc=1;\
             if(g&&g.length>=15&&g[2]>0&&g[3]>0){{\
               var lx=g[0]+g[12],ly=g[1]+g[13];\
               x=g[4]*lx+g[6]*ly+g[8]+g[10]-(depth===0&&!({wjs}||g[14])?sx:0);\
               y=g[5]*lx+g[7]*ly+g[9]+g[11]-(depth===0&&!({wjs}||g[14])?sy:0);\
               cw=Math.round(g[2]);ch=Math.round(g[3]);sc=Math.hypot(g[4],g[5])||1;\
             }}else{{var r=f.getBoundingClientRect();if(!r||r.width<=0||r.height<=0)continue;\
               x=r.left+(depth===0&&{wjs}?sx:0);y=r.top+(depth===0&&{wjs}?sy:0);\
               cw=Math.round(r.width);ch=Math.round(r.height);}}\
             var ax=ox+x*osc,ay=oy+y*osc,asc=osc*sc;\
             out.push([ax,ay,cw,ch,asc,n]);walk(d,ax,ay,asc,depth+1);\
           }}\
         }}\
         walk(document,0,0,1,0);return out;}})()"
    );
    let rows: Vec<(f64, f64, f64, f64, f64, u32)> = eval_quick(eng, js)
        .await
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    composite_rows(eng, &mut img, rows, raster_scale, origin).await;
    if dpr < 1.0 {
        let dw = ((img.width as f64) * dpr).round().max(1.0) as u32;
        let dh = ((img.height as f64) * dpr).round().max(1.0) as u32;
        img = tokio::task::spawn_blocking(move || resize_rgba(&img, dw, dh))
            .await
            .map_err(|e| bad_cap(format!("dpr downscale failed: {e}")))?;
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

// ---------------------------------------------------------------------------
// PDF printing (`browsingContext.print`)
// ---------------------------------------------------------------------------

#[cfg(not(all(feature = "screenshot", feature = "authoring")))]
pub(super) async fn handle_print(_: &BidiHub, _: &str, _: &Value) -> Res {
    Err(BidiError::unsupported_operation(
        "print requires screenshot and authoring features",
    ))
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
pub(super) async fn handle_print(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    use crate::session::PrintToPdfError;
    let cid = req_str_any(p, "context")?;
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
    let cm = |obj: Option<&Value>, k: &str, def: f64, min_cm: f64| -> Result<f64, BidiError> {
        let n = obj.map_or(Ok(None), |o| opt_f64(o, k))?.unwrap_or(def);
        if !n.is_finite() || !(min_cm..=2540.0).contains(&n) {
            return Err(bad_arg(format!("invalid print '{k}'")));
        }
        Ok(n / 2.54)
    };
    let (m, pg) = (opt_obj(p, "margin")?, opt_obj(p, "page")?);
    let (mt, mb) = (cm(m, "top", 1.0, 0.0)?, cm(m, "bottom", 1.0, 0.0)?);
    let (ml, mr) = (cm(m, "left", 1.0, 0.0)?, cm(m, "right", 1.0, 0.0)?);
    let min_page = MIN_PRINT_PAGE_CM - 1e-9;
    let (pw, ph) = (
        cm(pg, "width", 21.59, min_page)?,
        cm(pg, "height", 27.94, min_page)?,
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
    if ctx.frame_id.is_some() {
        return Err(bad_arg("print requires a top-level browsing context"));
    }
    if mt + mb > paper_h_in + 1e-6 || ml + mr > paper_w_in + 1e-6 {
        return Err(BidiError::unsupported_operation(
            "margins exceed page dimensions",
        ));
    }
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

// ---------------------------------------------------------------------------
// Node location (`browsingContext.locateNodes`)
// ---------------------------------------------------------------------------

const LOCATE_JS: &str = concat!(
    "var __bb=__bidiWd&&__bidiWd.__bidiBuiltins;",
    "var __call=(__bb&&__bb.FnCall&&__bb.FnApply)?function(f,t){var a=[];for(var i=2;i<arguments.length;i++)a[a.length]=arguments[i];return __bb.FnCall.call(__bb.FnApply,f,t,a);}:((__bidiC&&__bidiC.fnCall)||Function.prototype.call.bind(Function.prototype.call));",
    "var __cpGet=__bidiC&&__bidiC.isoCleanProtoGet;",
    "var __nodeP=__cpGet&&typeof Node==='function'&&Node.prototype?__cpGet(Node.prototype):null;",
    "var __elP=__cpGet&&typeof Element==='function'&&Element.prototype?__cpGet(Element.prototype):null;",
    "var __dfP=__cpGet&&typeof DocumentFragment==='function'&&DocumentFragment.prototype?__cpGet(DocumentFragment.prototype):null;",
    "var __docP=__cpGet&&typeof Document==='function'&&Document.prototype?__cpGet(Document.prototype):null;",
    "var __heP=__cpGet&&typeof HTMLElement==='function'&&HTMLElement.prototype?__cpGet(HTMLElement.prototype):null;",
    "var __ntG=(__bb&&__bb.gNodeType)||(__nodeP&&__nodeP.nodeType&&__nodeP.nodeType.get);",
    "var __tcG=(__bb&&__bb.gTextContent)||(__nodeP&&__nodeP.textContent&&__nodeP.textContent.get);",
    "var __lnG=(__bb&&__bb.gLocalName)||(__elP&&__elP.localName&&__elP.localName.get);",
    "var __elChG=(__bb&&__bb.gElChildren)||(__elP&&__elP.children&&__elP.children.get);",
    "var __dfChG=(__bb&&__bb.gDfChildren)||(__dfP&&__dfP.children&&__dfP.children.get);",
    "var __itG=(__bb&&__bb.gInnerText)||(__heP&&__heP.innerText&&__heP.innerText.get);",
    "var __elQsa=(__bb&&__bb.elQsa)||(__elP&&__elP.querySelectorAll&&__elP.querySelectorAll.value);",
    "var __dfQsa=(__bb&&__bb.dfQsa)||(__dfP&&__dfP.querySelectorAll&&__dfP.querySelectorAll.value);",
    "var __docQsa=(__bb&&__bb.docQsa)||(__docP&&__docP.querySelectorAll&&__docP.querySelectorAll.value);",
    "var __docEval=(__bb&&__bb.docEval)||(__docP&&__docP.evaluate&&__docP.evaluate.value);",
    "function gNt(n){try{return __ntG?(__call(__ntG,n)|0):(n.nodeType|0);}catch(_){return n.nodeType|0;}}",
    "function gCh(n){var nt=gNt(n);try{if(nt===1&&__elChG)return __call(__elChG,n);if(nt===11&&__dfChG)return __call(__dfChG,n);}catch(_){}return n.children||[];}",
    "function gTc(n){try{return __tcG?__call(__tcG,n):n.textContent;}catch(_){return n.textContent;}}",
    "function gIt(n){try{if(__itG&&n instanceof HTMLElement)return __call(__itG,n);}catch(_){}return typeof n.innerText==='string'?n.innerText:(gTc(n)||'');}",
    "function gLn(n){try{return __lnG?__call(__lnG,n):n.localName;}catch(_){return n.localName;}}",
    "function runQsa(r,sel){var nt=gNt(r);if(nt===1&&typeof __elQsa==='function')return __call(__elQsa,r,sel);if(nt===11&&typeof __dfQsa==='function')return __call(__dfQsa,r,sel);if(nt===9&&typeof __docQsa==='function')return __call(__docQsa,r,sel);return r.querySelectorAll(sel);}",
    "var __doc=document;",
    "if(cfg.frameId){var __fe=(__bidiC&&typeof __bidiC.findIframeById==='function')?__bidiC.findIframeById(cfg.frameId):null;if(!__fe)return{__err:'no_such_frame',__msg:'unknown browsing context'};var __fh=(__bidiC&&typeof __bidiC.iframeHandles==='function')?__bidiC.iframeHandles(__fe,true):null;__doc=(__fh&&__fh.doc)||null;if(!__doc){try{__doc=__fe.contentDocument;}catch(_){}}if(!__doc)return{__err:'no_such_frame',__msg:'iframe document unavailable'};}",
    "var roots=[];if(cfg.startNodes){for(var si=0;si<cfg.startNodes.length;si++){var sid0=cfg.startNodes[si],rawSn=__bidiWd.map[sid0]||null;if(rawSn){var rnt=gNt(rawSn);if(rnt!==1&&rnt!==9&&rnt!==11)return{__err:'invalid_argument',__msg:'startNode is not an Element, Document, or ShadowRoot'};}var sn=__bidiLookupShared(sid0);if(!sn)return{__err:'no_such_node',__msg:'unknown startNode'};var snt=gNt(sn);if(snt!==1&&snt!==9&&snt!==11)return{__err:'invalid_argument',__msg:'startNode is not an Element, Document, or ShadowRoot'};roots.push(sn);}}else{roots.push(__doc);}",
    "var found=[],seen=new Set(),cap=cfg.maxNodeCount||0;function add(n){if(!n||seen.has(n))return;seen.add(n);found.push(n);}var loc=cfg.locator;",
    "if(loc.type==='css'){for(var ri=0;ri<roots.length;ri++){var r=roots[ri];if(typeof r.querySelectorAll!=='function'&&!__elQsa&&!__dfQsa&&!__docQsa)continue;var list;try{list=runQsa(r,loc.value);}catch(e){return{__err:'invalid_selector',__msg:String(e&&e.message||e)};}for(var i=0;i<list.length;i++){add(list[i]);if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "else if(loc.type==='xpath'){for(var ri=0;ri<roots.length;ri++){var snap;try{snap=(typeof __docEval==='function'&&__doc===document)?__call(__docEval,__doc,loc.value,roots[ri],null,7,null):__doc.evaluate(loc.value,roots[ri],null,7,null);}catch(e){var em=String(e&&e.message||e);if(e&&(e.name==='NamespaceError'||e.code===14||em.toLowerCase().indexOf('namespace')!==-1))return{__err:'unknown_error',__msg:em};return{__err:'invalid_selector',__msg:em};}for(var i=0;i<snap.snapshotLength;i++){add(snap.snapshotItem(i));if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "else if(loc.type==='innerText'){var nd=loc.ignoreCase?loc.value.toLowerCase():loc.value,pt=loc.matchType==='partial',md=loc.maxDepth;function hit(el){var t=String(gIt(el)||'').trim();if(loc.ignoreCase)t=t.toLowerCase();return pt?t.indexOf(nd)!==-1:t===nd;}function walk(n,d){if(!n||(cap&&found.length>=cap))return false;var ch=false,ks=gCh(n);if(md==null||d<md){for(var i=0;i<ks.length;i++){if(walk(ks[i],d+1))ch=true;}}if(ch)return true;if(gNt(n)===1&&hit(n)){add(n);return true;}return false;}for(var ri=0;ri<roots.length;ri++){var rnt0=gNt(roots[ri]);var st=rnt0===9?(roots[ri].documentElement||roots[ri].body):roots[ri];if(st)walk(st,0);}}",
    "else if(loc.type==='context'){var tg=(__bidiC&&typeof __bidiC.findIframeById==='function')?__bidiC.findIframeById(loc.context):null;if(tg){function inSubtree(root,node){if(root===__doc)return true;for(var cur=node;cur;cur=cur.parentNode||cur.host){if(cur===root)return true;}return false;}for(var ri=0;ri<roots.length;ri++){if(inSubtree(roots[ri],tg)){add(tg);break;}}}}",
    "else if(loc.type==='accessibility'){var rm={button:'button',textarea:'textbox',img:'img',nav:'navigation',main:'main',aside:'complementary',ul:'list',ol:'list',li:'listitem',table:'table',tr:'row',td:'cell',th:'columnheader',form:'form',dialog:'dialog',article:'article',option:'option',progressbar:'progressbar',header:'banner',footer:'contentinfo'},im={checkbox:'checkbox',radio:'radio',button:'button',submit:'button',reset:'button',search:'searchbox',number:'spinbutton',range:'slider'},nfc={button:1,link:1,heading:1,menuitem:1,menuitemcheckbox:1,menuitemradio:1,option:1,tab:1,checkbox:1,radio:1,'switch':1,cell:1,columnheader:1,rowheader:1,row:1,treeitem:1,tooltip:1,gridcell:1},nfct={label:1,legend:1,summary:1,caption:1,figcaption:1};function roleOf(e){var x=e.getAttribute&&e.getAttribute('role');if(x)return x.trim().split(/\\s+/)[0].toLowerCase();var t=String(gLn(e)||'').toLowerCase();if(rm[t])return rm[t];if(t==='a'&&e.hasAttribute&&e.hasAttribute('href'))return'link';if(t==='select')return e.multiple?'listbox':'combobox';if(/^h[1-6]$/.test(t))return'heading';if(t==='input')return im[(e.getAttribute('type')||'text').toLowerCase()]||'textbox';return'';}function nameOf(e){var lb=e.getAttribute&&e.getAttribute('aria-labelledby');if(lb){var ps=lb.trim().split(/\\s+/).map(function(id){var x=__doc.getElementById?__doc.getElementById(id):null;return x?(String(gTc(x)||'')).trim():'';}).filter(Boolean);if(ps.length)return ps.join(' ');}var al=e.getAttribute&&e.getAttribute('aria-label');if(al!=null&&al.trim()!=='')return al.trim();if(e.id&&__doc.querySelector){var l=__doc.querySelector('label[for='+JSON.stringify(e.id)+']');if(l)return String(gTc(l)||'').trim();}var alt=e.getAttribute&&e.getAttribute('alt');if(alt!=null&&alt.trim()!=='')return alt.trim();var t=String(gLn(e)||'').toLowerCase();if(t==='input'){var it=(e.getAttribute('type')||'text').toLowerCase();if((it==='button'||it==='submit'||it==='reset')&&e.value)return String(e.value).trim();var ph=e.getAttribute('placeholder');if(ph)return ph.trim();}var tl=e.getAttribute&&e.getAttribute('title');if(tl!=null&&tl.trim()!=='')return tl.trim();var r=roleOf(e);if(nfc[r]||nfct[t])return String(gIt(e)||'').trim();return'';}var wr=loc.role!=null?String(loc.role).toLowerCase():null,wn=loc.name!=null?String(loc.name):null;for(var ri=0;ri<roots.length;ri++){var ls=runQsa(roots[ri],'*');for(var i=0;i<ls.length;i++){var e=ls[i];if(wr!==null&&roleOf(e)!==wr)continue;if(wn!==null&&nameOf(e)!==wn)continue;if(wr===null&&wn===null&&!roleOf(e))continue;add(e);if(cap&&found.length>=cap)break;}if(cap&&found.length>=cap)break;}}",
    "var nodes=[];for(var fi=0;fi<found.length;fi++)nodes.push(__bidiSerialize(found[fi],cfg.serOpts));return{nodes:nodes};"
);

pub(super) async fn handle_locate_nodes(hub: &BidiHub, sid: &str, p: &Value) -> Res {
    let cid = req_str_any(p, "context")?;
    let max_count = opt_u64(p, "maxNodeCount")?;
    if max_count == Some(0) {
        return Err(bad_arg("maxNodeCount must be >= 1"));
    }
    let start_ids: Option<Vec<String>> = match p.get("startNodes") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) if !arr.is_empty() => {
            let mut ids = Vec::with_capacity(arr.len());
            for x in arr {
                if !x.is_object() {
                    return Err(bad_arg("startNode must be object"));
                }
                if let Some(nt) = x
                    .get("value")
                    .and_then(|v| v.get("nodeType"))
                    .and_then(Value::as_u64)
                    && !matches!(nt, 1 | 9 | 11)
                {
                    return Err(bad_arg(
                        "startNode must be an Element, Document, or ShadowRoot",
                    ));
                }
                ids.push(req_str(x, "sharedId")?.to_string());
            }
            Some(ids)
        }
        _ => return Err(bad_arg("startNodes must be non-empty array")),
    };
    let loc = opt_obj(p, "locator")?.ok_or_else(|| bad_arg("missing locator"))?;
    let lv = || {
        loc.get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_arg("value"))
    };
    let mut context_locator_target: Option<String> = None;
    let loc_spec = match loc.get("type").and_then(Value::as_str) {
        Some("css") => json!({"type": "css", "value": lv()?}),
        Some("xpath") => {
            let v = lv()?;
            if v.is_empty() {
                return Err(BidiError::invalid_selector("empty xpath expression"));
            }
            json!({"type": "xpath", "value": v})
        }
        Some("innerText") => {
            let mt = match opt_str(loc, "matchType")? {
                None | Some("full") => "full",
                Some("partial") => "partial",
                Some(o) => return Err(bad_arg(format!("invalid matchType: {o}"))),
            };
            let ic = opt_bool(loc, "ignoreCase")?.unwrap_or(false);
            let md = opt_u64(loc, "maxDepth")?;
            let v = lv()?;
            if v.is_empty() {
                return Err(BidiError::invalid_selector(
                    "innerText value must not be empty",
                ));
            }
            json!({"type": "innerText", "value": v, "ignoreCase": ic, "matchType": mt, "maxDepth": md})
        }
        Some("context") => {
            let vv = opt_obj(loc, "value")?.ok_or_else(|| bad_arg("context locator value"))?;
            let c = req_str_any(vv, "context")?;
            context_locator_target = Some(c.to_string());
            json!({"type": "context", "context": c})
        }
        Some("accessibility") => {
            let vv = opt_obj(loc, "value")?.ok_or_else(|| bad_arg("accessibility value"))?;
            let (name, role) = (opt_str(vv, "name")?, opt_str(vv, "role")?);
            if name.is_none() && role.is_none() {
                return Err(BidiError::invalid_selector(
                    "accessibility locator requires name or role",
                ));
            }
            json!({"type": "accessibility", "name": name, "role": role})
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

    if let Some(ref target_c) = context_locator_target {
        let needs_sync = {
            let g = hub.lock().await;
            g.sessions.get(sid).is_some_and(|s| {
                !s.extras.child_frames.contains_key(target_c) && !s.contexts.contains_key(target_c)
            })
        };
        if needs_sync {
            let _ =
                sync_child_frames(hub, sid, &ctx.top_context_id, &ctx.engine_session, false).await;
        }
        let g = hub.lock().await;
        let s = g.sessions.get(sid).ok_or_else(no_sess)?;
        if let Some(cf) = s.extras.child_frames.get(target_c) {
            if cf.parent_context_id != ctx.context_id {
                return Err(bad_arg(
                    "context locator target must be a direct child of context",
                ));
            }
        } else if s.contexts.contains_key(target_c) {
            return Err(bad_arg(
                "context locator target must be a child browsing context",
            ));
        } else {
            return Err(no_frame(target_c));
        }
    }

    let cfg = js_json(&json!({
        "locator": loc_spec, "maxNodeCount": max_count, "startNodes": start_ids,
        "frameId": ctx.frame_id,
        "serOpts": {
            "maxDepth": mo, "maxDomDepth": md, "includeShadowTree": sh,
            "ownership": "none", "contextId": ctx.context_id, "topContextId": ctx.top_context_id,
        }
    }));
    let js = format!("(function(){{{BIDI_SERIALIZE_HELPER_JS}var cfg={cfg};{LOCATE_JS}}})()");
    let val = eval_priv(
        hub,
        sid,
        &ctx.top_context_id,
        &ctx.engine_session,
        js,
        10_000,
    )
    .await?;
    if let Some(err) = val.get("__err").and_then(Value::as_str) {
        let msg = val.get("__msg").and_then(Value::as_str).unwrap_or(err);
        return Err(match err {
            "no_such_node" => BidiError::no_such_node(msg),
            "no_such_frame" => BidiError::no_such_frame(msg),
            "invalid_selector" => BidiError::invalid_selector(msg),
            "invalid_argument" => BidiError::invalid_argument(msg),
            _ => BidiError::unknown_error(msg),
        });
    }
    Ok(json!({ "nodes": val.get("nodes").cloned().unwrap_or_else(|| Value::Array(Vec::new())) }))
}
