//! W3C WebDriver BiDi popup (`window.open`, `<a target="_blank">`,
//! `<form target="_blank">`), `window.close()`, and async DOM event actions.
//!
//! Zero `unsafe` (R3 face boundary). `BidiHub` is NEVER held across `.await`.

use serde_json::{Value, json};

use crate::session::{PageOp, SESSIONS, SessionCommand, send_command};

use super::hub::{
    BidiEngineCancelGuard, BidiHub, BidiQuotaGuard, MAX_BIDI_TOTAL_CONTEXTS,
    build_armed_context_slot, emit_event_locked, install_bidi_init_script_on_context,
    realm_info_json, resolve_user_context_jar, teardown_context_slot,
};

/// Asynchronous BiDi side-effect triggered by a DOM hook envelope
/// (`BIDI_EV_PREFIX`) and executed immediately after releasing `BidiHub`.
#[derive(Debug, Clone)]
pub(crate) enum BidiAsyncAction {
    OpenPopup {
        opener_id: String,
        popup_id: String,
        raw_url: String,
        resolved_url: String,
        features: String,
        from_target_blank: bool,
    },
    CloseContext {
        context_id: String,
    },
    DocCookieDefaultSameSite {
        context_id: String,
        domain: String,
        name: String,
        path: String,
    },
}

/// Parse window features string to determine whether a new client window
/// (`popup`, `width=...`, `height=...`) was requested.
pub(crate) fn features_request_new_window(features: &str) -> bool {
    for tok in features.split([',', ' ', '\t', ';']) {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let (k, v) = t
            .split_once('=')
            .map(|(a, b)| (a.trim(), Some(b.trim())))
            .unwrap_or((t, None));
        let kl = k.to_ascii_lowercase();
        if kl == "popup" {
            let off = v.is_some_and(|val| {
                matches!(val.to_ascii_lowercase().as_str(), "0" | "no" | "false")
            });
            if !off {
                return true;
            }
        } else if matches!(
            kl.as_str(),
            "width" | "height" | "innerwidth" | "innerheight"
        ) {
            return true;
        }
    }
    false
}

/// Return true if `raw_url` represents a planned navigation for W3C BiDi
/// `browsingContext.contextCreated` (`hasPlannedNavigation`).
pub(crate) fn has_planned_navigation_for_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let is_about_blank = trimmed.len() >= 11
        && trimmed.is_char_boundary(11)
        && trimmed[..11].eq_ignore_ascii_case("about:blank")
        && matches!(trimmed.as_bytes().get(11), None | Some(b'?') | Some(b'#'));
    !is_about_blank
}

/// Execute any queued [`BidiAsyncAction`] items outside `BidiHub` lock.
/// Boxed so recursive navigation (`finish_nav -> emit_console_calls ->
/// open_popup_context -> navigate_popup_url -> drive_nav`) breaks the opaque
/// `Send` cycle cleanly.
pub(crate) fn run_async_actions<'a>(
    hub: &'a BidiHub,
    sid: &'a str,
    actions: Vec<BidiAsyncAction>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        for action in actions {
            match action {
                BidiAsyncAction::OpenPopup {
                    opener_id,
                    popup_id,
                    raw_url,
                    resolved_url,
                    features,
                    from_target_blank,
                } => {
                    let _ = open_popup_context(
                        hub,
                        sid,
                        opener_id,
                        popup_id,
                        raw_url,
                        resolved_url,
                        features,
                        from_target_blank,
                    )
                    .await;
                }
                BidiAsyncAction::CloseContext { context_id } => {
                    let _ = super::lifecycle::close_bidi_context(hub, sid, &context_id).await;
                }
                BidiAsyncAction::DocCookieDefaultSameSite {
                    context_id,
                    domain,
                    name,
                    path,
                } => {
                    if let Ok((_, jar, _)) =
                        resolve_user_context_jar(hub, sid, None, Some(&context_id)).await
                    {
                        super::storage::mark_default_same_site_pub(
                            jar.isolation_id(),
                            &domain,
                            &name,
                            &path,
                            true,
                        );
                    }
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn open_popup_context(
    hub: &BidiHub,
    sid: &str,
    opener_id: String,
    popup_id: String,
    raw_url: String,
    resolved_url: String,
    features: String,
    from_target_blank: bool,
) -> Result<(), super::envelope::BidiError> {
    struct PopupPrep {
        _quota: BidiQuotaGuard,
        user_context: String,
        opener_top_id: String,
        client_window: String,
        cookie_jar: std::sync::Arc<diting::diting_net::CookieJar>,
        http_cache: std::sync::Arc<diting::diting_net::HttpCache>,
        origin_ctx: diting::SharedOriginContext,
        storage_partition: String,
        proxy: Option<String>,
        proxy_bypass: Option<String>,
        accept_insecure_certs: bool,
        cache_bypass: bool,
        has_intercepts: bool,
        init_scripts: Vec<(String, String, bool)>,
        extra_headers: std::collections::HashMap<String, String>,
    }

    let prep = {
        let guard = hub.lock().await;
        let Some(session) = guard.sessions.get(sid) else {
            return Ok(());
        };
        if session.contexts.contains_key(&popup_id) {
            return Ok(());
        }
        let opener_top_id = if session.contexts.contains_key(&opener_id) {
            opener_id.clone()
        } else if let Some(cf) = session.extras.child_frames.get(&opener_id) {
            cf.top_context_id.clone()
        } else {
            return Ok(());
        };
        let Some(opener_slot) = session.contexts.get(&opener_top_id) else {
            return Ok(());
        };
        let uc = opener_slot.user_context.clone();
        let Some(reg_key) = session.user_contexts.get(&uc) else {
            return Ok(());
        };
        let Some(iso) = guard.contexts_reg.get(reg_key) else {
            return Ok(());
        };
        let quota = BidiQuotaGuard::reserve_context(&guard)?;
        let opener_cw = if opener_slot.meta.client_window.is_empty() {
            opener_slot.context_id.clone()
        } else {
            opener_slot.meta.client_window.clone()
        };
        let client_window = if features_request_new_window(&features) {
            popup_id.clone()
        } else {
            opener_cw
        };
        let init_scripts: Vec<(String, String, bool)> = session
            .bidi_init_scripts
            .values()
            .filter(|sc| {
                sc.contexts.is_none()
                    && sc
                        .user_contexts
                        .as_ref()
                        .is_none_or(|ucs| ucs.iter().any(|u| u == &uc))
            })
            .map(|sc| (sc.id.clone(), sc.compiled_source.clone(), sc.needs_priv))
            .collect();
        let extra_headers =
            super::network::merge_extra_headers_for_slot(&session.extras, &popup_id, &uc);
        let accept_insecure_certs = session
            .extras
            .uc_accept_insecure
            .get(&uc)
            .copied()
            .unwrap_or(session.accept_insecure_certs);
        PopupPrep {
            _quota: quota,
            user_context: uc,
            opener_top_id,
            client_window,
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
            extra_headers,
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

    if send_command(&engine, |reply| SessionCommand::InitialNavigation { reply })
        .await
        .is_err()
    {
        return Ok(());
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
    if !prep.extra_headers.is_empty() {
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: PageOp::ExtraHeaders {
                headers: prep.extra_headers,
            },
            reply,
        })
        .await;
    }
    let _ = send_command(&engine, |reply| SessionCommand::Emulate {
        op: crate::session::EmulateOp::DeviceMetrics {
            width: 1280.0,
            height: 720.0,
            mobile: false,
            ratio: 1.0,
            panel: None,
            orientation: None,
        },
        reply,
    })
    .await;

    let mut installed_scripts = Vec::new();
    for (script_id, src, needs_priv) in prep.init_scripts {
        let pfx = if needs_priv {
            "__diting_bidi_preload"
        } else {
            "bidi"
        };
        let eng_script_id = format!("{pfx}:{script_id}:{popup_id}");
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
        popup_id.clone(),
        engine.clone(),
        &prep.user_context,
        prep.has_intercepts,
    )
    .await;
    slot.meta.client_window = prep.client_window.clone();
    slot.meta.original_opener = Some(opener_id.clone());
    slot.meta.active = true;

    let has_planned = has_planned_navigation_for_url(&raw_url);
    let committed = {
        let mut guard = hub.lock().await;
        if guard.total_contexts() >= MAX_BIDI_TOTAL_CONTEXTS {
            Err(slot)
        } else if let Some(session) = guard.sessions.get_mut(sid) {
            let _ = engine_guard.disarm();
            for existing in session.contexts.values_mut() {
                if existing.meta.client_window == prep.client_window {
                    existing.meta.active = false;
                }
            }
            let uc = slot.user_context.clone();
            let created_info = json!({
                "context": popup_id,
                "url": "about:blank",
                "userContext": uc,
                "parent": Value::Null,
                "children": Value::Null,
                "originalOpener": opener_id,
                "clientWindow": prep.client_window,
                "hasPlannedNavigation": has_planned,
            });
            let r_info = realm_info_json(&slot, None);
            session.contexts.insert(popup_id.clone(), slot);
            session.context_order.push(popup_id.clone());
            for (sc_id, eng_sc_id) in installed_scripts {
                if let Some(sc) = session.bidi_init_scripts.get_mut(&sc_id) {
                    sc.engine_script_ids.insert(popup_id.clone(), eng_sc_id);
                }
            }
            emit_event_locked(
                session,
                Some(&popup_id),
                Some(&uc),
                "browsingContext.contextCreated",
                created_info,
            );
            emit_event_locked(
                session,
                Some(&popup_id),
                Some(&uc),
                "script.realmCreated",
                r_info,
            );
            Ok(())
        } else {
            Err(slot)
        }
    };

    if let Err(slot) = committed {
        let _ = engine_guard.disarm();
        teardown_context_slot(slot, true).await;
        return Ok(());
    }

    if has_planned {
        let hub_bg = hub.clone();
        let sid_bg = sid.to_string();
        let pop_bg = popup_id.clone();
        let url_bg = if resolved_url.is_empty() {
            raw_url
        } else {
            resolved_url
        };
        let eng_bg = engine;
        let opener_bg = prep.opener_top_id;
        tokio::spawn(async move {
            if let Some(js_body) = url_bg
                .trim_start()
                .strip_prefix("javascript:")
                .or_else(|| url_bg.trim_start().strip_prefix("JAVASCRIPT:"))
            {
                let decoded = urlencoding_decode_lossy(js_body);
                let _ = send_command(&eng_bg, |reply| SessionCommand::EvalRemote {
                    script: decoded,
                    await_promise: false,
                    return_by_value: false,
                    timeout_ms: Some(5_000),
                    reply,
                })
                .await;
                return;
            }
            let nav_res =
                super::browsing_context::navigate_popup_url(&hub_bg, &sid_bg, &pop_bg, &url_bg)
                    .await;
            if from_target_blank && nav_res.is_ok() {
                let dl_wait = {
                    let g = hub_bg.lock().await;
                    g.sessions
                        .get(&sid_bg)
                        .and_then(|s| s.contexts.get(&pop_bg))
                        .map(|s| {
                            (
                                s.url == "about:blank",
                                s.meta.pending_download_nav.is_some(),
                                std::sync::Arc::clone(&s.meta.download_done),
                            )
                        })
                };
                if let Some((still_blank, has_dl, done_notify)) = dl_wait
                    && still_blank
                    && opener_bg != pop_bg
                {
                    if has_dl {
                        let wait_fut = done_notify.notified();
                        tokio::pin!(wait_fut);
                        wait_fut.as_mut().enable();
                        let still_pending = {
                            let g = hub_bg.lock().await;
                            g.sessions
                                .get(&sid_bg)
                                .and_then(|s| s.contexts.get(&pop_bg))
                                .is_some_and(|s| s.meta.pending_download_nav.is_some())
                        };
                        if still_pending {
                            let _ =
                                tokio::time::timeout(std::time::Duration::from_secs(2), wait_fut)
                                    .await;
                        }
                    }
                    let _ = super::lifecycle::close_bidi_context(&hub_bg, &sid_bg, &pop_bg).await;
                }
            }
        });
    }
    Ok(())
}

fn urlencoding_decode_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_window_detection_and_planned_nav() {
        assert!(features_request_new_window("popup"));
        assert!(features_request_new_window("popup=yes"));
        assert!(features_request_new_window("width=400,height=300"));
        assert!(!features_request_new_window(""));
        assert!(!features_request_new_window("noopener"));
        assert!(!features_request_new_window("noreferrer"));
        assert!(!features_request_new_window("popup=0"));

        assert!(!has_planned_navigation_for_url(""));
        assert!(!has_planned_navigation_for_url("about:blank"));
        assert!(!has_planned_navigation_for_url("ABOUT:BLANK"));
        assert!(!has_planned_navigation_for_url("about:blank?test"));
        assert!(!has_planned_navigation_for_url("about:blank#frag"));
        assert!(has_planned_navigation_for_url("https://example.com/"));
        assert!(has_planned_navigation_for_url("javascript:void(0)"));
    }
}
