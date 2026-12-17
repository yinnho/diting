//! The `Browser` and `Target` domains, and what a page's sessions hear
//! when it navigates or closes. Nothing here runs on the page but
//! `Page.navigate`: the rest is bookkeeping in the hub, under its lock and
//! never across an await.
//!
//! - A session id is minted once per attach. Two `Target.attachToTarget`
//!   on one page are two sessions, each with its own `Page.enable` and
//!   `Runtime.enable`; detaching one leaves the other running.
//! - `Target.setAutoAttach` is a switch on the socket: on, it attaches
//!   every page the socket owns; off, it takes back the sessions it made.
//! - A navigation is announced to the sessions that asked for the domain:
//!   `Page.enable` for the navigation, `Runtime.enable` for the contexts,
//!   `Page.setLifecycleEventsEnabled` for the lifecycle.

use serde_json::{json, Value};

use super::params::{
    boolean, invalid, kinds, optional_boolean, optional_integer, optional_string, string,
    valid_proxy_server, validate_target_filter, validate_target_url, Kind,
};
use super::{
    browser_id, cdp_user_agent, context_of, event, info_of, lifecycle, loader_of, local_of, new_id,
    now_secs, ok, page_of, page_of_mut, product, session_msg, to_sessions, Attached, Failure, Hub,
    Out, PageSlot, SessionSlot, SharedHub, World, CONTEXT_ID,
};
use crate::session::{close_session_and_wait, send_command, SessionCommand, SESSIONS};

pub(super) use super::navigation::{
    nav_events, navigate, navigate_to_entry, navigation_history, reload, same_document_events,
};

const MAX_BROWSER_CONTEXTS: usize = 64;
pub(super) const MAX_CDP_PAGES: usize = 64;
const MAX_CDP_SESSIONS: usize = 512;
const MAX_TARGET_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_SEND_MESSAGE_DEPTH: u8 = 4;

tokio::task_local! {
    static SEND_MESSAGE_DEPTH: std::cell::Cell<u8>;
}

pub(super) async fn browser_method(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Browser.getVersion" => Ok(Out::from_frames(vec![ok(
            id,
            session,
            json!({
                "protocolVersion": "1.3",
                "product": product(),
                "revision": "0",
                "userAgent": cdp_user_agent(),
                "jsVersion": "diting",
            }),
        )])),
        "Browser.setDownloadBehavior" => {
            super::download::set_download_behavior(hub, client, id, session, params).await
        }
        "Browser.cancelDownload" => {
            super::download::cancel_download(hub, client, id, session, params).await
        }
        "Browser.getWindowForTarget"
        | "Browser.getWindowBounds"
        | "Browser.setWindowBounds"
        | "Browser.setContentsSize" => {
            super::window::handle(hub, id, session, method, params).await
        }
        "Browser.getBrowserCommandLine"
        | "Browser.grantPermissions"
        | "Browser.setPermission"
        | "Browser.resetPermissions" => {
            super::emulation_extra::handle_browser_permissions(
                hub, client, id, session, method, params,
            )
            .await
        }
        "Storage.getCookies" | "Storage.setCookies" | "Storage.clearCookies" => {
            super::extras::browser_storage_cookies(hub, client, id, session, method, params).await
        }
        "Security.enable" | "Security.disable" => {
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Security.setIgnoreCertificateErrors" => {
            let ignore = super::params::boolean(params, "ignore")?;
            let engines: Vec<String> = {
                let guard = hub.lock().await;
                guard
                    .pages
                    .values()
                    .map(|p| p.engine_session.clone())
                    .collect()
            };
            for engine in engines {
                let _ = super::emulation::page_run(
                    &engine,
                    "Security.setIgnoreCertificateErrors",
                    &json!({ "ignore": ignore }),
                )
                .await;
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Browser.close" => close_browser(hub.clone(), client, id, session).await,
        m if m.starts_with("Tracing.") => {
            super::trace::handle(hub.clone(), client, id, session, m, params).await
        }
        "IO.read" | "IO.close" => {
            super::fetch::browser_io(hub.clone(), id, session, method, params).await
        }
        "Runtime.runIfWaitingForDebugger" => {
            if let Some(sid) = session {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(sid) {
                    slot.waiting_for_debugger = false;
                }
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Target.setAutoAttach" => set_auto_attach(hub.clone(), client, id, session, params).await,
        "Target.setDiscoverTargets" => set_discover(hub.clone(), client, id, session, params).await,
        "Target.getTargetInfo" => {
            let hub = hub.lock().await;
            let info = target_info(&hub, client, session, params)?;
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "targetInfo": info }),
            )]))
        }
        "Target.getTargets" => {
            let hub = hub.lock().await;
            let infos = all_targets(&hub, client, session);
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "targetInfos": infos }),
            )]))
        }
        "Target.createTarget" => create_target(hub.clone(), client, id, session, params).await,
        "Target.getBrowserContexts" => {
            let hub = hub.lock().await;
            if session.is_some_and(|sid| {
                matches!(
                    hub.sessions.get(sid).map(|s| &s.attached),
                    Some(Attached::Tab(_))
                )
            }) {
                return Err(Failure::Refused("Not allowed".to_string()));
            }
            let mut ids: Vec<&String> = hub.contexts.iter().collect();
            ids.sort();
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({
                    "browserContextIds": ids,
                    "defaultBrowserContextId": CONTEXT_ID,
                }),
            )]))
        }
        "Target.autoAttachRelated" => {
            let hub = hub.lock().await;
            if session.is_some_and(|sid| {
                matches!(
                    hub.sessions.get(sid).map(|s| &s.attached),
                    Some(Attached::Tab(_) | Attached::Page(_))
                )
            }) {
                return Err(Failure::Refused(
                    "Target.autoAttachRelated is only supported on the Browser target".to_string(),
                ));
            }
            let _target = string(params, "targetId")?;
            let _wait = boolean(params, "waitForDebuggerOnStart")?;
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Target.activateTarget" => {
            let raw_target = string(params, "targetId")?;
            let target = raw_target.strip_prefix("tab-").unwrap_or(raw_target);
            let mut out = Out::default();
            let (prev_engine, next_engine) = {
                let mut guard = hub.lock().await;
                if !guard.pages.contains_key(target) {
                    return Err(invalid("No target with given id found"));
                }
                let prev_id = guard.active_target.replace(target.to_string());
                guard.activation_order.retain(|id| id != target);
                guard.activation_order.push(target.to_string());
                let prev_eng = prev_id.as_deref().filter(|p| *p != target).and_then(|p| {
                    let sc: Vec<(u64, Option<String>)> = guard
                        .sessions
                        .values()
                        .filter(|s| s.on(p) && s.screencast_on)
                        .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                        .collect();
                    for to in sc {
                        super::deliver(
                            &guard,
                            &mut out,
                            client,
                            to,
                            "Page.screencastVisibilityChanged",
                            json!({ "visible": false }),
                        );
                    }
                    guard.pages.get(p).map(|pg| pg.engine_session.clone())
                });
                let sc: Vec<(u64, Option<String>)> = guard
                    .sessions
                    .values()
                    .filter(|s| s.on(target) && s.screencast_on)
                    .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                    .collect();
                for to in sc {
                    super::deliver(
                        &guard,
                        &mut out,
                        client,
                        to,
                        "Page.screencastVisibilityChanged",
                        json!({ "visible": true }),
                    );
                }
                let next_eng = guard.pages.get(target).map(|pg| pg.engine_session.clone());
                (prev_eng, next_eng)
            };
            if let Some(eng) = prev_engine {
                super::inspector_extra::set_page_visibility(&eng, false).await;
            }
            if let Some(eng) = next_engine {
                super::inspector_extra::set_page_visibility(&eng, true).await;
            }
            out.frames.push(ok(id, session, json!({})));
            Ok(out)
        }
        "Target.createBrowserContext" => {
            let proxy_server = optional_string(params, "proxyServer")?
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(ref p) = proxy_server {
                if !valid_proxy_server(p) {
                    return Err(invalid("Invalid proxyServer"));
                }
            }
            let mut hub = hub.lock().await;
            if hub.contexts.len() >= MAX_BROWSER_CONTEXTS {
                return Err(Failure::from("Browser context limit reached"));
            }
            let context = new_id().to_uppercase();
            hub.contexts.insert(context.clone());
            hub.context_jars.insert(
                context.clone(),
                std::sync::Arc::new(diting::diting_net::CookieJar::new()),
            );
            hub.context_caches.insert(
                context.clone(),
                std::sync::Arc::new(diting::diting_net::HttpCache::new()),
            );
            if let Some(proxy) = proxy_server {
                hub.context_proxies.insert(context.clone(), proxy);
            }
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "browserContextId": context }),
            )]))
        }
        "Target.disposeBrowserContext" => {
            let context = string(params, "browserContextId")?;
            let mut out = Out::default();
            let engine = {
                let mut hub = hub.lock().await;
                if !hub.contexts.remove(context) {
                    // Chrome 158 (`bctx-probe.cjs`): the wording differs from
                    // createTarget's — no "browser" in it.
                    return Err(Failure::from(format!(
                        "Failed to find context with id {context}"
                    )));
                }
                hub.context_jars.remove(context);
                hub.context_caches.remove(context);
                hub.context_proxies.remove(context);
                hub.context_blobs.remove(context);
                hub.windows.dispose_context(context);
                // The context's pages go with it, each announced as closed.
                let doomed: Vec<String> = hub
                    .pages
                    .values()
                    .filter(|page| page.context == context)
                    .map(|page| page.target_id.clone())
                    .collect();
                hub.close_pages(&doomed, client, &mut out)
            };
            close_engine(hub.clone(), engine).await;
            diting::diting_js::ops::clear_storage_partition(&format!("cdp:ctx:{context}::"));
            diting::diting_js::ops::clear_storage_partition(&format!("cdp:{client}:{context}::"));
            out.frames.push(ok(id, session, json!({})));
            Ok(out)
        }
        "Target.attachToTarget" => attach_target(hub.clone(), client, id, session, params).await,
        "Target.attachToBrowserTarget" => attach_browser(hub.clone(), client, id, session).await,
        "Target.sendMessageToTarget" => {
            send_message_to_target(hub.clone(), client, id, session, params).await
        }
        "Target.detachFromTarget" => detach(hub.clone(), client, id, session, params).await,
        "Target.closeTarget" => {
            let raw = string(params, "targetId")?;
            let target = raw.strip_prefix("tab-").unwrap_or(raw);
            close_target(
                hub.clone(),
                client,
                id,
                session,
                target,
                json!({ "success": true }),
            )
            .await
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

/// Close engine sessions — outside the hub lock, and before the reply, so
/// a client that has the reply finds them closed.
pub(super) async fn close_engine(_hub: SharedHub, sessions: Vec<String>) {
    for session in sessions {
        close_session_and_wait(&session).await;
    }
}

/// The engine has no page downloads, and Playwright cannot be talked out of
/// asking: every `connectOverCDP` sends `allowAndName` with a path. So the
/// validation is Chrome's and nothing is kept — no file is ever saved and
/// no `Browser.download*` event ever follows. A navigation that would
/// download is not told apart either: `Page.navigate` answers
/// `isDownload: false` whatever the response says.
/// `Target.setAutoAttach` at the browser level — a switch on the socket.
/// On: every page the socket owns gets a session, unless one made the same
/// way is still live. Off: the sessions it made are taken back.
use super::inspector_extra::{attach_tab, filter_allows, set_page_visibility, tab_info_of};

async fn set_auto_attach(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let auto_attach = boolean(params, "autoAttach")?;
    let waiting = boolean(params, "waitForDebuggerOnStart")?;
    let flatten = optional_boolean(params, "flatten")?;
    validate_target_filter(params)?;
    let mut hub = hub.lock().await;
    // Tab-level `Target.setAutoAttach`: reconcile child page target against `filter`.
    if let Some(sid) = session {
        if let Some(Attached::Tab(page_target)) = hub.sessions.get(sid).map(|s| s.attached.clone())
        {
            let mut out = Out::default();
            if auto_attach && filter_allows(params, "page") {
                let already = hub.sessions.values().any(|s| {
                    s.client == client
                        && s.parent.as_deref() == Some(sid)
                        && matches!(&s.attached, Attached::Page(tid) if tid == &page_target)
                });
                if !already {
                    hub.attach_page(&page_target, client, Some(sid), true, waiting, &mut out)?;
                }
            }
            out.frames.push(ok(id, Some(sid), json!({})));
            return Ok(out);
        }
    }
    if auto_attach && flatten != Some(true) {
        return Err(invalid(
            "Only flatten protocol is supported with browser level auto-attach",
        ));
    }
    let allows_page = filter_allows(params, "page");
    let allows_tab = filter_allows(params, "tab");
    let allows_shared_worker = filter_allows(params, "shared_worker");
    let wants_tabs = allows_tab && !allows_page;
    let is_scoped_session = session.is_some();
    if let Some(sid) = session {
        if let Some(slot) = hub.sessions.get_mut(sid) {
            slot.auto_attach_shared_worker = auto_attach && allows_shared_worker;
            slot.auto_attach_shared_worker_wait = waiting;
        }
    } else if let Some(slot) = hub.clients.get_mut(&client) {
        slot.auto_attach = auto_attach && (allows_page || allows_tab);
        slot.auto_attach_tabs = wants_tabs;
        slot.auto_attach_shared_worker = auto_attach && allows_shared_worker;
        slot.auto_attach_shared_worker_wait = waiting;
        slot.wait_debugger = waiting;
    }
    let mut out = Out::default();
    if auto_attach {
        if allows_page || allows_tab {
            let fresh: Vec<String> = hub
                .pages
                .values()
                .filter(|page| {
                    !hub.sessions.values().any(|slot| {
                        slot.client == client
                            && slot.auto
                            && slot.parent.as_deref() == session
                            && slot.on(&page.target_id)
                    })
                })
                .map(|page| page.target_id.clone())
                .collect();
            for target in fresh {
                if wants_tabs {
                    // Already-existing targets are already running — Chrome sets
                    // `waitingForDebugger: false` on them (only newly-created
                    // targets pause on start).
                    attach_tab(&mut hub, &target, client, session, true, false, &mut out)?;
                } else {
                    hub.attach_page(&target, client, session, true, waiting, &mut out)?;
                }
            }
        }
        if allows_shared_worker {
            super::workers::attach_existing_shared_workers(
                &mut hub, client, session, waiting, &mut out,
            );
        }
        if !is_scoped_session && !allows_page && !allows_tab {
            super::workers::detach_scoped_auto_sessions(&mut hub, client, None, true, &mut out);
        }
    } else {
        super::workers::detach_scoped_auto_sessions(&mut hub, client, session, false, &mut out);
    }
    out.frames.push(ok(id, session, json!({})));
    Ok(out)
}

/// `Target.setDiscoverTargets`: on, the socket hears `Target.targetCreated`
/// for the pages it owns — the ones there are, then each new one.
async fn set_discover(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let discover = boolean(params, "discover")?;
    validate_target_filter(params)?;
    let mut hub = hub.lock().await;
    if let Some(sid) = session {
        if let Some(slot) = hub.sessions.get_mut(sid) {
            slot.discover = discover;
        }
    } else if let Some(slot) = hub.clients.get_mut(&client) {
        slot.discover = discover;
    }
    let mut out = Out::default();
    if discover {
        let wants_browser = params
            .get("filter")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                // CDP TargetFilter: rules are evaluated in order; first entry
                // matching "browser" (or wildcard with no `type`) decides.
                arr.iter()
                    .find(|entry| {
                        let t = entry.get("type").and_then(Value::as_str);
                        t.is_none() || t == Some("browser")
                    })
                    .is_some_and(|entry| {
                        entry.get("exclude").and_then(Value::as_bool) != Some(true)
                    })
            });
        if wants_browser {
            out.frames.push(event(
                session,
                "Target.targetCreated",
                json!({ "targetInfo": browser_info(browser_id()) }),
            ));
        }
        let created: Vec<String> = hub
            .pages
            .values()
            .map(|page| {
                event(
                    session,
                    "Target.targetCreated",
                    json!({ "targetInfo": info_of(&hub, page) }),
                )
            })
            .collect();
        out.frames.extend(created);
    }
    out.frames.push(ok(id, session, json!({})));
    Ok(out)
}

/// The target `Target.getTargetInfo` names, or the one the asking level is on.
fn target_info(
    hub: &Hub,
    client: u64,
    session: Option<&str>,
    params: &Value,
) -> Result<Value, Failure> {
    if let Some(target) = optional_string(params, "targetId")? {
        return match hub.pages.get(target) {
            Some(page) if hub.owns(client, session, target) => Ok(info_of(hub, page)),
            _ => Err(invalid("No target with given id found")),
        };
    }
    Ok(
        match session.and_then(|session| hub.sessions.get(session)) {
            Some(slot) => match &slot.attached {
                Attached::Page(target) => {
                    let page = hub
                        .pages
                        .get(target)
                        .ok_or_else(|| format!("no such target {target}"))?;
                    info_of(hub, page)
                }
                Attached::Tab(target) => {
                    let page = hub
                        .pages
                        .get(target)
                        .ok_or_else(|| format!("no such target {target}"))?;
                    tab_info_of(page)
                }
                Attached::Browser(id) => browser_info(id),
                Attached::Worker(id) => {
                    let w = hub
                        .workers
                        .get(id)
                        .ok_or_else(|| format!("no such target {id}"))?;
                    super::workers::worker_info(w, true)
                }
            },
            None => browser_info(browser_id()),
        },
    )
}

/// `Target.getTargets`: the browser and the pages this socket may name.
/// Asked from a page, the browser is not on the list, as in Chrome.
fn all_targets(hub: &Hub, client: u64, session: Option<&str>) -> Vec<Value> {
    let own = session.and_then(|session| hub.sessions.get(session));
    let mut infos = Vec::new();
    if !own.is_some_and(|slot| matches!(slot.attached, Attached::Page(_))) {
        let id = own.map_or_else(
            || browser_id().to_string(),
            |slot| slot.attached.id().to_string(),
        );
        infos.push(browser_info(&id));
    }
    for page in hub
        .pages
        .values()
        .filter(|page| hub.owns(client, session, &page.target_id))
    {
        infos.push(info_of(hub, page));
    }
    infos
}

/// Lazily seed one initial `about:blank` page target on first CDP discovery or
/// browser connect (owned by synthetic client `0` so no client disconnect tears
/// it down), matching Chrome's initial tab for drivers like Pydoll without
/// spawning an idle session thread at server boot.
pub(super) async fn ensure_initial_page(hub: &SharedHub, gate: Option<&tokio::sync::OnceCell<()>>) {
    if let Some(cell) = gate {
        cell.get_or_init(|| seed_initial_page(hub.clone())).await;
    }
}

async fn seed_initial_page(hub: SharedHub) {
    if !hub.lock().await.pages.is_empty() {
        return;
    }
    let id = json!(0);
    let params = json!({ "url": "about:blank" });
    let _ = create_target(hub, 0, &id, None, &params).await;
}

/// `/json/new`: a page owned by the synthetic client `0`, so no socket's
/// disconnect tears it down. Returns the new target id.
pub(super) async fn create_http_target(hub: SharedHub, url: &str) -> Result<String, String> {
    let params = json!({ "url": url });
    let out = create_target(hub, 0, &json!(0), None, &params)
        .await
        .map_err(|f| format!("{f:?}"))?;
    out.frames
        .iter()
        .rev()
        .find_map(|frame| {
            serde_json::from_str::<Value>(frame)
                .ok()?
                .pointer("/result/targetId")?
                .as_str()
                .map(str::to_string)
        })
        .ok_or_else(|| "no target id".to_string())
}

/// `/json/close/ID`: any page, whoever's it is; the sockets on it hear
/// the usual detach/destroy events.
pub(super) async fn close_http_target(hub: SharedHub, target: &str) -> bool {
    let mut out = Out::default();
    let engine = {
        let mut hub = hub.lock().await;
        if !hub.pages.contains_key(target) {
            return false;
        }
        hub.close_pages(&[target.to_string()], 0, &mut out)
    };
    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
    close_engine(hub, engine).await;
    true
}

/// `Target.createTarget`: an engine session with the page loaded, before
/// the reply — the client's first command on the new target finds a page.
async fn create_target(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    // Every field is read before any value is looked at, as Chrome reads them.
    let url = string(params, "url")?;
    validate_target_url(url)?;
    kinds(
        params,
        &[
            ("width", Kind::Integer),
            ("height", Kind::Integer),
            ("left", Kind::Integer),
            ("top", Kind::Integer),
            ("windowState", Kind::Text),
            ("browserContextId", Kind::Text),
            ("newWindow", Kind::Bool),
            ("background", Kind::Bool),
            ("forTab", Kind::Bool),
        ],
    )?;
    let init_window = super::window::WindowInit {
        left: optional_integer(params, "left")?,
        top: optional_integer(params, "top")?,
        width: optional_integer(params, "width")?
            .map(super::window::validate_window_dim)
            .transpose()?,
        height: optional_integer(params, "height")?
            .map(super::window::validate_window_dim)
            .transpose()?,
        window_state: optional_string(params, "windowState")?
            .map(super::window::parse_window_state)
            .transpose()?,
    };
    let new_window = optional_boolean(params, "newWindow")?.unwrap_or(false);
    let context = optional_string(params, "browserContextId")?.unwrap_or(CONTEXT_ID);
    let background = optional_boolean(params, "background")?.unwrap_or(false);
    let for_tab = optional_boolean(params, "forTab")?.unwrap_or(false);
    let (_page_slot_guard, context_jar, context_cache, context_proxy) = {
        let mut hub = hub.lock().await;
        let Some(slot_guard) = hub.reserve_page_slot(MAX_CDP_PAGES) else {
            return Err(Failure::from("Maximum number of targets reached"));
        };
        if context != CONTEXT_ID && !hub.contexts.contains(context) {
            // Chrome 158 (`bctx2-probe.cjs`): the refusal is a plain
            // protocol error, spelt exactly so.
            return Err(Failure::from(format!(
                "Failed to find browser context with id {context}"
            )));
        }
        let jar = hub
            .context_jars
            .entry(context.to_string())
            .or_insert_with(|| std::sync::Arc::new(diting::diting_net::CookieJar::new()))
            .clone();
        let cache = hub
            .context_caches
            .entry(context.to_string())
            .or_insert_with(|| std::sync::Arc::new(diting::diting_net::HttpCache::new()))
            .clone();
        (
            slot_guard,
            Some(jar),
            cache,
            hub.context_proxies.get(context).cloned(),
        )
    };
    let requested_url = if url.is_empty() { "about:blank" } else { url };
    let storage_partition = if context == CONTEXT_ID {
        format!("cdp:{client}:{context}")
    } else {
        format!("cdp:ctx:{context}")
    };
    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some(requested_url),
            context_jar,
            Some(context_cache),
            Some(storage_partition),
            context_proxy,
        )
    };
    let nav = send_command(&engine, |reply| SessionCommand::InitialNavigation { reply }).await;
    let (mut url, title) = match nav {
        Ok(resp) => (resp.url, resp.title.unwrap_or_default()),
        Err(err) => {
            close_session_and_wait(&engine).await;
            return Err(session_msg(err).into());
        }
    };
    if let Some(frag) = requested_url.strip_prefix("about:blank#") {
        let frag_lit = serde_json::to_string(&format!("#{frag}")).unwrap_or_else(|_| "\"\"".into());
        let _ = send_command(&engine, |reply| SessionCommand::Eval {
            script: format!("try {{ location.hash = {frag_lit}; }} catch (e) {{}}"),
            timeout_ms: Some(1000),
            reply,
        })
        .await;
        url = requested_url.to_string();
    }
    // Keep `about:blank` targets on the deferred blank realm: `add_preload_script`
    // stores these hooks so they run automatically on first JS touch
    // (`materialize_deferred_realm`) or on the next navigation, avoiding an eager
    // V8 Isolate at boot or on blank `Target.createTarget`.
    let run_init_now = !requested_url.trim().eq_ignore_ascii_case("about:blank");
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_ti_natives".to_string(),
            source: super::text_input::TEXT_INPUT_NATIVES_JS.to_string(),
            run_immediately: run_init_now,
        },
        reply,
    })
    .await;
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_popup_hook".to_string(),
            source: super::popup::hook_js(),
            run_immediately: run_init_now,
        },
        reply,
    })
    .await;
    let base_ctx = {
        let mut g = hub.lock().await;
        let b = g.next_page_ctx_base + 1;
        g.next_page_ctx_base += 1000;
        b
    };
    let page = PageSlot {
        owner: client,
        target_id: new_id(),
        engine_session: engine,
        context: context.to_string(),
        url,
        unreachable_url: None,
        opener_id: None,
        opener_frame_id: None,
        can_access_opener: false,
        pending_popup_url: None,
        title,
        loader: 1,
        announced: std::collections::HashSet::new(),
        announced_order: std::collections::VecDeque::new(),
        request_extra_announced: std::collections::HashSet::new(),
        response_extra_announced: std::collections::HashSet::new(),
        announced_req_hops: std::collections::HashMap::new(),
        announced_req_extra_hops: std::collections::HashMap::new(),
        announced_resp_extra_hops: std::collections::HashMap::new(),
        doc_rows: std::collections::HashMap::new(),
        fetch: None,
        dialog: None,
        extra_headers: std::collections::HashMap::new(),
        // The main world is there from the start, as in Chrome: a context
        // id names it before any session turns `Runtime` on.
        next_ctx: base_ctx + 1,
        dom_next: 1,
        worlds: vec![World {
            id: base_ctx,
            name: None,
            frame_id: None,
            owner_session: None,
        }],
        child_frames: Vec::new(),
        bindings: std::collections::HashMap::new(),
        init_scripts: Vec::new(),
        init_worlds: Vec::new(),
        init_world_scripts: Vec::new(),
        native_intl: None,
        history_id_base: super::hub::alloc_history_id_base(),
        history_meta: super::history_meta::HistoryMeta::default(),
        object_groups: std::collections::HashMap::new(),
        object_frames: std::collections::HashMap::new(),
        dom_front_pushed: false,
        io_streams: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        ignore_input_events: false,
        intercept_file_chooser: false,
        v8_inspector: None,
        main_csp: None,
        csp_issue_emitted: false,
        audit_issues: Vec::new(),
        manifest_cache: None,
        geolocation_script_id: None,
        file_chooser_script_id: None,
        touch_active: false,
        pending_xhr_hints: std::sync::Mutex::new(std::collections::VecDeque::new()),
        push_tx: None,
        mime_type: "text/html".to_string(),
        deferred_load_loader: None,
        parser_tail_loader: None,
        pause_kind: std::sync::Arc::new(std::sync::Mutex::new(None)),
        paused_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        resumed_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        log_entries: std::sync::Mutex::new(Vec::new()),
        binding_nonce: uuid::Uuid::new_v4().simple().to_string(),
    };
    let mut page = page;
    page.push_tx =
        super::push::follow(hub.clone(), page.target_id.clone(), &page.engine_session).await;
    let mut out = Out::default();
    let hub_shared = hub.clone();
    let mut hub = hub.lock().await;
    if context != CONTEXT_ID && !hub.contexts.contains(context) {
        let dead_engine = page.engine_session.clone();
        drop(hub);
        close_session_and_wait(&dead_engine).await;
        return Err(Failure::from(format!(
            "Failed to find browser context with id {context}"
        )));
    }
    let committed_real_url = !page.url.is_empty() && page.url != "about:blank";
    let info = info_of(&hub, &page);
    for to in hub.discover_targets() {
        super::deliver(
            &hub,
            &mut out,
            client,
            to.clone(),
            "Target.targetCreated",
            json!({ "targetInfo": info }),
        );
        if committed_real_url {
            super::deliver(
                &hub,
                &mut out,
                client,
                to,
                "Target.targetInfoChanged",
                json!({ "targetInfo": info }),
            );
        }
    }
    let target_id = page.target_id.clone();
    let new_engine = page.engine_session.clone();
    let (_, win_bounds, sync_win_vp) =
        hub.windows
            .bind_target(&target_id, context, new_window, init_window);
    hub.pages.insert(target_id.clone(), page);
    let prev_active_engine = if !background && client != 0 {
        let prev = hub.active_target.replace(target_id.clone());
        hub.activation_order.retain(|id| id != &target_id);
        hub.activation_order.push(target_id.clone());
        prev.as_deref()
            .filter(|p| *p != target_id.as_str())
            .and_then(|p| {
                let sc: Vec<(u64, Option<String>)> = hub
                    .sessions
                    .values()
                    .filter(|s| s.on(p) && s.screencast_on)
                    .map(|s| (s.client, hub.level(Some(s.id.as_str()))))
                    .collect();
                for to in sc {
                    super::deliver(
                        &hub,
                        &mut out,
                        client,
                        to,
                        "Page.screencastVisibilityChanged",
                        json!({ "visible": false }),
                    );
                }
                hub.pages.get(p).map(|pg| pg.engine_session.clone())
            })
    } else if hub.active_target.is_none() && !background {
        hub.active_target = Some(target_id.clone());
        hub.activation_order.retain(|id| id != &target_id);
        hub.activation_order.push(target_id.clone());
        None
    } else {
        None
    };
    let auto_clients: Vec<(u64, bool, bool)> = hub
        .clients
        .iter()
        .filter(|(_, slot)| slot.auto_attach)
        .map(|(cid, slot)| (*cid, slot.auto_attach_tabs, slot.wait_debugger))
        .collect();
    for (ac, wants_tabs, waiting) in auto_clients {
        let parent = if ac == client { session } else { None };
        if wants_tabs {
            if ac == client {
                attach_tab(&mut hub, &target_id, ac, parent, true, waiting, &mut out)?;
            }
        } else {
            hub.attach_page_from(&target_id, client, ac, parent, true, waiting, &mut out)?;
        }
    }
    drop(hub);
    if sync_win_vp {
        super::window::sync_engine_viewport(&new_engine, win_bounds.width, win_bounds.height).await;
    }
    if background {
        set_page_visibility(&new_engine, false).await;
    } else if let Some(prev_eng) = prev_active_engine {
        set_page_visibility(&prev_eng, false).await;
    }
    super::trace::maybe_start_page_profiler(&hub_shared, &target_id).await;
    let wire_target_id = if for_tab {
        format!("tab-{target_id}")
    } else {
        target_id
    };
    out.frames
        .push(ok(id, session, json!({ "targetId": wire_target_id })));
    Ok(out)
}

/// `Target.attachToTarget`: a new session every time, announced on the
/// level it was asked from, before the reply.
async fn attach_target(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let target = string(params, "targetId")?;
    let flat = optional_boolean(params, "flatten")?.unwrap_or(true);
    if target == browser_id() {
        return attach_browser(hub, client, id, session).await;
    }
    let mut hub = hub.lock().await;
    if hub.sessions.len() >= MAX_CDP_SESSIONS {
        return Err(Failure::from("Maximum number of sessions reached"));
    }
    let mut out = Out::default();
    let new = if let Some(page_tid) = target.strip_prefix("tab-") {
        attach_tab(&mut hub, page_tid, client, session, false, false, &mut out)?
    } else if hub.workers.contains_key(target) {
        super::workers::attach_worker_explicit(&mut hub, target, client, session, flat, &mut out)?
    } else {
        hub.attach_page(target, client, session, false, false, &mut out)?
    };
    if let Some(slot) = hub.sessions.get_mut(&new) {
        slot.flat = flat;
    }
    out.frames
        .push(ok(id, session, json!({ "sessionId": new })));
    Ok(out)
}

/// `Target.sendMessageToTarget`: dispatch a CDP command encoded as JSON string
/// to a non-flattened (or flattened) attached session and wrap replies/events
/// in `Target.receivedMessageFromTarget`.
async fn send_message_to_target(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let message = string(params, "message")?.to_string();
    if message.len() > MAX_TARGET_MESSAGE_BYTES {
        return Err(invalid("Message exceeds maximum size"));
    }
    let depth = SEND_MESSAGE_DEPTH.try_with(|d| d.get()).unwrap_or(0);
    if depth >= MAX_SEND_MESSAGE_DEPTH {
        return Err(invalid("Nested Target.sendMessageToTarget depth exceeded"));
    }
    let named_session = optional_string(params, "sessionId")?.map(str::to_string);
    let named_target = optional_string(params, "targetId")?.map(str::to_string);
    let (target_session, target_tid, parent_level) = {
        let guard = hub.lock().await;
        let slot = match (named_session.as_deref(), named_target.as_deref()) {
            (Some(sid), _) => guard
                .sessions
                .get(sid)
                .filter(|s| s.client == client)
                .ok_or_else(|| invalid("No session with given id"))?,
            (None, Some(tid)) => guard
                .sessions
                .values()
                .find(|s| s.client == client && s.on(tid))
                .ok_or_else(|| invalid("No session for given target id"))?,
            (None, None) => return Err(invalid("Either sessionId or targetId must be specified")),
        };
        (
            slot.id.clone(),
            slot.attached.id().to_string(),
            guard.level(session),
        )
    };
    let inner_out = match super::envelope::read(&message) {
        Ok(frame) => {
            match SEND_MESSAGE_DEPTH
                .scope(
                    std::cell::Cell::new(depth + 1),
                    Box::pin(super::dispatch_method(
                        hub,
                        client,
                        &frame.id,
                        Some(&target_session),
                        &frame.method,
                        &frame.params,
                    )),
                )
                .await
            {
                Ok(out) => out,
                Err(Failure::NotFound(m)) => Out::from_frames(vec![super::fail(
                    &frame.id,
                    None,
                    -32601,
                    &format!("'{m}' wasn't found"),
                )]),
                Err(Failure::Invalid(msg)) => {
                    Out::from_frames(vec![super::fail(&frame.id, None, -32602, &msg)])
                }
                Err(Failure::Refused(msg)) => {
                    Out::from_frames(vec![super::fail(&frame.id, None, -32000, &msg)])
                }
                Err(Failure::Internal(msg)) => {
                    Out::from_frames(vec![super::fail(&frame.id, None, -32603, &msg)])
                }
                Err(Failure::UnknownSession) => Out::from_frames(vec![super::fail(
                    &frame.id,
                    None,
                    -32001,
                    super::UNKNOWN_SESSION,
                )]),
            }
        }
        Err(err_out) => err_out,
    };
    let mut out = Out::from_frames(vec![ok(id, session, json!({}))]);
    out.spill = inner_out.spill;
    for raw in inner_out.frames {
        // Avoid double-wrapping frames that `deliver()` already wrapped.
        let already_wrapped = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| {
                v.get("method")
                    .and_then(Value::as_str)
                    .map(|m| m == "Target.receivedMessageFromTarget")
            })
            .unwrap_or(false);
        if already_wrapped {
            out.frames.push(raw);
            continue;
        }
        let cleaned = match serde_json::from_str::<Value>(&raw) {
            Ok(mut v) => {
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("sessionId");
                }
                v.to_string()
            }
            Err(_) => raw,
        };
        out.frames.push(event(
            parent_level.as_deref(),
            "Target.receivedMessageFromTarget",
            json!({
                "sessionId": target_session,
                "message": cleaned,
                "targetId": target_tid,
            }),
        ));
    }
    Ok(out)
}

/// `Target.attachToBrowserTarget`: a session on the browser, for browser
/// domains from under a session. Chrome gives each one a target id of its
/// own.
async fn attach_browser(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
) -> Result<Out, Failure> {
    let mut hub = hub.lock().await;
    if hub.sessions.len() >= MAX_CDP_SESSIONS {
        return Err(Failure::from("Maximum number of sessions reached"));
    }
    let level = hub.level(session);
    let slot = SessionSlot::new(client, Attached::Browser(new_id()), session, false, false);
    let mut out = Out::default();
    out.frames.push(event(
        level.as_deref(),
        "Target.attachedToTarget",
        json!({
            "sessionId": slot.id,
            "waitingForDebugger": false,
            "targetInfo": browser_info(slot.attached.id()),
        }),
    ));
    out.frames
        .push(ok(id, session, json!({ "sessionId": slot.id })));
    hub.sessions.insert(slot.id.clone(), slot);
    Ok(out)
}

/// `Target.detachFromTarget` at any level. A session is named, or a target —
/// which means the one session this level has on it. Only the sessions
/// attached on the asking level are on the table: the root's at the root, a
/// session's own under it. A session cannot take itself, and a page
/// websocket's root level is never taken.
async fn detach(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    const METHOD: &str = "Target.detachFromTarget";
    let mut hub = hub.lock().await;
    let level = hub.level(session);
    // This socket's sessions, attached on the asking level, on `target`.
    let on_table = |target: Option<&str>| {
        hub.sessions
            .values()
            .filter(|slot| {
                slot.client == client
                    && !slot.home
                    && hub.level(slot.parent.as_deref()) == level
                    && target.is_none_or(|target| slot.on(target))
            })
            .map(|slot| slot.id.clone())
            .collect::<Vec<String>>()
    };
    let named = match (
        optional_string(params, "sessionId")?,
        optional_string(params, "targetId")?,
    ) {
        (Some(named), _) => {
            if !on_table(None).iter().any(|id| id == named) {
                return Err(invalid("No session with given id"));
            }
            named.to_string()
        }
        (None, Some(target)) => match on_table(Some(target)).as_slice() {
            [one] => one.clone(),
            [] => return Err(invalid("No session for given target id")),
            // Chrome's words: which one is not this command's to guess.
            _ => return Err(format!("{METHOD}: Multiple sessions attached, specify id.").into()),
        },
        (None, None) => return Err(invalid("Session id must be specified")),
    };
    let mut out = Out::default();
    let cleanups = hub.detach(&named, client, &mut out);
    drop(hub);
    super::apply_detach_emulation_cleanups(cleanups).await;
    out.frames.push(ok(id, session, json!({})));
    Ok(out)
}

/// `Target.closeTarget`, and `Page.close` for the session's own page. The
/// page goes, every session on it with it.
async fn close_target(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    target: &str,
    reply: Value,
) -> Result<Out, Failure> {
    let mut out = Out::default();
    let owned = {
        let hub = hub.lock().await;
        hub.owns(client, session, target)
    };
    if !owned {
        return Err(invalid("No target with given id found"));
    }
    super::trace::maybe_harvest_page_profiler(&hub, target).await;
    let (engine, next_active_engine) = {
        let mut hub = hub.lock().await;
        if !hub.owns(client, session, target) {
            return Err(invalid("No target with given id found"));
        }
        // A page websocket on the page it closed is closed too.
        out.close_socket = session.is_some_and(|session| {
            hub.sessions
                .get(session)
                .is_some_and(|slot| slot.home && slot.on(target))
        });
        let was_active = hub.active_target.as_deref() == Some(target);
        let closed = hub.close_pages(&[target.to_string()], client, &mut out);
        let next_eng = if was_active {
            hub.active_target
                .as_ref()
                .and_then(|tid| hub.pages.get(tid))
                .map(|p| p.engine_session.clone())
        } else {
            None
        };
        (closed, next_eng)
    };
    close_engine(hub, engine).await;
    if let Some(eng) = next_active_engine {
        set_page_visibility(&eng, true).await;
    }
    out.frames.push(ok(id, session, reply));
    Ok(out)
}

/// `Page.close`: the page the session is on.
pub(super) async fn close_page(hub: SharedHub, id: &Value, session: &str) -> Result<Out, Failure> {
    let (client, target) = {
        let hub = hub.lock().await;
        let slot = hub
            .sessions
            .get(session)
            .ok_or_else(|| no_session(session))?;
        (slot.client, slot.attached.id().to_string())
    };
    close_target(hub.clone(), client, id, Some(session), &target, json!({})).await
}

/// `Browser.close`: this socket's pages, then the socket. Chrome would
/// close the whole browser; the pages of other sockets are theirs to close.
async fn close_browser(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
) -> Result<Out, Failure> {
    let mut out = Out::default();
    let engine = {
        let mut hub = hub.lock().await;
        let owned = hub.owned(client);
        hub.close_pages(&owned, client, &mut out)
    };
    close_engine(hub, engine).await;
    out.frames.push(ok(id, session, json!({})));
    out.close_socket = true;
    Ok(out)
}

/// `Page.navigate`. The page is loaded before the reply — as a navigation
/// that has committed is in Chrome (`about:blank`, `data:`), and the
/// sessions that asked for `Page` events hear the whole round first. A URL
/// that does not stand on its own is a protocol error before the page is
/// touched: Chrome resolves nothing against the page's URL either.
/// `Page.enable`, `Page.disable` and `Page.setLifecycleEventsEnabled`: a
/// switch on this session alone.
pub(super) async fn page_switch(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // `Page.setLifecycleEventsEnabled` reads its switch before anything moves.
    let lifecycle_flag = (method == "Page.setLifecycleEventsEnabled")
        .then(|| boolean(params, "enabled"))
        .transpose()?;
    let mut out = Out::default();
    {
        let mut guard = hub.lock().await;
        let (was_lifecycle, was_waiting) = guard
            .sessions
            .get(session)
            .map(|slot| (slot.lifecycle_on, slot.waiting_for_debugger))
            .unwrap_or((false, false));
        let slot = guard
            .sessions
            .get_mut(session)
            .ok_or_else(|| no_session(session))?;
        match method {
            "Page.enable" => slot.page_on = true,
            "Page.disable" => slot.page_on = false,
            "Log.enable" => slot.log_on = true,
            "Log.disable" => slot.log_on = false,
            "Audits.enable" => slot.audits_on = true,
            "Audits.disable" => slot.audits_on = false,
            _ => slot.lifecycle_on = lifecycle_flag.unwrap_or(false),
        }
        if lifecycle_flag == Some(true) && !was_lifecycle && !was_waiting {
            let local = local_of(&guard, session);
            if let Ok(page) = page_of(&guard, session) {
                let ts = now_secs();
                let loader = loader_of(page);
                let fid = page.target_id.clone();
                let is_this = |slot: &SessionSlot| slot.id == session;
                for name in ["init", "DOMContentLoaded", "load"] {
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &fid,
                        is_this,
                        "Page.lifecycleEvent",
                        || lifecycle(&fid, &loader, name, ts),
                    );
                }
            }
        }
    }
    if matches!(method, "Page.enable" | "Page.disable") {
        super::dialog::sync_arm(&hub, session).await;
    }
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// `Runtime.runIfWaitingForDebugger`: clears the session's `waiting_for_debugger`
/// flag and, if the target was created with a non-blank initial URL while
/// `waitForDebuggerOnStart` was armed, emits the already-loaded document's
/// lifecycle events so handshake clients waiting on `Page.lifecycleEvent(load)`
/// observe completion immediately.
pub(super) async fn run_if_waiting(
    hub: SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let mut out = Out::default();
    let mut deferred_popup_nav: Option<(String, String)> = None;
    {
        let mut guard = hub.lock().await;
        let was_waiting = guard
            .sessions
            .get_mut(session)
            .map(|slot| std::mem::replace(&mut slot.waiting_for_debugger, false))
            .unwrap_or(false);
        if was_waiting {
            let local = local_of(&guard, session);
            if let Ok(page) = page_of_mut(&mut guard, session) {
                if let Some(url) = page.pending_popup_url.take() {
                    deferred_popup_nav = Some((page.target_id.clone(), url));
                }
            }
            if deferred_popup_nav.is_none() {
                if let Ok(page) = page_of(&guard, session) {
                    if !page.url.is_empty() && page.url != "about:blank" {
                        let ts = now_secs();
                        let loader = loader_of(page);
                        let fid = page.target_id.clone();
                        let is_this = |slot: &SessionSlot| slot.id == session;
                        let page_on = |slot: &SessionSlot| is_this(slot) && slot.page_on;
                        let life_on = |slot: &SessionSlot| is_this(slot) && slot.lifecycle_on;
                        for name in ["init", "DOMContentLoaded", "load"] {
                            to_sessions(
                                &guard,
                                &mut out,
                                local,
                                &fid,
                                life_on,
                                "Page.lifecycleEvent",
                                || lifecycle(&fid, &loader, name, ts),
                            );
                        }
                        to_sessions(
                            &guard,
                            &mut out,
                            local,
                            &fid,
                            page_on,
                            "Page.domContentEventFired",
                            || json!({ "timestamp": ts }),
                        );
                        to_sessions(
                            &guard,
                            &mut out,
                            local,
                            &fid,
                            page_on,
                            "Page.loadEventFired",
                            || json!({ "timestamp": ts }),
                        );
                    }
                }
            }
        }
    }
    if let Some((tid, url)) = deferred_popup_nav {
        super::navigation::navigate_target_bg(hub.clone(), tid, url).await;
    }
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

/// `Runtime.enable`: the page's worlds are announced to this session —
/// each time it is enabled after a disable, never on a repeat.
pub(super) async fn runtime_enable(
    hub: SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let mut hub = hub.lock().await;
    let slot = hub
        .sessions
        .get_mut(session)
        .ok_or_else(|| no_session(session))?;
    // Chrome hears nothing from a repeat: the worlds are announced when
    // the domain turns on.
    let turned_on = !slot.runtime_on;
    slot.runtime_on = true;
    let page = page_of(&hub, session)?;
    let engine = page.engine_session.clone();
    let worlds = if turned_on {
        page.worlds
            .iter()
            .filter(|w| w.owner_session.as_deref().is_none_or(|o| o == session))
            .map(|world| {
                event(
                    Some(session),
                    "Runtime.executionContextCreated",
                    context_of(page, world),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    drop(hub);
    if turned_on {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_cdp_cargs".to_string(),
                source: "globalThis.__diting_cdp_cargs = true;".to_string(),
                run_immediately: true,
            },
            reply,
        })
        .await;
    }
    let mut out = Out::from_frames(worlds);
    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

pub(super) async fn runtime_disable(
    hub: SharedHub,
    id: &Value,
    session: &str,
) -> Result<Out, Failure> {
    let mut hub = hub.lock().await;
    hub.sessions
        .get_mut(session)
        .ok_or_else(|| no_session(session))?
        .runtime_on = false;
    Ok(super::ack(id, session))
}

pub(super) use super::frames::{create_world, renew_worlds};

fn browser_info(target: &str) -> Value {
    json!({
        "targetId": target,
        "type": "browser",
        "title": "",
        "url": "",
        "attached": true,
        "canAccessOpener": false,
    })
}

/// The session was there when the command arrived and is gone now: its
/// page or socket closed while the command ran.
fn no_session(session: &str) -> String {
    format!("no such session {session}")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn has_live_js(engine: &str) -> bool {
        !matches!(
            send_command(engine, |reply| SessionCommand::StartWorkerEval {
                wid: "__probe__".to_string(),
                expr: String::new(),
                is_call: false,
                args_json: "[]".to_string(),
                await_promise: false,
                reply,
            })
            .await,
            Err(err) if err.to_string() == "Page has no live JS runtime"
        )
    }

    #[tokio::test]
    async fn lazy_initial_page_seeds_once_without_eager_v8_isolate() {
        let hub: SharedHub = std::sync::Arc::new(tokio::sync::Mutex::new(Hub::default()));
        let gate = tokio::sync::OnceCell::new();

        assert!(hub.lock().await.pages.is_empty());
        ensure_initial_page(&hub, Some(&gate)).await;

        let (tid, engine, url) = {
            let guard = hub.lock().await;
            assert_eq!(guard.pages.len(), 1);
            let page = guard.pages.values().next().unwrap();
            (
                page.target_id.clone(),
                page.engine_session.clone(),
                page.url.clone(),
            )
        };
        assert_eq!(url, "about:blank");
        assert!(
            !has_live_js(&engine).await,
            "seeded about:blank target must not eagerly materialize a V8 isolate"
        );

        // Repeat calls do not seed a second page, and closing the page does
        // not cause a future access to re-seed it.
        ensure_initial_page(&hub, Some(&gate)).await;
        assert_eq!(hub.lock().await.pages.len(), 1);
        assert!(close_http_target(hub.clone(), &tid).await);
        assert!(hub.lock().await.pages.is_empty());
        ensure_initial_page(&hub, Some(&gate)).await;
        assert!(hub.lock().await.pages.is_empty());
    }

    #[tokio::test]
    async fn blank_create_target_defers_v8_and_runs_init_hooks_on_first_eval() {
        let hub: SharedHub = std::sync::Arc::new(tokio::sync::Mutex::new(Hub::default()));
        let tid = create_http_target(hub.clone(), "about:blank")
            .await
            .expect("create blank target");
        let engine = hub.lock().await.pages[&tid].engine_session.clone();
        assert!(
            !has_live_js(&engine).await,
            "blank createTarget must keep deferred blank realm until JS runs"
        );

        let hooks_ready = send_command(&engine, |reply| SessionCommand::Eval {
            script: "typeof globalThis.__diting_ti_cap === 'function' && globalThis.__diting_popup_hooked === true".to_string(),
            timeout_ms: Some(5000),
            reply,
        })
        .await
        .expect("eval materializes deferred realm");
        assert_eq!(hooks_ready, json!(true));
        assert!(has_live_js(&engine).await);

        assert!(close_http_target(hub, &tid).await);
    }
}
