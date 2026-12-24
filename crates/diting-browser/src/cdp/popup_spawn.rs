//! CDP popup target spawning, navigation, teardown, and FIFO postMessage
//! delivery split out of [`super::popup`].

use serde_json::json;

use super::{info_of, new_id, Out, PageSlot, SharedHub};
use crate::session::{send_command, SessionCommand, SESSIONS};

const MAX_PAGES_PER_OWNER: usize = 64;

#[allow(clippy::too_many_arguments)] // popup spawn carries opener/navigation/POST metadata from CDP event
pub(super) async fn open_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
    noopener: bool,
    background: bool,
    opener_origin: String,
    session_snapshot: Vec<(String, String)>,
    window_expandos: Vec<(String, String)>,
    post_method: Option<String>,
    post_body: Option<String>,
    initiator_url: Option<String>,
) {
    let Some((
        _slot_guard,
        owner,
        context,
        base_ctx,
        context_jar,
        context_cache,
        context_origin_ctx,
        context_proxy,
        context_proxy_bypass,
        inherit_ignore_cert,
    )) = ({
        let mut guard = hub.lock().await;
        let hub_ignore_cert = guard.ignore_cert_errors;
        let info = guard
            .pages
            .get(&opener_target_id)
            .map(|p| (p.owner, p.context.clone(), p.ignore_cert_errors));
        info.and_then(|(owner, ctx, opener_ignore_cert)| {
            let slot_guard = guard.reserve_owner_page_slot(
                owner,
                MAX_PAGES_PER_OWNER,
                super::target::MAX_CDP_PAGES,
            )?;
            let b = guard.next_page_ctx_base + 1;
            guard.next_page_ctx_base += 1000;
            let (jar, cache, origin_ctx, proxy) = guard
                .contexts
                .ensure_resources(&ctx, ctx == super::CONTEXT_ID);
            let proxy_bypass = guard.contexts.proxy_bypass_list(&ctx);
            Some((
                slot_guard,
                owner,
                ctx,
                b,
                Some(jar),
                cache,
                origin_ctx,
                proxy,
                proxy_bypass,
                hub_ignore_cert || opener_ignore_cert,
            ))
        })
    })
    else {
        return;
    };

    let storage_partition = if context == super::CONTEXT_ID {
        format!("cdp:{owner}:{context}")
    } else {
        format!("cdp:ctx:{context}")
    };
    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some("about:blank"),
            context_jar,
            Some(context_cache),
            Some(context_origin_ctx),
            Some(storage_partition),
            context_proxy,
            context_proxy_bypass,
        )
    };
    let mut engine_guard = super::hub::EngineSessionDropGuard::new(engine.clone());
    if send_command(&engine, |reply| SessionCommand::InitialNavigation { reply })
        .await
        .is_err()
    {
        crate::session::close_session_and_wait(&engine).await;
        return;
    }
    super::target::install_default_init_scripts(&engine, true).await;
    if inherit_ignore_cert {
        let _ = super::emulation::page_run(
            &engine,
            "Security.setIgnoreCertificateErrors",
            &json!({ "ignore": true }),
        )
        .await;
    }
    if !noopener {
        let opener_orig_lit =
            serde_json::to_string(&opener_origin).unwrap_or_else(|_| "\"\"".into());
        let opener_ss_lit =
            serde_json::to_string(&session_snapshot).unwrap_or_else(|_| "[]".into());
        // Native `window.opener` implementation lives in `diting_webidl::webidl::core::popup_opener`.
        let opener_src = format!(
            "globalThis.__diting_cdp && typeof globalThis.__diting_cdp.installPopupOpener === 'function' && globalThis.__diting_cdp.installPopupOpener({opener_orig_lit}, {opener_ss_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_popup_opener".to_string(),
                source: opener_src,
                run_immediately: true,
            },
            reply,
        })
        .await;
    }
    if !noopener && !opener_origin.is_empty() && !session_snapshot.is_empty() {
        let orig_lit = serde_json::to_string(&opener_origin).unwrap_or_else(|_| "\"\"".into());
        let entries_lit = serde_json::to_string(&session_snapshot).unwrap_or_else(|_| "[]".into());
        let seed_src = format!(
            "globalThis.__diting_cdp && typeof globalThis.__diting_cdp.seedPopupSessionStorage === 'function' && globalThis.__diting_cdp.seedPopupSessionStorage({orig_lit}, {entries_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_popup_session_seed".to_string(),
                source: seed_src,
                run_immediately: false,
            },
            reply,
        })
        .await;
    }

    if !noopener && !opener_origin.is_empty() && !window_expandos.is_empty() {
        let orig_lit = serde_json::to_string(&opener_origin).unwrap_or_else(|_| "\"\"".into());
        let entries_lit = serde_json::to_string(&window_expandos).unwrap_or_else(|_| "[]".into());
        let exp_src = format!(
            "globalThis.__diting_cdp && typeof globalThis.__diting_cdp.seedPopupWindowExpandos === 'function' && globalThis.__diting_cdp.seedPopupWindowExpandos({orig_lit}, {entries_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_popup_expandos_seed".to_string(),
                source: exp_src,
                run_immediately: false,
            },
            reply,
        })
        .await;
    }

    let want_nav = !url.is_empty() && url != "about:blank";
    let child_target_id = new_id();
    let mut page = PageSlot::new(
        owner,
        child_target_id.clone(),
        engine.clone(),
        context,
        "about:blank".to_string(),
        String::new(),
        base_ctx,
    );
    page.opener_id = Some(opener_target_id.clone());
    page.opener_frame_id = Some(opener_target_id.clone());
    page.can_access_opener = !noopener;
    page.popup_id = (!popup_id.is_empty()).then_some(popup_id.clone());
    page.ignore_cert_errors = inherit_ignore_cert;
    page.push_tx = super::push::follow(hub.clone(), child_target_id.clone(), &engine).await;

    let mut out = Out::default();
    let defer_for_debugger;
    let mut prev_active_engine: Option<String> = None;
    let win_sync: Option<(i64, i64)>;
    {
        let mut guard = hub.lock().await;
        if (owner != 0 && !guard.clients.contains_key(&owner))
            || (page.context != super::CONTEXT_ID
                && !guard.contexts.contains_non_default(&page.context))
            || !guard.pages.contains_key(&opener_target_id)
        {
            drop(guard);
            if let Some(dead) = engine_guard.disarm() {
                crate::session::close_session_and_wait(&dead).await;
            }
            return;
        }
        let _ = engine_guard.disarm();
        let auto_clients: Vec<(u64, bool, bool)> = guard
            .clients
            .iter()
            .filter(|(_, slot)| slot.auto_attach)
            .map(|(cid, slot)| (*cid, slot.auto_attach_tabs, slot.wait_debugger))
            .collect();
        defer_for_debugger = want_nav && auto_clients.iter().any(|(_, _, w)| *w);
        if defer_for_debugger {
            page.pending_popup_url = Some(super::hub::PendingPopupNav {
                url: url.clone(),
                method: post_method.clone(),
                body: post_body.clone(),
                initiator_url: initiator_url.clone(),
            });
        }
        let (_, win_bounds, sync_win_vp) = guard.windows.bind_target(
            &child_target_id,
            &page.context,
            false,
            super::window::WindowInit::default(),
        );
        win_sync = sync_win_vp.then_some((win_bounds.width, win_bounds.height));
        let info = info_of(&guard, &page);
        guard.pages.insert(child_target_id.clone(), page);
        if !background {
            if let Some(prev_id) = guard.active_target.replace(child_target_id.clone()) {
                guard.activation_order.retain(|id| id != &child_target_id);
                guard.activation_order.push(child_target_id.clone());
                if prev_id != child_target_id {
                    prev_active_engine =
                        guard.pages.get(&prev_id).map(|p| p.engine_session.clone());
                    let sc: Vec<(u64, Option<String>)> = guard
                        .sessions
                        .values()
                        .filter(|s| s.on(&prev_id) && s.screencast_on)
                        .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                        .collect();
                    for to in sc {
                        super::deliver(
                            &guard,
                            &mut out,
                            0,
                            to,
                            "Page.screencastVisibilityChanged",
                            json!({ "visible": false }),
                        );
                    }
                }
            }
        }
        if !popup_id.is_empty() {
            guard.popup_targets.insert(
                (opener_target_id.clone(), popup_id),
                child_target_id.clone(),
            );
        }
        for to in guard.discover_targets() {
            super::deliver(
                &guard,
                &mut out,
                0,
                to,
                "Target.targetCreated",
                json!({ "targetInfo": info }),
            );
        }
        for (ac, wants_tabs, waiting) in auto_clients {
            if wants_tabs {
                let _ = super::inspector_extra::attach_tab(
                    &mut guard,
                    &child_target_id,
                    ac,
                    None,
                    true,
                    waiting,
                    &mut out,
                );
            } else {
                let _ =
                    guard.attach_page_from(&child_target_id, 0, ac, None, true, waiting, &mut out);
            }
        }
    }
    super::hub::drain_spill(out.spill);
    if let Some((w, h)) = win_sync {
        super::window::sync_engine_viewport(&engine, w, h).await;
    }
    if background {
        super::inspector_extra::set_page_visibility(&engine, false).await;
    } else if let Some(prev_eng) = prev_active_engine {
        super::inspector_extra::set_page_visibility(&prev_eng, false).await;
    }
    super::trace::maybe_start_page_profiler(&hub, &child_target_id).await;
    if want_nav && !defer_for_debugger {
        super::navigation::navigate_target_bg_opts(
            hub,
            child_target_id,
            url,
            post_method,
            post_body,
            initiator_url,
        )
        .await;
        if background {
            super::inspector_extra::set_page_visibility(&engine, false).await;
        }
    }
}

async fn wait_popup_target(hub: &SharedHub, opener_id: &str, popup_id: &str) -> Option<String> {
    for _ in 0..200 {
        if let Some(tid) = hub
            .lock()
            .await
            .popup_targets
            .get(&(opener_id.to_string(), popup_id.to_string()))
            .cloned()
        {
            return Some(tid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    None
}

pub(super) async fn navigate_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
    initiator_url: Option<String>,
) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        super::navigation::navigate_target_bg_opts(hub, child_tid, url, None, None, initiator_url)
            .await;
    }
}

pub(super) async fn close_popup_target(hub: SharedHub, opener_target_id: String, popup_id: String) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        let child_eng = hub
            .lock()
            .await
            .pages
            .get(&child_tid)
            .map(|p| p.engine_session.clone());
        if let Some(eng) = child_eng {
            let _ = send_command(&eng, |reply| SessionCommand::Eval {
                script: "if (typeof globalThis.__ditingDispatchPageUnload === 'function') globalThis.__ditingDispatchPageUnload();".to_string(),
                timeout_ms: Some(3000),
                reply,
            })
            .await;
        }
        let _ = super::target::close_http_target(hub, &child_tid).await;
    }
}

pub(super) type PostMsgFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

pub(super) fn enqueue_postmsg_fifo(key: String, mut fut: PostMsgFuture) {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    static QUEUES: LazyLock<Mutex<HashMap<String, UnboundedSender<PostMsgFuture>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    let mut map = QUEUES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tx) = map.get(&key) {
        match tx.send(fut) {
            Ok(()) => return,
            Err(e) => fut = e.0,
        }
    }
    let (tx, mut rx) = unbounded_channel::<PostMsgFuture>();
    let _ = tx.send(fut);
    let key_drop = key.clone();
    map.insert(key, tx);
    drop(map);
    tokio::spawn(async move {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv()).await {
                Ok(Some(f)) => f.await,
                _ => {
                    let mut m = QUEUES
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if rx.is_empty() {
                        m.remove(&key_drop);
                        break;
                    }
                }
            }
        }
    });
}

pub(super) async fn deliver_popup_postmessage(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    payload: String,
    sender_origin: String,
    target_origin: String,
    wire_token: u64,
) {
    let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await else {
        return;
    };
    let child_eng = hub
        .lock()
        .await
        .pages
        .get(&child_tid)
        .map(|p| p.engine_session.clone());
    let Some(child_eng) = child_eng else {
        return;
    };
    let js = super::popup_wire::build_deliver_popup_msg_js(
        &payload,
        &sender_origin,
        &target_origin,
        true,
        &popup_id,
        wire_token,
    );
    let _ = send_command(&child_eng, |reply| SessionCommand::Eval {
        script: js,
        timeout_ms: Some(3000),
        reply,
    })
    .await;
}
