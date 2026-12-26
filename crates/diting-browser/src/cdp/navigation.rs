//! Page navigation, reload, history traversal, and CDP navigation/lifecycle
//! event emission. Split out of `cdp/target.rs`.

use serde_json::{Value, json};

use super::params::{Kind, integer, invalid, kinds, string};
use super::runtime::engine_failure;
use super::target::renew_worlds;
use super::{
    Failure, Hub, Out, PageSlot, SessionSlot, SharedHub, context_of, deliver, frame_of, info_of,
    lifecycle, loader_of, local_of, now_secs, ok, page_of, page_of_mut, session_msg, to_sessions,
};
use crate::session::{SessionCommand, send_command};

/// Cancellation-safe RAII guard tracking an in-flight navigation whose commit
/// state (`loader`, `parser_tail_loader`, `deferred_load_loader`) and commit
/// events (`Page.frameNavigated`, etc.) have not yet been flushed to client
/// outboxes.
struct NavCommitGuard {
    tx: Option<tokio::sync::watch::Sender<usize>>,
}

impl NavCommitGuard {
    fn arm(tx: tokio::sync::watch::Sender<usize>) -> Self {
        tx.send_modify(|n| *n = n.saturating_add(1));
        Self { tx: Some(tx) }
    }

    fn release(&mut self) {
        if let Some(tx) = self.tx.take() {
            tx.send_modify(|n| *n = n.saturating_sub(1));
        }
    }
}

impl Drop for NavCommitGuard {
    fn drop(&mut self) {
        self.release();
    }
}

pub(super) async fn navigate(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // Every field is read before the page is asked to go anywhere.
    let url = string(params, "url")?;
    kinds(
        params,
        &[
            ("referrer", Kind::Text),
            ("transitionType", Kind::Text),
            ("frameId", Kind::Text),
        ],
    )?;
    let referrer = super::params::optional_string(params, "referrer")?
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref r) = referrer
        && (r.len() > 8192 || r.bytes().any(|b| b < 0x20 || b == 0x7f))
    {
        return Err(invalid("Invalid referrer"));
    }
    if crate::server::validate_url_framing(url).is_err() || url::Url::parse(url.trim()).is_err() {
        return Err(Failure::from("Cannot navigate to invalid URL"));
    }
    let (mut out, reply) = load(hub, session, url, referrer.as_deref(), None).await?;
    out.frames.push(ok(id, Some(session), reply));
    Ok(out)
}

/// `Page.reload`. Chrome's reply is empty, whatever came of the reload; the
/// events and the page are the reload's own.
pub(super) async fn reload(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    kinds(params, &[("ignoreCache", Kind::Bool)])?;
    let ignore_cache = params
        .get("ignoreCache")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let url = {
        let hub = hub.lock().await;
        page_of(&hub, session)?.url.clone()
    };
    let (mut out, _) = load(hub, session, &url, None, Some(ignore_cache)).await?;
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// Load `url` in the page and say how it went: Chrome's reply — the frame,
/// `isDownload`, and the loader once the page is the new document — with
/// `errorText` when it is not. Chrome's `errorText` is a `net::` error code;
/// the engine's navigation failures are spelled out and not sorted into
/// kinds, so the reply says what the engine said.
async fn load(
    hub: SharedHub,
    session: &str,
    url: &str,
    referrer: Option<&str>,
    reload_ignore_cache: Option<bool>,
) -> Result<(Out, Value), Failure> {
    let (engine, pre_target_id, base_extra_headers, nav_commit_tx) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        (
            page.engine_session.clone(),
            page.target_id.clone(),
            page.extra_headers.clone(),
            page.nav_commit_in_flight.clone(),
        )
    };
    super::trace::maybe_harvest_page_profiler(&hub, &pre_target_id).await;
    let needs_temp_headers = referrer.is_some() || reload_ignore_cache.is_some();
    if needs_temp_headers {
        let mut merged = base_extra_headers;
        if let Some(ref_val) = referrer {
            merged.retain(|k, _| !k.eq_ignore_ascii_case("referer"));
            merged.insert("Referer".to_string(), ref_val.to_string());
        }
        if let Some(ignore_cache) = reload_ignore_cache
            && !merged
                .keys()
                .any(|k| k.eq_ignore_ascii_case("cache-control"))
        {
            if ignore_cache {
                merged.insert("Cache-Control".to_string(), "no-store".to_string());
            } else {
                // Normal reload revalidates the main document (`max-age=0`)
                // while allowing fresh cacheable subresources (e.g. scripts)
                // to be served directly from the HTTP cache.
                merged.insert(
                    "__diting_doc_cache_control".to_string(),
                    "max-age=0".to_string(),
                );
            }
        }
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::ExtraHeaders { headers: merged },
            reply,
        })
        .await;
    }
    // M9: Rotate per-page `binding_nonce` before navigating to a new document
    // and refresh registered `__binding:*` init scripts so any nonce bound to
    // the previous document is invalidated immediately on navigation.
    let rotated_bindings: Vec<(String, String)> = {
        let mut guard = hub.lock().await;
        if let Some(page) = guard.pages.get_mut(&pre_target_id) {
            page.binding_nonce = uuid::Uuid::new_v4().simple().to_string();
            let nonce_lit =
                serde_json::to_string(&page.binding_nonce).unwrap_or_else(|_| "\"\"".into());
            let mut updates = Vec::new();
            for (_, _, eng_id, src) in &mut page.init_scripts {
                if let Some(bname) = eng_id.strip_prefix("__binding:") {
                    let name_lit = serde_json::to_string(bname).unwrap_or_else(|_| "\"\"".into());
                    let next_src = super::extras::binding_install_js(&name_lit, &nonce_lit);
                    *src = next_src.clone();
                    updates.push((eng_id.clone(), next_src));
                }
            }
            updates
        } else {
            Vec::new()
        }
    };
    for (ident, source) in rotated_bindings {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::RemoveInitScript {
                identifier: ident.clone(),
            },
            reply,
        })
        .await;
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: ident,
                source,
                run_immediately: false,
            },
            reply,
        })
        .await;
    }
    let mut commit_guard = NavCommitGuard::arm(nav_commit_tx);
    let (nav, rows, failure, calls) =
        match send_command(&engine, |reply| SessionCommand::NavigateCdp {
            url: url.to_string(),
            park: true,
            reply,
        })
        .await
        {
            Ok(answer) => answer,
            Err(err) => (
                Err(session_msg(err)),
                Vec::new(),
                diting::diting_net::NetFailure::Other,
                Vec::new(),
            ),
        };
    if needs_temp_headers {
        let restored = {
            let guard = hub.lock().await;
            guard
                .pages
                .get(&pre_target_id)
                .map(|p| p.extra_headers.clone())
        };
        if let Some(headers) = restored {
            let _ = send_command(&engine, |reply| SessionCommand::Page {
                op: crate::session::PageOp::ExtraHeaders { headers },
                reply,
            })
            .await;
        }
    }
    let hub_shared = hub.clone();
    let is_download = nav.is_ok()
        && rows
            .iter()
            .rev()
            .find(|r| r.resource_type == "Document")
            .is_some_and(|r| {
                r.response_headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
                    .is_some_and(|(_, v)| {
                        v.trim_start()
                            .to_ascii_lowercase()
                            .starts_with("attachment")
                    })
            });
    let is_error_doc = nav.is_err()
        && (url.starts_with("http://") || url.starts_with("https://"))
        && matches!(
            failure,
            diting::diting_net::NetFailure::ConnectionRefused
                | diting::diting_net::NetFailure::NameNotResolved
                | diting::diting_net::NetFailure::UnsafePort
                | diting::diting_net::NetFailure::ConnectionReset
                | diting::diting_net::NetFailure::EmptyResponse
                | diting::diting_net::NetFailure::ContentLengthMismatch
                | diting::diting_net::NetFailure::IncompleteChunkedEncoding
                | diting::diting_net::NetFailure::BlockedByClient
                | diting::diting_net::NetFailure::TimedOut
                | diting::diting_net::NetFailure::InternetDisconnected
        );
    let err_doc_info = if is_error_doc {
        let err_msg = nav.as_ref().err().map(String::as_str).unwrap_or("");
        let error_text =
            super::network_events::navigation_error_with_message(&failure, err_msg, url);
        let unreachable = rows
            .iter()
            .rev()
            .find(|r| r.resource_type == "Document")
            .and_then(|r| r.redirects.last().map(|h| h.url.clone()))
            .unwrap_or_else(|| url.to_string());
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::CommitErrorDocument {
                unreachable_url: unreachable.clone(),
                error_text: error_text.clone(),
            },
            reply,
        })
        .await;
        Some((unreachable, error_text))
    } else {
        None
    };
    let mut hub = hub.lock().await;
    let local = local_of(&hub, session);
    let committed_new_doc = (nav.is_ok() && !is_download) || err_doc_info.is_some();
    {
        let page = page_of_mut(&mut hub, session)?;
        page.loader += 1;
        if committed_new_doc {
            page.deferred_load_loader = None;
            page.parser_tail_loader = None;
        }
        if let Ok(resp) = &nav {
            if !is_download {
                page.url = resp.url.clone();
                page.unreachable_url = None;
                page.title = resp.title.clone().unwrap_or_default();
                renew_worlds(page);
                page.v8_inspector = None;
                crate::session::pause_eval::clear_pause_handle(&page.engine_session);
                if let Ok(mut pk) = page.pause_kind.lock() {
                    *pk = None;
                }
                page.resumed_notify.notify_waiters();
                if resp.has_inflight_iframes || resp.has_pending_parser_media {
                    page.deferred_load_loader = Some(page.loader);
                }
                if resp.parser_parked {
                    page.deferred_load_loader = Some(page.loader);
                    page.parser_tail_loader = Some(page.loader);
                }
            }
        } else if let Some((ref unreachable, ref err_text)) = err_doc_info {
            page.url = "chrome-error://chromewebdata/".to_string();
            page.unreachable_url = Some(unreachable.clone());
            page.title = format!("Error: {err_text}");
            renew_worlds(page);
            page.v8_inspector = None;
        }
        if committed_new_doc {
            super::remember_doc_rows(page, &rows);
        } else if let Some(doc_row) = rows.iter().rev().find(|r| r.resource_type == "Document") {
            let loader = loader_of(page);
            page.doc_rows.insert(loader, doc_row.request_id.clone());
        }
    }
    if committed_new_doc {
        let tid = page_of(&hub, session)?.target_id.clone();
        for slot in hub.sessions.values_mut() {
            if slot.on(&tid) {
                slot.dom_doc_published = false;
                slot.dom_gen += 1;
                slot.dom_breakpoints.clear();
            }
        }
    }
    let target_id = page_of(&hub, session)?.target_id.clone();
    let loader_id = loader_of(page_of(&hub, session)?);
    let page_url = page_of(&hub, session)?.url.clone();
    let any_audits = hub
        .sessions
        .values()
        .any(|slot| slot.on(&target_id) && slot.audits_on);
    let any_webmcp = hub
        .sessions
        .values()
        .any(|slot| slot.on(&target_id) && slot.webmcp_on);
    let mut commit_out = Out::default();
    if committed_new_doc {
        super::workers::destroy_page_workers(&mut hub, &target_id, 0, &mut commit_out);
    }
    // Pre-absorb `__diting_xhr_hint` console signals before emitting network
    // frames so parser-time `XMLHttpRequest` rows report `type: "XHR"`.
    absorb_xhr_hints(&hub, &target_id, &calls);
    // The requests come before the navigation: Playwright looks for the
    // document's request when `frameNavigated` arrives.
    super::network_events::network_frames(&hub, 0, page_of(&hub, session)?, &rows, &mut commit_out);
    let reply = match &nav {
        Ok(_) if is_download => {
            json!({
                "frameId": target_id,
                "loaderId": loader_id,
                "isDownload": true,
                "errorText": "net::ERR_ABORTED",
            })
        }
        Ok(resp) => {
            if resp.parser_parked {
                nav_commit_events(&hub, page_of(&hub, session)?, 0, &mut commit_out);
            } else {
                nav_events(&hub, page_of(&hub, session)?, 0, &mut commit_out);
            }
            super::page_side::navigation_console_frames(
                &mut hub,
                0,
                &target_id,
                &calls,
                &mut commit_out,
            );
            if let Some((ref sd_url, kind)) = resp.post_load_same_doc {
                if let Ok(page) = page_of_mut(&mut hub, session) {
                    page.url = sd_url.clone();
                }
                same_document_events(
                    &hub,
                    page_of(&hub, session)?,
                    0,
                    sd_url,
                    kind,
                    &mut commit_out,
                );
            }
            json!({
                "frameId": target_id,
                "loaderId": loader_id,
                "isDownload": false,
            })
        }
        Err(err_msg) => {
            let error_text =
                super::network_events::navigation_error_with_message(&failure, err_msg, url);
            if err_doc_info.is_some() {
                error_doc_events(&hub, page_of(&hub, session)?, 0, &mut commit_out);
            }
            json!({
                "frameId": target_id,
                "errorText": error_text,
                "isDownload": false,
                "loaderId": loader_id,
            })
        }
    };
    super::hub::drain_spill(commit_out.spill);
    commit_guard.release();
    drop(hub);
    let mut out = Out::default();
    if committed_new_doc {
        super::inspector_v8::restore_after_navigation(&hub_shared, &target_id).await;
        super::dom_debugger::sync_target(&hub_shared, &target_id).await;
    }
    if nav.is_ok() && !is_download {
        super::trace::maybe_start_page_profiler(&hub_shared, &target_id).await;
    }
    if nav.is_ok() && !is_download && any_webmcp {
        super::webmcp::sync_after_navigation(&hub_shared, &engine, local, &target_id, &mut out)
            .await;
    }
    if nav.is_ok()
        && !is_download
        && any_audits
        && let Ok(Value::Bool(true)) = send_command(&engine, |reply| SessionCommand::Eval {
            script: "document.compatMode === 'BackCompat'".to_string(),
            timeout_ms: Some(1000),
            reply,
        })
        .await
    {
        let issue = json!({
            "code": "QuirksModeIssue",
            "details": {
                "quirksModeIssueDetails": {
                    "isLimitedQuirksMode": false,
                    "documentNodeId": 1,
                    "url": page_url,
                    "frameId": target_id,
                    "loaderId": loader_id,
                }
            }
        });
        let mut guard = hub_shared.lock().await;
        if let Some(page) = guard.pages.get_mut(&target_id) {
            const MAX_AUDIT_ISSUES: usize = 256;
            if page.audit_issues.len() < MAX_AUDIT_ISSUES
                && !page
                    .audit_issues
                    .iter()
                    .any(|i| i.get("code") == Some(&json!("QuirksModeIssue")))
            {
                page.audit_issues.push(issue.clone());
            }
        }
        to_sessions(
            &guard,
            &mut out,
            local,
            &target_id,
            |slot| slot.audits_on,
            "Audits.issueAdded",
            || json!({ "issue": issue.clone() }),
        );
    }
    Ok((out, reply))
}

/// `Page.getNavigationHistory`: the entries in visit order and where the
/// cursor is. Chrome numbers the entries with opaque ids; ours are the
/// positions, which is all a client needs to come back.
pub(super) async fn navigation_history(hub: SharedHub, session: &str) -> Result<Value, Failure> {
    let (engine, base) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        (page.engine_session.clone(), page.history_id_base)
    };
    let (entries, index) =
        send_command(&engine, |reply| SessionCommand::NavigationHistory { reply })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
    let entries: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(position, url)| {
            json!({
                "id": base + position as i64,
                "url": url,
                "userTypedURL": url,
                "title": "",
                "transitionType": if position == 0 { "auto_toplevel" } else { "link" },
            })
        })
        .collect();
    Ok(json!({ "currentIndex": index, "entries": entries }))
}

/// `Page.navigateToHistoryEntry`. Chrome answers empty, whatever came of
/// the jump; the events and the page are the jump's own.
pub(super) async fn navigate_to_entry(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let entry = integer(params, "entryId")?;
    let (engine, base, nav_commit_tx) = {
        let hub = hub.lock().await;
        let page = page_of(&hub, session)?;
        (
            page.engine_session.clone(),
            page.history_id_base,
            page.nav_commit_in_flight.clone(),
        )
    };
    if entry < base {
        return Err(invalid("No entry with passed id"));
    }
    let index = (entry - base) as usize;
    let mut commit_guard = NavCommitGuard::arm(nav_commit_tx);
    let (nav, rows, failure, calls) = match send_command(&engine, |reply| {
        SessionCommand::NavigateHistoryCdp { index, reply }
    })
    .await
    {
        Ok(answer) => answer,
        Err(err) => (
            Err(session_msg(err)),
            Vec::new(),
            diting::diting_net::NetFailure::Other,
            Vec::new(),
        ),
    };
    let hub_shared = hub.clone();
    let mut hub = hub.lock().await;
    let same_document = matches!(&nav, Ok(resp) if resp.same_document);
    let committed_cross_doc = !same_document && nav.is_ok();
    {
        let page = page_of_mut(&mut hub, session)?;
        if !same_document {
            page.loader += 1;
        }
        if committed_cross_doc {
            page.deferred_load_loader = None;
            page.parser_tail_loader = None;
        }
        if let Ok(resp) = &nav {
            page.url = resp.url.clone();
            page.title = resp.title.clone().unwrap_or_default();
            // A navigation that did not commit keeps the old document —
            // its state, its realm and so its execution contexts, which a
            // renewal here orphaned while the realm lived on (measured:
            // `evaluate` with a context id died "Cannot find context"
            // after any failed navigation).
            if !same_document {
                renew_worlds(page);
                page.v8_inspector = None;
                crate::session::pause_eval::clear_pause_handle(&page.engine_session);
                if let Ok(mut pk) = page.pause_kind.lock() {
                    *pk = None;
                }
                page.resumed_notify.notify_waiters();
            }
        }
        super::remember_doc_rows(page, &rows);
    }
    let target_id = page_of(&hub, session)?.target_id.clone();
    if committed_cross_doc {
        for slot in hub.sessions.values_mut() {
            if slot.on(&target_id) {
                slot.dom_doc_published = false;
                slot.dom_gen += 1;
                slot.dom_breakpoints.clear();
            }
        }
    }
    let url = page_of(&hub, session)?.url.clone();
    let mut commit_out = Out::default();
    absorb_xhr_hints(&hub, &target_id, &calls);
    super::network_events::network_frames(&hub, 0, page_of(&hub, session)?, &rows, &mut commit_out);
    if same_document {
        same_document_events(
            &hub,
            page_of(&hub, session)?,
            0,
            &url,
            crate::session::SameDocumentKind::History,
            &mut commit_out,
        );
        super::page_side::navigation_console_frames(
            &mut hub,
            0,
            &target_id,
            &calls,
            &mut commit_out,
        );
    } else if nav.is_ok() {
        nav_events(&hub, page_of(&hub, session)?, 0, &mut commit_out);
        super::page_side::navigation_console_frames(
            &mut hub,
            0,
            &target_id,
            &calls,
            &mut commit_out,
        );
    }
    let _ = failure;
    super::hub::drain_spill(commit_out.spill);
    commit_guard.release();
    drop(hub);
    if committed_cross_doc {
        super::inspector_v8::restore_after_navigation(&hub_shared, &target_id).await;
        super::dom_debugger::sync_target(&hub_shared, &target_id).await;
    }
    let mut out = Out::default();
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// A move inside the document, as Chrome 158 tells it (`spa-probe.cjs`):
/// loading starts, the frame says where it now is and how, loading stops.
/// There is no new document, so no new loader and no new contexts.
pub(super) fn same_document_events(
    hub: &Hub,
    page: &PageSlot,
    local: u64,
    url: &str,
    kind: crate::session::SameDocumentKind,
    out: &mut Out,
) {
    let frame_id = page.target_id.as_str();
    let page_on = |slot: &SessionSlot| slot.page_on;
    let navigation_type = match kind {
        crate::session::SameDocumentKind::Fragment => "fragment",
        crate::session::SameDocumentKind::History => "historyApi",
    };
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameStartedLoading",
        || json!({ "frameId": frame_id }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.navigatedWithinDocument",
        || json!({ "frameId": frame_id, "url": url, "navigationType": navigation_type }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameStoppedLoading",
        || json!({ "frameId": frame_id }),
    );
}

/// One navigation as Chrome reports it, each event to the sessions of the
/// page that run its domain. `Page.frameNavigated` comes before the
/// lifecycle events of the new document: Playwright clears them there.
/// Chrome 158 clears the contexts twice around a commit — once when the
/// navigation starts, once before the new document is announced — and
/// clients take the event as "none are left", so twice says no more than
/// once.
pub(super) fn nav_events(hub: &Hub, page: &PageSlot, local: u64, out: &mut Out) {
    nav_commit_events(hub, page, local, out);
    nav_dcl_events(hub, page, local, out);
}

/// The commit half of [`nav_events`]: everything up to the new document's
/// execution contexts. A navigation answered at a parser-blocking script
/// stops here; [`nav_dcl_events`] follow when the parser tail is in.
pub(super) fn nav_commit_events(hub: &Hub, page: &PageSlot, local: u64, out: &mut Out) {
    let frame_id = page.target_id.as_str();
    let loader = loader_of(page);
    let now = now_secs();
    let page_on = |slot: &SessionSlot| slot.page_on;
    let runtime_on = |slot: &SessionSlot| slot.runtime_on;
    // A lifecycle event is the Page domain's: the switch only picks among
    // its events for a session that runs the domain.
    let lifecycle_on = |slot: &SessionSlot| slot.page_on && slot.lifecycle_on;
    let lifecycle_of = |name: &str| lifecycle(frame_id, &loader, name, now);
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameStartedNavigating",
        || {
            json!({
                "frameId": frame_id,
                "url": page.url,
                "loaderId": loader,
                "navigationType": "differentDocument",
            })
        },
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameStartedLoading",
        || json!({ "frameId": frame_id }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        runtime_on,
        "Runtime.executionContextsCleared",
        || json!({}),
    );
    // Chrome 158 sends `init` between the two clears, and it is the one
    // lifecycle event a client cannot do without: Puppeteer takes the
    // frame's loader id from it, and without the new loader no navigation
    // of its ever finishes.
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        lifecycle_on,
        "Page.lifecycleEvent",
        || lifecycle_of("init"),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        runtime_on,
        "Runtime.executionContextsCleared",
        || json!({}),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameNavigated",
        || json!({ "frame": frame_of(page), "type": "Navigation" }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        |slot| slot.dom_on,
        "DOM.documentUpdated",
        || json!({}),
    );
    for world in &page.worlds {
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            runtime_on,
            "Runtime.executionContextCreated",
            || context_of(page, world),
        );
    }
}

/// The DOMContentLoaded half of [`nav_events`] (and `load`, unless deferred).
pub(super) fn nav_dcl_events(hub: &Hub, page: &PageSlot, local: u64, out: &mut Out) {
    let frame_id = page.target_id.as_str();
    let loader = loader_of(page);
    let now = now_secs();
    let page_on = |slot: &SessionSlot| slot.page_on;
    let lifecycle_on = |slot: &SessionSlot| slot.page_on && slot.lifecycle_on;
    let lifecycle_of = |name: &str| lifecycle(frame_id, &loader, name, now);
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.domContentEventFired",
        || json!({ "timestamp": now }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        lifecycle_on,
        "Page.lifecycleEvent",
        || lifecycle_of("DOMContentLoaded"),
    );
    if page.deferred_load_loader != Some(page.loader) {
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            page_on,
            "Page.loadEventFired",
            || json!({ "timestamp": now }),
        );
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            lifecycle_on,
            "Page.lifecycleEvent",
            || lifecycle_of("load"),
        );
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            page_on,
            "Page.frameStoppedLoading",
            || json!({ "frameId": frame_id }),
        );
    }
    let info = info_of(hub, page);
    for (&watcher, slot) in &hub.clients {
        if slot.discover {
            deliver(
                hub,
                out,
                local,
                (watcher, None),
                "Target.targetInfoChanged",
                json!({ "targetInfo": info }),
            );
        }
    }
}

/// Emit CDP events for a committed browser-owned error document
/// (`chrome-error://chromewebdata/`) in Chromium's exact wire order:
/// `Network.requestWillBeSent` + `Network.loadingFailed` (already emitted) ->
/// `Runtime.executionContextsCleared` -> `Page.frameNavigated` ->
/// `Runtime.executionContextCreated` -> `Network.loadingFinished` ->
/// `Page.domContentEventFired` -> `Page.loadEventFired` -> `Page.frameStoppedLoading`.
pub(super) fn error_doc_events(hub: &Hub, page: &PageSlot, local: u64, out: &mut Out) {
    let now = now_secs();
    let loader = loader_of(page);
    let frame_id = page.target_id.as_str();
    let page_on = |slot: &SessionSlot| slot.page_on;
    let runtime_on = |slot: &SessionSlot| slot.runtime_on;
    let lifecycle_on = |slot: &SessionSlot| slot.page_on && slot.lifecycle_on;
    let lifecycle_of = |name: &str| lifecycle(frame_id, &loader, name, now);
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        lifecycle_on,
        "Page.lifecycleEvent",
        || lifecycle_of("init"),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        runtime_on,
        "Runtime.executionContextsCleared",
        || json!({}),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.frameNavigated",
        || json!({ "frame": frame_of(page), "type": "Navigation" }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        |slot| slot.dom_on,
        "DOM.documentUpdated",
        || json!({}),
    );
    for world in &page.worlds {
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            runtime_on,
            "Runtime.executionContextCreated",
            || context_of(page, world),
        );
    }
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        |slot| slot.network_on,
        "Network.loadingFinished",
        || {
            json!({
                "requestId": loader,
                "timestamp": now,
                "encodedDataLength": 0,
                "encodedBodyLength": 0,
            })
        },
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        page_on,
        "Page.domContentEventFired",
        || json!({ "timestamp": now }),
    );
    to_sessions(
        hub,
        out,
        local,
        frame_id,
        lifecycle_on,
        "Page.lifecycleEvent",
        || lifecycle_of("DOMContentLoaded"),
    );
    if page.deferred_load_loader != Some(page.loader) {
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            page_on,
            "Page.loadEventFired",
            || json!({ "timestamp": now }),
        );
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            lifecycle_on,
            "Page.lifecycleEvent",
            || lifecycle_of("load"),
        );
        to_sessions(
            hub,
            out,
            local,
            frame_id,
            page_on,
            "Page.frameStoppedLoading",
            || json!({ "frameId": frame_id }),
        );
    }
    let info = info_of(hub, page);
    for (&watcher, slot) in &hub.clients {
        if slot.discover {
            deliver(
                hub,
                out,
                local,
                (watcher, None),
                "Target.targetInfoChanged",
                json!({ "targetInfo": info }),
            );
        }
    }
}

/// Emit the deferred `Page.loadEventFired`, `Page.lifecycleEvent("load")`, and
/// `Page.frameStoppedLoading` once a navigation's pending child iframe finishes.
pub(super) fn emit_deferred_load(hub: &mut Hub, target_id: &str, local: u64, out: &mut Out) {
    let loader = {
        let Some(page) = hub.pages.get_mut(target_id) else {
            return;
        };
        if page.deferred_load_loader != Some(page.loader)
            || page.parser_tail_loader == Some(page.loader)
        {
            return;
        }
        page.deferred_load_loader = None;
        loader_of(page)
    };
    let now = now_secs();
    let page_on = |slot: &SessionSlot| slot.page_on;
    let lifecycle_on = |slot: &SessionSlot| slot.page_on && slot.lifecycle_on;
    to_sessions(
        hub,
        out,
        local,
        target_id,
        page_on,
        "Page.loadEventFired",
        || json!({ "timestamp": now }),
    );
    to_sessions(
        hub,
        out,
        local,
        target_id,
        lifecycle_on,
        "Page.lifecycleEvent",
        || lifecycle(target_id, &loader, "load", now),
    );
    to_sessions(
        hub,
        out,
        local,
        target_id,
        page_on,
        "Page.frameStoppedLoading",
        || json!({ "frameId": target_id }),
    );
}

/// Perform a script-triggered navigation (`window.open(url, '_self')`,
/// `popup.location.href = url`, or deferred popup initial URL) on `target_id`
/// in the background, broadcasting full `Page.*`/`Network.*`/`Runtime.*` events
/// to every attached session on `target_id`.
pub(super) async fn navigate_target_bg(hub: SharedHub, target_id: String, url: String) {
    navigate_target_bg_opts(hub, target_id, url, None, None, None).await;
}

pub(super) async fn navigate_target_bg_nav(
    hub: SharedHub,
    target_id: String,
    nav: super::hub::PendingPopupNav,
) {
    navigate_target_bg_opts(
        hub,
        target_id,
        nav.url,
        nav.method,
        nav.body,
        nav.initiator_url,
    )
    .await;
}

pub(super) async fn navigate_target_bg_opts(
    hub: SharedHub,
    target_id: String,
    url: String,
    method: Option<String>,
    body: Option<String>,
    initiator_url: Option<String>,
) {
    let (engine, nav_commit_tx) = {
        let guard = hub.lock().await;
        let Some(page) = guard.pages.get(&target_id) else {
            return;
        };
        (
            page.engine_session.clone(),
            page.nav_commit_in_flight.clone(),
        )
    };
    super::trace::maybe_harvest_page_profiler(&hub, &target_id).await;
    let mut commit_guard = NavCommitGuard::arm(nav_commit_tx);
    let (nav, rows, _failure, calls) =
        match send_command(&engine, |reply| SessionCommand::NavigateCdpOpts {
            url: url.clone(),
            park: false,
            method,
            body,
            initiator_url,
            reply,
        })
        .await
        {
            Ok(answer) => answer,
            Err(_) => return,
        };
    let mut commit_out = Out::default();
    let committed = nav.is_ok();
    {
        let mut guard = hub.lock().await;
        if let Some(page) = guard.pages.get_mut(&target_id) {
            page.loader += 1;
            if committed {
                page.deferred_load_loader = None;
                page.parser_tail_loader = None;
            }
            if let Ok(resp) = &nav {
                page.url = resp.url.clone();
                page.unreachable_url = None;
                page.title = resp.title.clone().unwrap_or_default();
                renew_worlds(page);
                page.v8_inspector = None;
                crate::session::pause_eval::clear_pause_handle(&page.engine_session);
                if let Ok(mut pk) = page.pause_kind.lock() {
                    *pk = None;
                }
                page.resumed_notify.notify_waiters();
                if resp.has_inflight_iframes || resp.has_pending_parser_media {
                    page.deferred_load_loader = Some(page.loader);
                }
            }
            super::remember_doc_rows(page, &rows);
        } else {
            return;
        }
        if committed {
            for slot in guard.sessions.values_mut() {
                if slot.on(&target_id) {
                    slot.dom_doc_published = false;
                    slot.dom_gen += 1;
                    slot.dom_breakpoints.clear();
                }
            }
        }
        if let Some(page) = guard.pages.get(&target_id) {
            super::network_events::network_frames(&guard, 0, page, &rows, &mut commit_out);
            if committed {
                nav_events(&guard, page, 0, &mut commit_out);
            }
        }
        if committed {
            super::page_side::navigation_console_frames(
                &mut guard,
                0,
                &target_id,
                &calls,
                &mut commit_out,
            );
        }
        super::hub::drain_spill(commit_out.spill);
        commit_guard.release();
    }
    if committed {
        super::inspector_v8::restore_after_navigation(&hub, &target_id).await;
        super::dom_debugger::sync_target(&hub, &target_id).await;
        super::trace::maybe_start_page_profiler(&hub, &target_id).await;
    }
}

/// Extract `__diting_xhr_hint` entries from navigation console records before
/// emitting `Network.*` frames so parser-time XHR rows classify as `"XHR"`.
fn absorb_xhr_hints(hub: &Hub, target_id: &str, calls: &[(String, String, String)]) {
    let Some(page) = hub.pages.get(target_id) else {
        return;
    };
    let Ok(mut q) = page.pending_xhr_hints.lock() else {
        return;
    };
    for (level, text, _) in calls {
        if level != "debug" {
            continue;
        }
        let Some(raw) = text.strip_prefix(super::page_side::CDP_EVENT_PREFIX) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if parsed.get("method").and_then(Value::as_str) != Some("__diting_xhr_hint") {
            continue;
        }
        if let (Some(url), Some(m)) = (
            parsed.pointer("/params/url").and_then(Value::as_str),
            parsed.pointer("/params/method").and_then(Value::as_str),
        ) {
            if q.len() >= 128 {
                q.pop_front();
            }
            q.push_back((url.to_string(), m.to_ascii_uppercase()));
        }
    }
}
