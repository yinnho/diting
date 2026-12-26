//! CDP session detach and page close cleanup helpers split out of `cdp/hub.rs`.

use std::collections::HashMap;

use serde_json::json;

use super::hub::{Attached, Hub, SessionSlot};
use super::{Out, deliver, info_of};

pub(super) struct DetachCleanup {
    pub engine: String,
    pub v8_inspector: Option<crate::session::InspectorHandle>,
    pub disconnect_inspector_sessions: Vec<String>,
    pub dom_dbg_sync: Option<(serde_json::Value, bool, bool)>,
    pub clear_locale: bool,
    pub clear_tz: bool,
    pub remove_init_scripts: Vec<String>,
    pub remove_bindings: Vec<String>,
    pub dispose_iso_worlds: Vec<i64>,
    pub disarm_fetch: bool,
    pub pending_fetch: Option<
        std::sync::Arc<
            tokio::sync::Mutex<HashMap<String, diting::diting_js::ops::InterceptedRequest>>,
        >,
    >,
    pub blocked_urls: Option<Vec<String>>,
    pub extra_headers: Option<HashMap<String, String>>,
    pub cache_disabled: Option<bool>,
    pub ua_override: Option<serde_json::Value>,
    pub device_metrics: Option<Option<serde_json::Value>>,
    pub scrollbars_hidden: Option<bool>,
}

pub(super) async fn apply_detach_cleanups(cleanups: Vec<DetachCleanup>) {
    for c in cleanups {
        super::inspector_v8::disconnect_sessions(
            &c.engine,
            c.v8_inspector.as_ref(),
            &c.disconnect_inspector_sessions,
        )
        .await;
        if let Some((cfg, has_any, has_pers)) = c.dom_dbg_sync {
            super::dom_debugger::sync_engine(&c.engine, &cfg, has_any, has_pers).await;
        }
        if let Some(pending) = c.pending_fetch {
            pending.lock().await.clear();
        }
        if c.disarm_fetch {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::FetchIntercept { tx: None },
                    reply,
                }
            })
            .await;
        }
        for eng_id in c.remove_init_scripts {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::RemoveInitScript { identifier: eng_id },
                    reply,
                }
            })
            .await;
        }
        for bname in c.remove_bindings {
            if let Ok(lit) = serde_json::to_string(&bname) {
                let js = format!(
                    "(function(){{\
                        delete globalThis[{lit}];\
                        if (globalThis.__diting_bindings) delete globalThis.__diting_bindings[{lit}];\
                        if (globalThis.__diting_live_bindings) delete globalThis.__diting_live_bindings[{lit}];\
                        var __gw = globalThis.__diting_cdp && globalThis.__diting_cdp.iso_worlds;\
                        if (__gw) {{ for (var __k in __gw) {{ try {{ delete __gw[__k][{lit}]; }} catch (e) {{}} }} }}\
                    }})()"
                );
                let _ = crate::session::send_command(&c.engine, |reply| {
                    crate::session::SessionCommand::EvalRemotePrivileged {
                        script: js,
                        await_promise: false,
                        return_by_value: true,
                        timeout_ms: Some(1500),
                        reply,
                    }
                })
                .await;
            }
        }
        if !c.dispose_iso_worlds.is_empty() {
            let ids_lit =
                serde_json::to_string(&c.dispose_iso_worlds).unwrap_or_else(|_| "[]".into());
            let js = format!(
                "(function(){{\
                    var __c = globalThis.__diting_cdp;\
                    var __gw = __c && __c.iso_worlds;\
                    var __wm = globalThis.__diting_iso_inits;\
                    var __ids = {ids_lit};\
                    for (var i = 0; i < __ids.length; i++) {{\
                        var wid = __ids[i];\
                        if (__c && typeof __c.disposeIsolatedWorld === 'function') {{\
                            try {{ __c.disposeIsolatedWorld(wid); }} catch (e) {{}}\
                        }}\
                        if (__gw) {{ try {{ delete __gw[wid]; }} catch (e) {{}} }}\
                        if (__wm) {{ try {{ delete __wm[wid]; }} catch (e) {{}} }}\
                    }}\
                }})()"
            );
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::EvalRemotePrivileged {
                    script: js,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: Some(1500),
                    reply,
                }
            })
            .await;
        }
        if let Some(disabled) = c.cache_disabled {
            let _ = super::emulation::page_run(
                &c.engine,
                "Network.setCacheDisabled",
                &json!({ "cacheDisabled": disabled }),
            )
            .await;
        }
        if let Some(ua_params) = c.ua_override {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setUserAgentOverride",
                &ua_params,
            )
            .await;
        }
        if let Some(metrics_opt) = c.device_metrics {
            let _ = match metrics_opt {
                Some(params) => {
                    super::emulation::emulate_run(
                        &c.engine,
                        "Emulation.setDeviceMetricsOverride",
                        &params,
                    )
                    .await
                }
                None => {
                    super::emulation::emulate_run(
                        &c.engine,
                        "Emulation.clearDeviceMetricsOverride",
                        &json!({}),
                    )
                    .await
                }
            };
        }
        if let Some(hidden) = c.scrollbars_hidden {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setScrollbarsHidden",
                &json!({ "hidden": hidden }),
            )
            .await;
        }
        if let Some(urls) = c.blocked_urls {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::BlockedUrls { urls },
                    reply,
                }
            })
            .await;
        }
        if let Some(headers) = c.extra_headers {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::ExtraHeaders { headers },
                    reply,
                }
            })
            .await;
        }
        if c.clear_locale {
            let _ =
                super::emulation::emulate_run(&c.engine, "Emulation.setLocaleOverride", &json!({}))
                    .await;
        }
        if c.clear_tz {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setTimezoneOverride",
                &json!({ "timezoneId": "" }),
            )
            .await;
        }
    }
}

impl Hub {
    pub(super) fn detach(
        &mut self,
        session: &str,
        local: u64,
        out: &mut Out,
    ) -> Vec<DetachCleanup> {
        let Some(slot) = self.sessions.remove(session) else {
            return Vec::new();
        };
        let mut removed = vec![slot.clone()];
        // A page websocket's root level was never attached: nothing to hear
        // that it is gone, and its id leaves the bridge in no frame.
        if !slot.home {
            let to = self.parent_level(&slot);
            let wire_tid = match &slot.attached {
                Attached::Tab(t) => format!("tab-{t}"),
                other => other.id().to_string(),
            };
            deliver(
                self,
                out,
                local,
                to,
                "Target.detachedFromTarget",
                json!({ "sessionId": slot.id, "targetId": wire_tid }),
            );
            let mut gone = vec![slot];
            while let Some(parent) = gone.pop() {
                let children: Vec<SessionSlot> = self
                    .sessions
                    .values()
                    .filter(|other| other.parent.as_deref() == Some(parent.id.as_str()))
                    .cloned()
                    .collect();
                for child in children {
                    self.sessions.remove(&child.id);
                    removed.push(child.clone());
                    gone.push(child);
                }
            }
        }
        let mut cleanups = Vec::new();
        for gone in removed {
            if self.recording.as_ref().is_some_and(|rec| {
                rec.owner() == gone.client
                    && rec.level_is(if gone.home {
                        None
                    } else {
                        Some(gone.id.as_str())
                    })
            }) && let Some(rec) = self.recording.take()
                && rec.is_cpu_profiler()
            {
                diting::diting_js::set_worker_cpu_profiler_active(false);
            }
            let target = match &gone.attached {
                Attached::Page(tid) | Attached::Tab(tid) => tid.clone(),
                Attached::Browser(_) | Attached::Worker(_) => continue,
            };
            if !self.pages.contains_key(&target) {
                continue;
            }
            let clear_locale = gone.owns_locale_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.owns_locale_override);
            let clear_tz = gone.owns_timezone_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.owns_timezone_override);
            let still_fetch = self.sessions.values().any(|s| s.on(&target) && s.fetch_on);
            let still_ignore_input = self
                .sessions
                .values()
                .any(|s| s.on(&target) && s.ignore_input_events);
            let mut remove_bindings = Vec::new();
            for bname in &gone.bindings {
                let still_bound = self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.bindings.contains(bname));
                if !still_bound {
                    remove_bindings.push(bname.clone());
                }
            }
            let blocked_urls = if gone.network_on && !gone.blocked_urls.is_empty() {
                Some(self.effective_blocked_urls(&target))
            } else {
                None
            };
            let extra_headers = if !gone.extra_headers.is_empty() {
                Some(self.effective_extra_headers(&target))
            } else {
                None
            };
            let cache_disabled = if gone.network_on && gone.cache_disabled {
                Some(self.effective_cache_disabled(&target))
            } else {
                None
            };
            let ua_override = if gone.ua_override.is_some() {
                Some(self.effective_ua_override(&target))
            } else {
                None
            };
            let device_metrics = if gone.device_metrics.is_some() {
                Some(self.effective_device_metrics(&target))
            } else {
                None
            };
            let scrollbars_hidden = if gone.scrollbars_hidden {
                Some(self.effective_scrollbars_hidden(&target))
            } else {
                None
            };
            let dom_dbg_sync = if !gone.dom_breakpoints.is_empty()
                || !gone.event_breakpoints.is_empty()
                || !gone.xhr_breakpoints.is_empty()
            {
                Some(super::dom_debugger::build_target_config(self, &target))
            } else {
                None
            };
            let mut remove_init_scripts = Vec::new();
            let mut dispose_iso_worlds = Vec::new();
            let mut disarm_fetch = false;
            let mut pending_fetch = None;
            let (engine, v8_inspector) = {
                let page = self.pages.get_mut(&target).expect("checked above");
                if let Some((_, has_any, has_pers)) = dom_dbg_sync {
                    let still_needs_cleanup = !has_any
                        && !has_pers
                        && crate::session::pause_eval::is_normal_paused(&page.engine_session);
                    page.dom_debugger_synced = has_any || has_pers || still_needs_cleanup;
                }
                page.ignore_input_events = still_ignore_input;
                if let Some(ref hdrs) = extra_headers {
                    page.extra_headers = hdrs.clone();
                }
                page.init_scripts.retain(|(owner, _, eng_id, _)| {
                    if owner == &gone.id {
                        remove_init_scripts.push(eng_id.clone());
                        false
                    } else {
                        true
                    }
                });
                page.init_worlds.retain(|(owner, _, _)| owner != &gone.id);
                page.init_world_scripts
                    .retain(|(owner, _, _, _)| owner != &gone.id);
                page.worlds.retain(|w| {
                    if w.owner_session.as_deref() == Some(gone.id.as_str()) {
                        if w.name.is_some() {
                            dispose_iso_worlds.push(w.id);
                        }
                        false
                    } else {
                        true
                    }
                });
                if !dispose_iso_worlds.is_empty() {
                    page.object_worlds
                        .retain(|_, wid| !dispose_iso_worlds.contains(wid));
                }
                for bname in &remove_bindings {
                    let bident = format!("__binding:{bname}");
                    page.bindings.remove(bname);
                    page.init_scripts
                        .retain(|(_, _, eng_id, _)| eng_id != &bident);
                    remove_init_scripts.push(bident);
                }
                if gone.fetch_on
                    && !still_fetch
                    && let Some(fslot) = page.fetch.take()
                {
                    disarm_fetch = true;
                    pending_fetch = Some(fslot.pending);
                }
                (page.engine_session.clone(), page.v8_inspector.clone())
            };
            let disconnect_inspector_sessions = if v8_inspector.is_some() {
                vec![gone.id.clone()]
            } else {
                Vec::new()
            };
            if !disconnect_inspector_sessions.is_empty()
                || dom_dbg_sync.is_some()
                || clear_locale
                || clear_tz
                || !remove_init_scripts.is_empty()
                || !remove_bindings.is_empty()
                || !dispose_iso_worlds.is_empty()
                || disarm_fetch
                || blocked_urls.is_some()
                || extra_headers.is_some()
                || cache_disabled.is_some()
                || ua_override.is_some()
                || device_metrics.is_some()
                || scrollbars_hidden.is_some()
            {
                cleanups.push(DetachCleanup {
                    engine,
                    v8_inspector,
                    disconnect_inspector_sessions,
                    dom_dbg_sync,
                    clear_locale,
                    clear_tz,
                    remove_init_scripts,
                    remove_bindings,
                    dispose_iso_worlds,
                    disarm_fetch,
                    pending_fetch,
                    blocked_urls,
                    extra_headers,
                    cache_disabled,
                    ua_override,
                    device_metrics,
                    scrollbars_hidden,
                });
            }
        }
        cleanups
    }

    /// Close pages. In Chrome's order: every session on one hears
    /// `Inspector.detached`, then the level each was attached on hears
    /// `Target.detachedFromTarget`, then an owner that asked to discover
    /// hears the page is no longer attached, and that it is gone. A page
    /// websocket on it is closed. `local` is the socket the command came in
    /// on. Engine sessions to close, once the lock is up.
    pub(super) fn close_pages(
        &mut self,
        targets: &[String],
        local: u64,
        out: &mut Out,
    ) -> Vec<String> {
        let mut engine = Vec::new();
        let mut closed_active = false;
        for target in targets {
            super::workers::destroy_page_workers(self, target, local, out);
            let Some(page) = self.pages.remove(target) else {
                continue;
            };
            self.windows.unbind_target(target);
            if let Ok(mut pk) = page.pause_kind.lock() {
                *pk = None;
            }
            page.resumed_notify.notify_waiters();
            self.popup_targets
                .retain(|(op, _), child| op != target && child != target);
            if self.active_target.as_deref() == Some(target.as_str()) {
                self.active_target = None;
                closed_active = true;
            }
            self.activation_order.retain(|id| id != target);
            // Clear live `openerId` on popups created by this target while
            // retaining `openerFrameId` (Chromium FrameTreeNode DevTools attribution).
            for child in self.pages.values_mut() {
                if child.opener_id.as_deref() == Some(target.as_str()) {
                    child.opener_id = None;
                }
            }
            engine.push(page.engine_session.clone());
            let sessions: Vec<SessionSlot> = self
                .sessions
                .values()
                .filter(|slot| slot.on(&page.target_id))
                .cloned()
                .collect();
            for slot in &sessions {
                let own = (slot.client, self.level(Some(slot.id.as_str())));
                deliver(
                    self,
                    out,
                    local,
                    own,
                    "Inspector.detached",
                    json!({ "reason": "target_closed" }),
                );
            }
            for slot in &sessions {
                self.sessions.remove(&slot.id);
                // A page websocket on a closed page is closed too, and hears
                // nothing more: it was never attached.
                if slot.home {
                    self.clients.remove(&slot.client);
                    continue;
                }
                let to = self.parent_level(slot);
                let wire_tid = match &slot.attached {
                    Attached::Tab(t) => format!("tab-{t}"),
                    _ => page.target_id.clone(),
                };
                deliver(
                    self,
                    out,
                    local,
                    to,
                    "Target.detachedFromTarget",
                    json!({ "sessionId": slot.id, "targetId": wire_tid }),
                );
            }
            // Every socket or browser session that asked to discover targets hears it go.
            for to in self.discover_targets() {
                deliver(
                    self,
                    out,
                    local,
                    to.clone(),
                    "Target.targetInfoChanged",
                    json!({ "targetInfo": info_of(self, &page) }),
                );
                deliver(
                    self,
                    out,
                    local,
                    to,
                    "Target.targetDestroyed",
                    json!({ "targetId": page.target_id }),
                );
            }
        }
        if closed_active {
            let next_opt = self
                .activation_order
                .iter()
                .rev()
                .find(|id| self.pages.contains_key(*id))
                .cloned()
                .or_else(|| self.pages.keys().next().cloned());
            if let Some(next_id) = next_opt {
                self.active_target = Some(next_id.clone());
                let screencasts: Vec<(u64, Option<String>)> = self
                    .sessions
                    .values()
                    .filter(|slot| slot.on(&next_id) && slot.screencast_on)
                    .map(|slot| (slot.client, self.level(Some(slot.id.as_str()))))
                    .collect();
                for to in screencasts {
                    deliver(
                        self,
                        out,
                        local,
                        to,
                        "Page.screencastVisibilityChanged",
                        json!({ "visible": true }),
                    );
                }
            }
        }
        engine
    }
}
