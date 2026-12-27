//! Joint session history tracking and `browsingContext.traverseHistory` handler
//! supporting both top-level documents/fragments and child `<iframe>` navigations.
//!
//! Lock discipline: `BidiHub` is NEVER held across `.await`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::session::{SessionCommand, send_command};

use super::super::browsing_context_frames::sync_child_frames;
use super::super::envelope::BidiError;
use super::super::hub::{BidiHub, BidiSession, JointHistoryStep, resolve_context};
use super::{
    MAX_SAFE_INT, MIN_SAFE_INT, NavGuard, NavLanded, Res, bad_arg, eval_quick, finish_nav, js_json,
    req_str_any,
};

fn collect_top_frame_urls(session: &BidiSession, top_cid: &str) -> BTreeMap<String, String> {
    session
        .extras
        .child_frames
        .values()
        .filter(|cf| cf.top_context_id == top_cid)
        .map(|cf| (cf.frame_id.clone(), cf.url.clone()))
        .collect()
}

fn same_base_url(a: &str, b: &str) -> bool {
    let ba = a.split('#').next().unwrap_or(a);
    let bb = b.split('#').next().unwrap_or(b);
    !ba.is_empty() && !ba.eq_ignore_ascii_case("about:blank") && ba == bb
}

/// Reconcile a context's `joint_history` with the engine's top-level
/// `NavigationHistory` (`entries`, `cur`). Preserves intermediate child-frame
/// joint steps whenever the engine's top-level history still aligns with them.
pub(crate) fn sync_joint_history_with_engine(
    slot: &mut super::super::hub::BidiContextSlot,
    entries: &[String],
    cur: usize,
    live_frames: &BTreeMap<String, String>,
) {
    if entries.is_empty() {
        return;
    }
    let meta = &mut slot.meta;
    let aligned = !meta.joint_history.is_empty()
        && meta.joint_history_idx < meta.joint_history.len()
        && meta.joint_history.iter().all(|st| {
            entries
                .get(st.top_hist_idx)
                .is_some_and(|u| u == &st.top_url)
        });
    if !aligned {
        meta.joint_history.clear();
        let mut epoch = meta.top_doc_epoch.max(1);
        for (i, u) in entries.iter().enumerate() {
            if i > 0 && !same_base_url(&entries[i - 1], u) {
                epoch = epoch.wrapping_add(1);
            }
            let frame_urls = if i == cur {
                live_frames.clone()
            } else {
                BTreeMap::new()
            };
            meta.joint_history.push(JointHistoryStep {
                top_url: u.clone(),
                top_doc_epoch: epoch,
                top_hist_idx: i,
                frame_urls,
            });
        }
        meta.top_doc_epoch = epoch;
        meta.joint_history_idx = cur.min(meta.joint_history.len().saturating_sub(1));
        return;
    }

    let cur_top_idx = meta.joint_history[meta.joint_history_idx].top_hist_idx;
    if cur > cur_top_idx {
        // Engine advanced top-level history (e.g. JS `history.pushState` or
        // `location.hash` / `location.href`) past our recorded cursor.
        meta.joint_history.truncate(meta.joint_history_idx + 1);
        for (i, u) in entries
            .iter()
            .enumerate()
            .take(cur + 1)
            .skip(cur_top_idx + 1)
        {
            let prev = meta.joint_history.last().cloned();
            let same_doc = prev.as_ref().is_some_and(|p| same_base_url(&p.top_url, u));
            if !same_doc {
                meta.top_doc_epoch = meta.top_doc_epoch.wrapping_add(1);
            }
            let frame_urls = if same_doc {
                prev.map(|p| p.frame_urls).unwrap_or_default()
            } else if i == cur {
                live_frames.clone()
            } else {
                BTreeMap::new()
            };
            meta.joint_history.push(JointHistoryStep {
                top_url: u.clone(),
                top_doc_epoch: meta.top_doc_epoch,
                top_hist_idx: i,
                frame_urls,
            });
        }
        meta.joint_history_idx = meta.joint_history.len().saturating_sub(1);
    } else if cur < cur_top_idx
        && let Some(pos) = meta
            .joint_history
            .iter()
            .rposition(|st| st.top_hist_idx == cur)
    {
        meta.joint_history_idx = pos;
    }
    let max_recorded = meta
        .joint_history
        .iter()
        .map(|s| s.top_hist_idx)
        .max()
        .unwrap_or(0);
    if entries.len() > max_recorded + 1 {
        let mut epoch = meta.top_doc_epoch.max(1);
        for (i, u) in entries.iter().enumerate().skip(max_recorded + 1) {
            if i > 0 && !same_base_url(&entries[i - 1], u) {
                epoch = epoch.wrapping_add(1);
            }
            meta.joint_history.push(JointHistoryStep {
                top_url: u.clone(),
                top_doc_epoch: epoch,
                top_hist_idx: i,
                frame_urls: BTreeMap::new(),
            });
        }
        meta.top_doc_epoch = epoch;
    }
    // Backfill any newly settled initial child frames on the active step.
    if let Some(step) = meta.joint_history.get_mut(meta.joint_history_idx) {
        for (fid, url) in live_frames {
            step.frame_urls
                .entry(fid.clone())
                .or_insert_with(|| url.clone());
        }
    }
}

/// Record a top-level navigation (cross-document or same-document fragment) in
/// `joint_history`, reading the engine's authoritative `NavigationHistory`.
pub(crate) async fn record_top_nav_step(
    hub: &BidiHub,
    sid: &str,
    top_cid: &str,
    eng: &str,
    same_doc: bool,
) {
    let Ok((entries, cur)) =
        send_command(eng, |reply| SessionCommand::NavigationHistory { reply }).await
    else {
        return;
    };
    let mut g = hub.lock().await;
    let Some(session) = g.sessions.get_mut(sid) else {
        return;
    };
    let live_frames = collect_top_frame_urls(session, top_cid);
    let Some(slot) = session.contexts.get_mut(top_cid) else {
        return;
    };
    let top_url = entries
        .get(cur)
        .cloned()
        .unwrap_or_else(|| slot.url.clone());
    if slot.meta.joint_history.is_empty() {
        sync_joint_history_with_engine(slot, &entries, cur, &live_frames);
        return;
    }
    let idx = slot
        .meta
        .joint_history_idx
        .min(slot.meta.joint_history.len().saturating_sub(1));
    let cur_top_idx = slot.meta.joint_history[idx].top_hist_idx;
    let same_url = slot.meta.joint_history[idx].top_url == top_url;
    if cur == cur_top_idx && (!same_doc || same_url) {
        // Replaced current entry (reload, same-URL replace, or initial about:blank replace).
        if !same_doc {
            slot.meta.top_doc_epoch = slot.meta.top_doc_epoch.wrapping_add(1);
            slot.meta.joint_history.truncate(idx + 1);
            slot.meta.joint_history[idx] = JointHistoryStep {
                top_url,
                top_doc_epoch: slot.meta.top_doc_epoch,
                top_hist_idx: cur,
                frame_urls: live_frames,
            };
        } else {
            slot.meta.joint_history[idx].top_url = top_url;
            for (fid, u) in live_frames {
                slot.meta.joint_history[idx].frame_urls.insert(fid, u);
            }
        }
        return;
    }
    slot.meta.joint_history.truncate(idx + 1);
    let frames = if same_doc {
        let mut inherited = slot.meta.joint_history[idx].frame_urls.clone();
        for (fid, u) in live_frames {
            inherited.entry(fid).or_insert(u);
        }
        inherited
    } else {
        slot.meta.top_doc_epoch = slot.meta.top_doc_epoch.wrapping_add(1);
        live_frames
    };
    slot.meta.joint_history.push(JointHistoryStep {
        top_url,
        top_doc_epoch: slot.meta.top_doc_epoch,
        top_hist_idx: cur,
        frame_urls: frames,
    });
    slot.meta.joint_history_idx = slot.meta.joint_history.len().saturating_sub(1);
}

/// Record a child `<iframe>` navigation or fragment change in its top-level
/// context's `joint_history`. First navigation away from an initial `about:blank`
/// iframe replaces in-place (HTML §7.4.2.2) instead of pushing a new history entry.
pub(crate) fn record_child_nav_locked(
    session: &mut BidiSession,
    top_cid: &str,
    fid: &str,
    prev_url: &str,
    new_url: &str,
    is_reload: bool,
) {
    if new_url.is_empty() {
        return;
    }
    let live_frames = collect_top_frame_urls(session, top_cid);
    let Some(slot) = session.contexts.get_mut(top_cid) else {
        return;
    };
    if slot.meta.joint_history.is_empty() {
        slot.meta.top_doc_epoch = slot.meta.top_doc_epoch.max(1);
        let mut init_frames = live_frames;
        if !prev_url.is_empty() {
            init_frames.insert(fid.to_string(), prev_url.to_string());
        }
        slot.meta.joint_history.push(JointHistoryStep {
            top_url: slot.url.clone(),
            top_doc_epoch: slot.meta.top_doc_epoch,
            top_hist_idx: 0,
            frame_urls: init_frames,
        });
        slot.meta.joint_history_idx = 0;
    }
    let idx = slot
        .meta
        .joint_history_idx
        .min(slot.meta.joint_history.len().saturating_sub(1));
    let cur_epoch = slot.meta.joint_history[idx].top_doc_epoch;

    // Ensure the active step records the pre-navigation URL of `fid` before pushing.
    let recorded_cur = slot.meta.joint_history[idx].frame_urls.get(fid).cloned();
    if recorded_cur.as_deref() == Some(new_url) {
        return;
    }

    let was_initial_blank = slot.meta.initial_about_blank_frames.remove(fid);
    if was_initial_blank {
        // Navigating away from an initial `about:blank` iframe replaces that
        // entry rather than pushing a new joint history step.
        for step in &mut slot.meta.joint_history {
            if step.top_doc_epoch == cur_epoch
                && step
                    .frame_urls
                    .get(fid)
                    .is_none_or(|u| u.eq_ignore_ascii_case("about:blank"))
            {
                step.frame_urls.insert(fid.to_string(), new_url.to_string());
            }
        }
        return;
    }

    if is_reload || (!prev_url.is_empty() && prev_url == new_url) {
        slot.meta.joint_history[idx]
            .frame_urls
            .insert(fid.to_string(), new_url.to_string());
        return;
    }

    if recorded_cur.is_none() && !prev_url.is_empty() {
        slot.meta.joint_history[idx]
            .frame_urls
            .insert(fid.to_string(), prev_url.to_string());
    }

    slot.meta.joint_history.truncate(idx + 1);
    let mut next = slot.meta.joint_history[idx].clone();
    next.frame_urls.insert(fid.to_string(), new_url.to_string());
    slot.meta.joint_history.push(next);
    slot.meta.joint_history_idx = slot.meta.joint_history.len().saturating_sub(1);
}

/// Update the active joint-history step when a child frame finishes its initial
/// load or settles to a final URL (without pushing a spurious history step).
pub(crate) fn note_child_frame_settled_locked(
    session: &mut BidiSession,
    top_cid: &str,
    fid: &str,
    url: &str,
) {
    if url.is_empty() {
        return;
    }
    let Some(slot) = session.contexts.get_mut(top_cid) else {
        return;
    };
    if let Some(step) = slot.meta.joint_history.get_mut(slot.meta.joint_history_idx) {
        let should_fill = step
            .frame_urls
            .get(fid)
            .is_none_or(|u| u.eq_ignore_ascii_case("about:blank"));
        if should_fill && !slot.meta.initial_about_blank_frames.contains(fid) {
            step.frame_urls.insert(fid.to_string(), url.to_string());
        }
    }
}

/// Restore a child iframe to `target_url` during `browsingContext.traverseHistory`
/// without triggering a new joint history push.
async fn navigate_child_for_traverse(eng: &str, fid: &str, target_url: &str) {
    let fid_lit = js_json(&Value::String(fid.to_string()));
    let url_lit = js_json(&Value::String(target_url.to_string()));
    let script = format!(
        "(function(){{\
            var c=globalThis.__diting_cdp,f=c&&c.findIframeById&&c.findIframeById({fid_lit});\
            if(!f||!f.isConnected)return false;\
            var target={url_lit};\
            var curUrl=function(){{\
                try{{var hc=c.iframeHandles?c.iframeHandles(f,false):null;\
                if(hc&&hc.doc&&hc.doc.URL)return ''+hc.doc.URL;\
                if(hc&&hc.win&&hc.win.location&&hc.win.location.href)return ''+hc.win.location.href;}}catch(_){{}}\
                try{{var d=f.contentDocument;if(d&&d.URL)return ''+d.URL;}}catch(_){{}}\
                try{{var cw=f.contentWindow;if(cw&&cw.location&&cw.location.href)return ''+cw.location.href;}}catch(_){{}}\
                return '';\
            }};\
            if(curUrl()===target)return true;\
            var h=c.iframeHandles?c.iframeHandles(f,true):null,w=(h&&h.win)||f.contentWindow;\
            var startNav=function(){{\
                globalThis.__diting_bidi_child_nav_cmd=true;\
                try{{\
                    if(w&&w.location&&typeof w.location.replace==='function')w.location.replace(target);\
                    else f.src=target;\
                }}catch(_){{try{{f.src=target;}}catch(__){{}}}}\
                finally{{globalThis.__diting_bidi_child_nav_cmd=false;}}\
            }};\
            return new Promise(function(resolve){{\
                var done=false,timer=null,poll=null;\
                var finish=function(){{\
                    if(done)return;done=true;\
                    if(timer)clearTimeout(timer);if(poll)clearInterval(poll);\
                    try{{f.removeEventListener('load',onLoad);f.removeEventListener('error',onLoad);}}catch(_){{}}\
                    resolve(true);\
                }};\
                var onLoad=function(){{setTimeout(finish,0);}};\
                try{{f.addEventListener('load',onLoad,{{once:true}});f.addEventListener('error',onLoad,{{once:true}});}}catch(_){{}}\
                startNav();\
                if(curUrl()===target){{finish();return;}}\
                poll=setInterval(function(){{if(!f.isConnected||curUrl()===target)finish();}},20);\
                timer=setTimeout(finish,4000);\
            }});\
        }})()"
    );
    let _ = send_command(eng, |reply| SessionCommand::EvalRemotePrivileged {
        script,
        await_promise: true,
        return_by_value: true,
        timeout_ms: Some(6_000),
        reply,
    })
    .await;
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

    let plan = {
        let mut g = hub.lock().await;
        let session = g
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        let live_frames = collect_top_frame_urls(session, &ctx.context_id);
        let slot = session
            .contexts
            .get_mut(&ctx.context_id)
            .ok_or_else(|| BidiError::no_such_frame(format!("unknown context: {cid}")))?;
        sync_joint_history_with_engine(slot, &entries, cur, &live_frames);
        let total = slot.meta.joint_history.len();
        let cur_idx = slot.meta.joint_history_idx;
        let target = (cur_idx as i128) + (delta as i128);
        if !(0..total as i128).contains(&target) {
            return Err(BidiError::no_such_history_entry(format!(
                "delta {delta} out of bounds"
            )));
        }
        if delta == 0 {
            return Ok(json!({}));
        }
        let target_idx = target as usize;
        let cur_step = slot.meta.joint_history[cur_idx].clone();
        let target_step = slot.meta.joint_history[target_idx].clone();
        (target_idx, cur_step, target_step, live_frames)
    };
    let (target_idx, cur_step, target_step, live_frames) = plan;

    if target_step.top_doc_epoch == cur_step.top_doc_epoch {
        // Same top-level document: optionally move top-level fragment/history
        // entry, and navigate only the child frames whose target URL differs.
        if target_step.top_hist_idx != cur_step.top_hist_idx
            && target_step.top_hist_idx < entries.len()
        {
            let nav_id = uuid::Uuid::new_v4().to_string();
            let guard = NavGuard::arm(Arc::clone(&ctx.nav_commit_in_flight));
            let cmd = send_command(eng, |reply| SessionCommand::NavigateHistoryCdp {
                index: target_step.top_hist_idx,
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
                        has_pending_parser_media: false,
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
            let _ = finish_nav(
                hub,
                sid,
                &ctx,
                guard,
                (nav_id, target_step.top_url.clone(), true),
                data,
            )
            .await?;
        } else if target_step.top_url != cur_step.top_url {
            let url_lit = js_json(&Value::String(target_step.top_url.clone()));
            let _ = eval_quick(
                eng,
                format!(
                    "(function(){{globalThis.__diting_bidi_frag_cmd=true;try{{history.replaceState(history.state,'',{url_lit});}}finally{{globalThis.__diting_bidi_frag_cmd=false;}}}})()"
                ),
            )
            .await;
        }

        let mut changed_frames: Vec<(String, String)> = Vec::new();
        for (fid, want_url) in &target_step.frame_urls {
            let cur_u = live_frames
                .get(fid)
                .or_else(|| cur_step.frame_urls.get(fid))
                .map(String::as_str)
                .unwrap_or("");
            if cur_u != want_url {
                changed_frames.push((fid.clone(), want_url.clone()));
            }
        }
        for (fid, want_url) in &changed_frames {
            navigate_child_for_traverse(eng, fid, want_url).await;
        }
        {
            let mut g = hub.lock().await;
            if let Some(session) = g.sessions.get_mut(sid) {
                if let Some(slot) = session.contexts.get_mut(&ctx.context_id) {
                    slot.meta.joint_history_idx = target_idx;
                    slot.url = target_step.top_url;
                }
                for (fid, want_url) in changed_frames {
                    if let Some(cf) = session.extras.child_frames.get_mut(&fid) {
                        cf.url = want_url;
                    }
                }
            }
        }
        let _ = sync_child_frames(hub, sid, &ctx.context_id, eng, false).await;
        return Ok(json!({}));
    }

    // Cross-document top-level traversal via engine `NavigateHistoryCdp`.
    let idx = target_step
        .top_hist_idx
        .min(entries.len().saturating_sub(1));
    let url = entries.get(idx).cloned().unwrap_or(target_step.top_url);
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
                has_pending_parser_media: false,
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
    let res = finish_nav(hub, sid, &ctx, guard, (nav_id, url, true), data).await;
    if res.is_ok() {
        let mut g = hub.lock().await;
        if let Some(slot) = g
            .sessions
            .get_mut(sid)
            .and_then(|s| s.contexts.get_mut(&ctx.context_id))
        {
            slot.meta.joint_history_idx = target_idx;
        }
    }
    res
}
