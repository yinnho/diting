//! Events a page raises on its own — a `setTimeout` that logs between two
//! commands. A command's reply carries the console calls it made; these
//! are the ones nothing answered, pushed from the session thread as it
//! drains them ([`SessionEvent`]) and written to every socket that asked
//! for them.

use serde_json::json;
use tokio::sync::mpsc;

use crate::session::{SessionCommand, SessionEvent, send_command};

use super::network_events::network_frames;
use super::{Out, SharedHub, page_side, runtime, target};

/// Follow `engine`'s events and write them as CDP events for the page
/// `target`. Best effort: a session that cannot be subscribed to simply
/// pushes nothing, and the task ends with the session.
pub(super) async fn follow(
    hub: SharedHub,
    target: String,
    engine: &str,
) -> Option<mpsc::Sender<SessionEvent>> {
    let (sink, mut events) = mpsc::channel(2048);
    if send_command(engine, |reply| SessionCommand::Subscribe {
        sink: sink.clone(),
        reply,
    })
    .await
    .is_err()
    {
        return None;
    }
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            // Answer `flush_push_barrier` immediately before waiting on any
            // in-flight navigation commit so barriers never stall behind a
            // slow navigation.
            if let SessionEvent::Barrier(slot) = event {
                if let Ok(mut g) = slot.lock()
                    && let Some(tx) = g.take()
                {
                    let _ = tx.send(());
                }
                continue;
            }
            // Wait until any in-flight navigation has updated `PageSlot`
            // (`loader`, `parser_tail_loader`, `deferred_load_loader`) and
            // flushed its commit events (`Page.frameNavigated`, etc.) to
            // client outboxes before processing push events.
            let nav_rx = {
                let guard = hub.lock().await;
                guard
                    .pages
                    .get(&target)
                    .map(|p| p.nav_commit_in_flight.subscribe())
            };
            if let Some(mut rx) = nav_rx {
                let _ = rx.wait_for(|&n| n == 0).await;
            }
            let event = match event {
                SessionEvent::ParserTailSettled {
                    title,
                    has_inflight_iframes,
                    has_pending_parser_media,
                } => {
                    parser_tail_settled(
                        &hub,
                        &target,
                        title,
                        has_inflight_iframes,
                        has_pending_parser_media,
                    )
                    .await;
                    continue;
                }
                other => other,
            };
            let mut out = Out::default();
            let mut write_nav_engine: Option<String> = None;
            let mut deferred_spill = Vec::new();
            {
                let mut hub_guard = hub.lock().await;
                // The page may not be filed yet, or be gone: no sockets
                // to tell either way.
                if !hub_guard.pages.contains_key(&target) {
                    continue;
                }
                // No socket has the id 0, so every frame goes to an outbox.
                match event {
                    SessionEvent::Navigated(nav) => {
                        // The same order a `Page.navigate` answers in: the
                        // new loader first, then the requests it carried,
                        // then the navigation.
                        let committed_new_doc = nav.landed.is_some() || nav.error_doc.is_some();
                        if let Some(page) = hub_guard.pages.get_mut(&target) {
                            let pfx = page.target_id[..page.target_id.len().min(8)].to_string();
                            let pre_announced_next_loader = page
                                .announced
                                .contains(&format!("{pfx}-ldr{}", page.loader + 1));
                            if committed_new_doc || pre_announced_next_loader {
                                page.loader += 1;
                            }
                            if committed_new_doc {
                                page.deferred_load_loader = None;
                                page.parser_tail_loader = None;
                            }
                            if let Some((url, title)) = &nav.landed {
                                page.url = url.clone();
                                page.unreachable_url = None;
                                page.title = title.clone();
                                super::remember_doc_rows(page, &nav.rows);
                                target::renew_worlds(page);
                                page.v8_inspector = None;
                            } else if let Some((unreachable, err_text)) = &nav.error_doc {
                                page.url = "chrome-error://chromewebdata/".to_string();
                                page.unreachable_url = Some(unreachable.clone());
                                page.title = format!("Error: {err_text}");
                                super::remember_doc_rows(page, &nav.rows);
                                target::renew_worlds(page);
                                page.v8_inspector = None;
                            } else if pre_announced_next_loader
                                && let Some(doc_row) = nav
                                    .rows
                                    .iter()
                                    .rev()
                                    .find(|r| r.resource_type == "Document")
                            {
                                let loader = super::loader_of(page);
                                page.doc_rows.insert(loader, doc_row.request_id.clone());
                            }
                        }
                        if committed_new_doc {
                            for slot in hub_guard.sessions.values_mut() {
                                if slot.on(&target) {
                                    slot.dom_doc_published = false;
                                    slot.dom_gen += 1;
                                    slot.dom_breakpoints.clear();
                                }
                            }
                        }
                        let page = &hub_guard.pages[&target];
                        // A history step is served from where the browser kept
                        // the document (`histjump-probe.cjs`): nothing is requested.
                        if !nav.history {
                            network_frames(&hub_guard, 0, page, &nav.rows, &mut out);
                        }
                        if nav.landed.is_some() {
                            target::nav_events(&hub_guard, page, 0, &mut out);
                        } else if nav.error_doc.is_some() {
                            super::navigation::error_doc_events(&hub_guard, page, 0, &mut out);
                        }
                    }
                    SessionEvent::SameDocument { url, kind } => {
                        if let Some(page) = hub_guard.pages.get_mut(&target) {
                            page.url = url.clone();
                        }
                        target::same_document_events(
                            &hub_guard,
                            &hub_guard.pages[&target],
                            0,
                            &url,
                            kind,
                            &mut out,
                        );
                    }
                    SessionEvent::WriteNav => {
                        write_nav_engine = hub_guard
                            .pages
                            .get(&target)
                            .map(|p| p.engine_session.clone());
                        let side = json!({ "console": [], "writeNav": true });
                        page_side::page_side_frames(&mut hub_guard, 0, &target, &side, &mut out);
                    }
                    SessionEvent::Console { level, text, url } => {
                        let Some(kind) = runtime::console_type(&level) else {
                            continue;
                        };
                        let side = json!({
                            "console": [{ "type": kind, "text": text, "url": url }],
                            "writeNav": false,
                        });
                        page_side::page_side_frames(&mut hub_guard, 0, &target, &side, &mut out);
                    }
                    SessionEvent::Network(row) => {
                        if matches!(
                            row.failure,
                            Some(diting::diting_net::NetFailure::UnsafePort)
                        ) && !hub_guard.pages[&target].announced.contains(&row.request_id)
                        {
                            let fetch_tx = hub_guard.pages[&target]
                                .fetch
                                .as_ref()
                                .map(|f| f.tx.clone());
                            if let Some(tx) = fetch_tx {
                                let req_id = row.request_id.clone();
                                let req_url = row.url.clone();
                                let req_method = row.method.clone();
                                let req_headers = row.headers.clone();
                                let req_type = row.resource_type.clone();
                                drop(hub_guard);
                                let (res_tx, res_rx) = tokio::sync::oneshot::channel();
                                let req = diting::diting_js::ops::InterceptedRequest {
                                    url: req_url,
                                    method: req_method,
                                    headers: req_headers,
                                    post_data: None,
                                    resource_type: req_type,
                                    request_id: req_id,
                                    initial_url: None,
                                    redirect_hops: Vec::new(),
                                    response_status: None,
                                    response_headers: None,
                                    response_body: None,
                                    resolver: res_tx,
                                };
                                if tx.try_send(req).is_ok() {
                                    let _ = tokio::time::timeout(
                                        std::time::Duration::from_secs(5),
                                        res_rx,
                                    )
                                    .await;
                                }
                                hub_guard = hub.lock().await;
                                if let Some(page) = hub_guard.pages.get(&target) {
                                    network_frames(&hub_guard, 0, page, &[*row], &mut out);
                                }
                            } else {
                                network_frames(
                                    &hub_guard,
                                    0,
                                    &hub_guard.pages[&target],
                                    &[*row],
                                    &mut out,
                                );
                            }
                        } else {
                            network_frames(
                                &hub_guard,
                                0,
                                &hub_guard.pages[&target],
                                &[*row],
                                &mut out,
                            );
                        }
                    }
                    SessionEvent::Download(dl) => {
                        super::download::on_download(
                            &mut hub_guard,
                            hub.clone(),
                            &target,
                            *dl,
                            &mut out,
                        );
                    }
                    SessionEvent::FileChooserOpened {
                        mode,
                        backend_node_id,
                    } => {
                        if hub_guard
                            .pages
                            .get(&target)
                            .is_some_and(|p| p.intercept_file_chooser)
                        {
                            super::to_sessions(
                                &hub_guard,
                                &mut out,
                                0,
                                &target,
                                |slot| slot.page_on,
                                "Page.fileChooserOpened",
                                || {
                                    let mut payload = json!({
                                        "frameId": target,
                                        "mode": mode,
                                    });
                                    if backend_node_id > 0 {
                                        payload["backendNodeId"] = json!(backend_node_id);
                                    }
                                    payload
                                },
                            );
                        }
                    }
                    SessionEvent::ParserTailSettled { .. } => {}
                    SessionEvent::ParserMediaSettled => {
                        super::navigation::emit_deferred_load(&mut hub_guard, &target, 0, &mut out);
                    }
                    SessionEvent::Barrier(_) => {}
                }
                if write_nav_engine.is_some() {
                    deferred_spill = out.spill;
                } else {
                    super::hub::drain_spill(out.spill);
                }
            }
            if let Some(eng) = write_nav_engine {
                super::reset_dom_registry_on_write_nav(&eng).await;
                super::hub::drain_spill(deferred_spill);
            }
        }
    });
    Some(sink)
}

/// Frontend DOM nodes the parser tail brought in, told as the mutation
/// observer would have told them had the tail been parsed into the document.
const PARSER_TAIL_PUBLISH_JS: &str = "(function(){\
    var dom = globalThis.__diting_cdp && globalThis.__diting_cdp.dom;\
    if (!dom || !dom.reg || !dom.reg.processRecords || !dom.reg.frontIds) return 0;\
    var n = 0;\
    var parents = [document.documentElement, document.head];\
    for (var pi = 0; pi < parents.length; pi++) {\
        var p = parents[pi];\
        if (!p) continue;\
        var kids = Array.prototype.slice.call(p.childNodes);\
        for (var i = 0; i < kids.length; i++) {\
            var c = kids[i];\
            if (dom.reg.frontIds.get(c)) continue;\
            if (c.nodeType === 3 && dom.isWhitespaceText && dom.isWhitespaceText(c)) continue;\
            dom.reg.processRecords([{ type: 'childList', target: p, addedNodes: [c], removedNodes: [] }]);\
            n++;\
        }\
    }\
    return n;\
})()";

/// A navigation answered at commit has its parser tail in and its scripts
/// run: tell the frontend about the grafted nodes, drop the node ids it was
/// handed for the partial document, and fire DOMContentLoaded (then `load`
/// once nothing is still loading) — in that order.
async fn parser_tail_settled(
    hub: &SharedHub,
    target: &str,
    title: String,
    has_inflight_iframes: bool,
    has_pending_parser_media: bool,
) {
    let (engine, any_dom_on, expected_loader) = {
        let guard = hub.lock().await;
        match guard.pages.get(target) {
            Some(page) if page.parser_tail_loader == Some(page.loader) => {
                let dom_on = guard
                    .sessions
                    .values()
                    .any(|slot| slot.on(target) && slot.dom_on);
                (page.engine_session.clone(), dom_on, page.loader)
            }
            _ => return,
        }
    };
    // Only pay the V8 round-trips to sync the CDP DOM frontend registry when
    // at least one attached session actually has `DOM.enable` on — otherwise
    // an unbudgeted eval behind busy page timers stalls `DOMContentLoaded`
    // indefinitely for clients waiting only on `Page` lifecycle events.
    let calls = if any_dom_on {
        let calls = match send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
            script: PARSER_TAIL_PUBLISH_JS.to_string(),
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(1_500),
            reply,
        })
        .await
        {
            Ok((_, _, calls, _)) => calls,
            Err(_) => Vec::new(),
        };
        super::reset_dom_registry_on_write_nav(&engine).await;
        calls
    } else {
        Vec::new()
    };
    let mut out = Out::default();
    {
        let mut guard = hub.lock().await;
        let Some(page) = guard.pages.get_mut(target) else {
            return;
        };
        if page.loader != expected_loader || page.parser_tail_loader != Some(expected_loader) {
            return;
        }
        page.parser_tail_loader = None;
        page.title = title;
        let load_now = !has_inflight_iframes && !has_pending_parser_media;
        if let Some(side) = runtime::side_value(calls, false, &json!({})) {
            page_side::page_side_frames(&mut guard, 0, target, &side, &mut out);
        }
        for slot in guard.sessions.values_mut() {
            if slot.on(target) {
                slot.dom_doc_published = false;
                slot.dom_gen += 1;
                slot.dom_breakpoints.clear();
            }
        }
        super::to_sessions(
            &guard,
            &mut out,
            0,
            target,
            |slot| slot.dom_on,
            "DOM.documentUpdated",
            || json!({}),
        );
        if let Some(page) = guard.pages.get(target) {
            super::navigation::nav_dcl_events(&guard, page, 0, &mut out);
        }
        if load_now {
            super::navigation::emit_deferred_load(&mut guard, target, 0, &mut out);
        }
        super::hub::drain_spill(out.spill);
    }
}
