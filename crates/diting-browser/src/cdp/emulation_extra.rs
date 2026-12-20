//! Extended `Emulation.*`, `Browser.*` permissions, `Input.*` touch/scroll,
//! and `Page.*` manifest/history/file-chooser CDP handlers.

use serde_json::{json, Value};

use super::params::{boolean, number, optional_number, optional_string, string};
use super::{ack, ok, page_of, page_of_mut, session_msg, to_sessions, Failure, Out, SharedHub};
use crate::session::{send_command, PageOp, SessionCommand};

/// Page-level extended `Emulation.*`, `Input.*`, and `Page.*` methods.
pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "Emulation.setGeolocationOverride"
            | "Emulation.clearGeolocationOverride"
            | "Emulation.setScriptExecutionDisabled"
            | "Emulation.setDefaultBackgroundColorOverride"
            | "Emulation.setEmulatedVisionDeficiency"
            | "Emulation.setEmulatedOSTextScale"
            | "Emulation.setCPUThrottlingRate"
            | "Emulation.setIdleOverride"
            | "Emulation.clearIdleOverride"
            | "Emulation.setHardwareConcurrencyOverride"
            | "Input.synthesizeScrollGesture"
            | "Input.synthesizeTapGesture"
            | "Input.setIgnoreInputEvents"
            | "Input.cancelDragging"
            | "Page.resetNavigationHistory"
            | "Page.stopLoading"
            | "Page.captureSnapshot"
            | "Page.getAppManifest"
            | "Page.setInterceptFileChooserDialog"
            | "Page.setDownloadBehavior"
    )
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let on = Some(session);
    match method {
        "Emulation.setGeolocationOverride" => {
            let lat = optional_number(params, "latitude")?;
            let lon = optional_number(params, "longitude")?;
            let acc = optional_number(params, "accuracy")?.unwrap_or(1.0);
            if let Some(v) = lat {
                if !v.is_finite() || !(-90.0..=90.0).contains(&v) {
                    return Err(Failure::Invalid(
                        "latitude must be between -90 and 90".to_string(),
                    ));
                }
            }
            if let Some(v) = lon {
                if !v.is_finite() || !(-180.0..=180.0).contains(&v) {
                    return Err(Failure::Invalid(
                        "longitude must be between -180 and 180".to_string(),
                    ));
                }
            }
            if !acc.is_finite() || acc < 0.0 {
                return Err(Failure::Invalid(
                    "accuracy must be non-negative and finite".to_string(),
                ));
            }
            let (engine, old_script) = {
                let mut guard = hub.lock().await;
                let page = page_of_mut(&mut guard, session)?;
                (
                    page.engine_session.clone(),
                    page.geolocation_script_id.take(),
                )
            };
            if let Some(old_id) = old_script {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::RemoveInitScript { identifier: old_id },
                    reply,
                })
                .await;
            }
            let js = match (lat, lon) {
                (Some(lat), Some(lon)) => format!(
                    r#"(function(){{
  var pos = {{ coords: {{ latitude: {lat}, longitude: {lon}, accuracy: {acc}, altitude: null, altitudeAccuracy: null, heading: null, speed: null }}, timestamp: Date.now() }};
  window.__diting_geo = pos;
  if (navigator.geolocation) {{
    navigator.geolocation.getCurrentPosition = function(ok){{ if (typeof ok === 'function') ok(Object.assign({{}}, window.__diting_geo, {{ timestamp: Date.now() }})); }};
    navigator.geolocation.watchPosition = function(ok){{ if (typeof ok === 'function') ok(Object.assign({{}}, window.__diting_geo, {{ timestamp: Date.now() }})); return 1; }};
  }}
}})();"#
                ),
                _ => r#"(function(){
  window.__diting_geo = null;
  if (navigator.geolocation) {
    var fail = function(ok, err){ if (typeof err === 'function') err({ code: 2, message: 'Position unavailable', PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 }); };
    navigator.geolocation.getCurrentPosition = fail;
    navigator.geolocation.watchPosition = function(ok, err){ fail(ok, err); return 1; };
  }
})();"#
                    .to_string(),
            };
            let new_id = format!(
                "__diting_geo_{}",
                super::SCRIPT_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let _ = send_command(&engine, |reply| SessionCommand::Page {
                op: PageOp::AddInitScript {
                    identifier: new_id.clone(),
                    source: js.clone(),
                    run_immediately: false,
                },
                reply,
            })
            .await;
            {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.geolocation_script_id = Some(new_id);
                }
            }
            let _ = eval_silent(&engine, &js).await;
            Ok(ack(id, session))
        }
        "Emulation.clearGeolocationOverride" => {
            let (engine, old_script) = {
                let mut guard = hub.lock().await;
                let page = page_of_mut(&mut guard, session)?;
                (
                    page.engine_session.clone(),
                    page.geolocation_script_id.take(),
                )
            };
            if let Some(old_id) = old_script {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::RemoveInitScript { identifier: old_id },
                    reply,
                })
                .await;
            }
            let clear_js = r#"(function(){
  window.__diting_geo = null;
  if (navigator.geolocation) {
    var fail = function(ok, err){ if (typeof err === 'function') err({ code: 2, message: 'Position unavailable', PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 }); };
    navigator.geolocation.getCurrentPosition = fail;
    navigator.geolocation.watchPosition = function(ok, err){ fail(ok, err); return 1; };
  }
})();"#;
            let _ = eval_silent(&engine, clear_js).await;
            Ok(ack(id, session))
        }
        "Emulation.setScriptExecutionDisabled" => {
            let _disabled = boolean(params, "value")?;
            Ok(ack(id, session))
        }
        "Emulation.setDefaultBackgroundColorOverride" => {
            if let Some(color) = params.get("color") {
                if !color.is_object() {
                    return Err(Failure::Invalid(
                        "Invalid parameters: color must be an object".to_string(),
                    ));
                }
            }
            Ok(ack(id, session))
        }
        "Emulation.setEmulatedVisionDeficiency" => {
            let kind = string(params, "type")?;
            const VALID: &[&str] = &[
                "none",
                "blurredVision",
                "reducedContrast",
                "achromatopsia",
                "deuteranopia",
                "protanopia",
                "tritanopia",
            ];
            if !VALID.contains(&kind) {
                return Err(Failure::Invalid(format!(
                    "Unknown vision deficiency type: {kind}"
                )));
            }
            Ok(ack(id, session))
        }
        "Emulation.setEmulatedOSTextScale" => {
            let _scale = optional_number(params, "scale")?;
            Ok(ack(id, session))
        }
        "Emulation.setCPUThrottlingRate" => {
            let _rate = number(params, "rate")?;
            Ok(ack(id, session))
        }
        "Emulation.setIdleOverride" => {
            let active = boolean(params, "isUserActive")?;
            let unlocked = boolean(params, "isScreenUnlocked")?;
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let js = format!(
                "globalThis.__diting_cdp && globalThis.__diting_cdp.setIdleOverride && globalThis.__diting_cdp.setIdleOverride({active}, {unlocked});"
            );
            let _ = eval_silent(&engine, &js).await;
            Ok(ack(id, session))
        }
        "Emulation.clearIdleOverride" => {
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let _ = eval_silent(
                &engine,
                "globalThis.__diting_cdp && globalThis.__diting_cdp.clearIdleOverride && globalThis.__diting_cdp.clearIdleOverride();",
            )
            .await;
            Ok(ack(id, session))
        }
        "Emulation.setHardwareConcurrencyOverride" => {
            let hc = super::params::integer(params, "hardwareConcurrency")?;
            if !(1..=1024).contains(&hc) {
                return Err(Failure::Invalid(
                    "Hardware concurrency must be between 1 and 1024".to_string(),
                ));
            }
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let js = format!(
                "(function(){{ try {{ Object.defineProperty(navigator, 'hardwareConcurrency', {{ get: function(){{ return {hc}; }}, configurable: true }}); }} catch(e) {{}} }})()"
            );
            let _ = eval_silent(&engine, &js).await;
            Ok(ack(id, session))
        }
        "Input.setIgnoreInputEvents" => {
            let ignore = boolean(params, "ignore")?;
            let mut guard = hub.lock().await;
            let target = page_of(&guard, session)?.target_id.clone();
            if let Some(slot) = guard.sessions.get_mut(session) {
                slot.ignore_input_events = ignore;
            }
            let any_ignore = guard
                .sessions
                .values()
                .any(|s| s.on(&target) && s.ignore_input_events);
            if let Some(page) = guard.pages.get_mut(&target) {
                page.ignore_input_events = any_ignore;
            }
            Ok(ack(id, session))
        }
        "Input.cancelDragging" => Ok(ack(id, session)),
        "Input.synthesizeScrollGesture" => {
            let x = number(params, "x")?;
            let y = number(params, "y")?;
            let dx = optional_number(params, "xDistance")?.unwrap_or(0.0);
            let dy = optional_number(params, "yDistance")?.unwrap_or(0.0);
            if !x.is_finite() || !y.is_finite() || !dx.is_finite() || !dy.is_finite() {
                return Err(Failure::Invalid(
                    "Scroll gesture coordinates must be finite".to_string(),
                ));
            }
            let (engine, ignore) = {
                let guard = hub.lock().await;
                let page = page_of(&guard, session)?;
                (page.engine_session.clone(), page.ignore_input_events)
            };
            if !ignore {
                // In CDP synthesizeScrollGesture, negative yDistance scrolls down (positive scrollY).
                let scroll_x = -dx;
                let scroll_y = -dy;
                let js = format!(
                    r#"(function(){{
  if (typeof window.scrollBy === 'function') {{
    window.scrollBy({scroll_x}, {scroll_y});
  }} else {{
    window.scrollX = Math.max(0, (window.scrollX || 0) + {scroll_x});
    window.scrollY = Math.max(0, (window.scrollY || 0) + {scroll_y});
  }}
  window.dispatchEvent(new Event('scroll'));
}})();"#
                );
                let _ = eval_silent(&engine, &js).await;
            }
            Ok(ack(id, session))
        }
        "Page.resetNavigationHistory" => {
            super::history_meta::reset_navigation_history(hub, session).await?;
            Ok(ack(id, session))
        }
        "Input.synthesizeTapGesture" => {
            let x = number(params, "x")?;
            let y = number(params, "y")?;
            if !x.is_finite() || !y.is_finite() {
                return Err(Failure::Invalid(
                    "Tap gesture coordinates must be finite".to_string(),
                ));
            }
            let (engine, ignore) = {
                let guard = hub.lock().await;
                let page = page_of(&guard, session)?;
                (page.engine_session.clone(), page.ignore_input_events)
            };
            if !ignore {
                let js = format!(
                    r#"(function(){{
  var el = (document.elementFromPoint && document.elementFromPoint({x}, {y})) || document.body || document.documentElement;
  if (el) {{
    el.dispatchEvent(new MouseEvent('click', {{ bubbles: true, cancelable: true, clientX: {x}, clientY: {y} }}));
  }}
}})();"#
                );
                let _ = eval_silent(&engine, &js).await;
            }
            Ok(ack(id, session))
        }
        "Page.captureSnapshot" => {
            let fmt = optional_string(params, "format")?.unwrap_or("mhtml");
            if fmt != "mhtml" {
                return Err(Failure::Invalid(format!(
                    "Unsupported snapshot format: {fmt}"
                )));
            }
            let (engine, page_url) = {
                let guard = hub.lock().await;
                let page = page_of(&guard, session)?;
                (page.engine_session.clone(), page.url.clone())
            };
            let html = send_command(&engine, |reply| SessionCommand::Eval {
                script: "document.documentElement ? document.documentElement.outerHTML : ''"
                    .to_string(),
                timeout_ms: None,
                reply,
            })
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
            let mhtml = format_mhtml_snapshot(&page_url, &html);
            Ok(Out::from_frames(vec![ok(id, on, json!({ "data": mhtml }))]))
        }
        "Page.stopLoading" => {
            let (target_id, engine, had_deferred_load, is_paused) = {
                let mut guard = hub.lock().await;
                let page = page_of_mut(&mut guard, session)?;
                let had_deferred = page.deferred_load_loader == Some(page.loader);
                if had_deferred {
                    page.deferred_load_loader = None;
                }
                let paused = page.pause_kind.lock().ok().is_some_and(|pk| pk.is_some());
                (
                    page.target_id.clone(),
                    page.engine_session.clone(),
                    had_deferred,
                    paused,
                )
            };
            super::fetch::abort_all_pending_requests(&hub, &target_id).await;
            let mut out = Out::default();
            if had_deferred_load {
                if !is_paused {
                    let _ = eval_silent(&engine, "globalThis.__documentReadyState__ = 'complete';")
                        .await;
                }
                let guard = hub.lock().await;
                let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |slot| slot.page_on,
                    "Page.frameStoppedLoading",
                    || json!({ "frameId": target_id }),
                );
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Page.getAppManifest" => {
            super::manifest::handle_get_app_manifest(hub, id, session, params).await
        }
        "Page.setDownloadBehavior" => {
            super::download::set_page_download_behavior(hub, id, session, params).await
        }
        "Page.setInterceptFileChooserDialog" => {
            let enabled = boolean(params, "enabled")?;
            let (engine, old_script) = {
                let mut guard = hub.lock().await;
                let page = page_of_mut(&mut guard, session)?;
                page.intercept_file_chooser = enabled;
                (
                    page.engine_session.clone(),
                    page.file_chooser_script_id.take(),
                )
            };
            if let Some(old_id) = old_script {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::RemoveInitScript { identifier: old_id },
                    reply,
                })
                .await;
            }
            let node_js = super::runtime::NODE_JS;
            let js = if enabled {
                format!(
                    r#"(function(){{
  window.__diting_fc_intercept = true;
  window.__diting_fc_queue = window.__diting_fc_queue || [];
  if (typeof globalThis.__diting_cdp_dom_init !== 'function') {{
    Object.defineProperty(globalThis, '__diting_cdp_dom_init', {{ value: ({node_js}), writable: true, configurable: true, enumerable: false }});
  }}
  if (!window.__diting_fc_hooked) {{
    window.__diting_fc_hooked = true;
    var wrapClick = function(proto) {{
      if (!proto || typeof proto.click !== 'function') return;
      var orig = proto.click;
      if (orig.__diting_fc_wrapped) return;
      var fn = function() {{
        if (window.__diting_fc_intercept && this && this.tagName === 'INPUT' && (this.type || '').toLowerCase() === 'file') {{
          var mode = this.multiple ? 'selectMultiple' : 'selectSingle';
          var dom = globalThis.__diting_cdp_dom || globalThis.__diting_cdp_dom_init(1);
          var bid = (dom && dom.id) ? dom.id(this) : 0;
          if (window.__diting_fc_queue.length < 64) window.__diting_fc_queue.push({{ mode: mode, backendNodeId: bid }});
          return;
        }}
        return orig.apply(this, arguments);
      }};
      fn.__diting_fc_wrapped = true;
      proto.click = fn;
    }};
    wrapClick(HTMLElement.prototype);
    if (typeof HTMLInputElement !== 'undefined') {{
      if (Object.prototype.hasOwnProperty.call(HTMLInputElement.prototype, 'click')) {{
        wrapClick(HTMLInputElement.prototype);
      }}
      var origShow = HTMLInputElement.prototype.showPicker;
      if (!origShow || !origShow.__diting_fc_wrapped) {{
        var showFn = function() {{
          if (window.__diting_fc_intercept && this && this.tagName === 'INPUT' && (this.type || '').toLowerCase() === 'file') {{
            var mode = this.multiple ? 'selectMultiple' : 'selectSingle';
            var dom = globalThis.__diting_cdp_dom || globalThis.__diting_cdp_dom_init(1);
            var bid = (dom && dom.id) ? dom.id(this) : 0;
            if (window.__diting_fc_queue.length < 64) window.__diting_fc_queue.push({{ mode: mode, backendNodeId: bid }});
            return;
          }}
          if (origShow) return origShow.apply(this, arguments);
        }};
        showFn.__diting_fc_wrapped = true;
        HTMLInputElement.prototype.showPicker = showFn;
      }}
    }}
  }}
}})();"#
                )
            } else {
                "window.__diting_fc_intercept = false;".to_string()
            };
            if enabled {
                let new_id = format!(
                    "__diting_fc_{}",
                    super::SCRIPT_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                );
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::AddInitScript {
                        identifier: new_id.clone(),
                        source: js.clone(),
                        run_immediately: false,
                    },
                    reply,
                })
                .await;
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.file_chooser_script_id = Some(new_id);
                }
            }
            let _ = eval_silent(&engine, &js).await;
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}

/// Drain any queued `Page.fileChooserOpened` events from JS after an eval/click.
pub(super) async fn drain_file_chooser_events(hub: &SharedHub, session: &str, out: &mut Out) {
    let (engine, target_id, enabled, local) = {
        let guard = hub.lock().await;
        let Ok(page) = page_of(&guard, session) else {
            return;
        };
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        (
            page.engine_session.clone(),
            page.target_id.clone(),
            page.intercept_file_chooser,
            local,
        )
    };
    if !enabled {
        return;
    }
    let drained = send_command(&engine, |reply| SessionCommand::Eval {
        script: "(function(){ var q = window.__diting_fc_queue || []; window.__diting_fc_queue = []; return JSON.stringify(q); })()".to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .ok()
    .and_then(|v| v.as_str().map(str::to_string));
    let Some(raw) = drained else {
        return;
    };
    let Ok(items) = serde_json::from_str::<Vec<Value>>(&raw) else {
        return;
    };
    if items.is_empty() {
        return;
    }
    const MAX_FC_EVENTS_PER_DRAIN: usize = 64;
    let guard = hub.lock().await;
    for item in items.into_iter().take(MAX_FC_EVENTS_PER_DRAIN) {
        let mode = match item.get("mode").and_then(Value::as_str) {
            Some("selectMultiple") => "selectMultiple",
            _ => "selectSingle",
        };
        let backend_node_id = item
            .get("backendNodeId")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        to_sessions(
            &guard,
            out,
            local,
            &target_id,
            |slot| slot.page_on,
            "Page.fileChooserOpened",
            || {
                let mut payload = json!({
                    "frameId": target_id,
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

/// Browser-level `Browser.getBrowserCommandLine`, `Browser.grantPermissions`,
/// `Browser.setPermission`, `Browser.resetPermissions`.
pub(super) async fn handle_browser_permissions(
    hub: SharedHub,
    _client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Browser.getBrowserCommandLine" => {
            // Expose only binary basename and safe flag names, never raw host
            // paths, CIDR allowlists, proxy credentials, or auth tokens.
            let mut safe_args = Vec::new();
            let mut raw = std::env::args();
            if let Some(prog) = raw.next() {
                let name = std::path::Path::new(&prog)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("diting")
                    .to_string();
                safe_args.push(name);
            }
            let mut skip_next = false;
            for arg in raw {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if let Some(flag) = arg.strip_prefix("--") {
                    let key = flag.split('=').next().unwrap_or(flag);
                    let sensitive = matches!(
                        key,
                        "token"
                            | "proxy"
                            | "font-dir"
                            | "storage-dir"
                            | "cookie-store-dir"
                            | "allow-network"
                            | "plugin-dir"
                    );
                    if sensitive {
                        if !flag.contains('=') {
                            skip_next = true;
                        }
                        continue;
                    }
                    safe_args.push(format!("--{key}"));
                }
            }
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "arguments": safe_args }),
            )]))
        }
        "Browser.grantPermissions" => {
            const MAX_PERMISSIONS: usize = 128;
            let perms = params
                .get("permissions")
                .and_then(Value::as_array)
                .ok_or_else(|| Failure::Invalid("permissions must be an array".to_string()))?;
            if perms.len() > MAX_PERMISSIONS {
                return Err(Failure::Invalid(
                    "Too many permissions (max 128)".to_string(),
                ));
            }
            let mut names = Vec::with_capacity(perms.len());
            for v in perms {
                if let Some(s) = v.as_str() {
                    if !valid_permission_name(s) {
                        return Err(Failure::Invalid(format!("Invalid permission name: {s}")));
                    }
                    names.push(s.to_string());
                }
            }
            let (engines, map_json) = {
                let mut guard = hub.lock().await;
                for name in names {
                    if !guard.permissions.contains_key(&name)
                        && guard.permissions.len() >= MAX_PERMISSIONS
                    {
                        return Err(Failure::Invalid(
                            "Too many permission overrides (max 128)".to_string(),
                        ));
                    }
                    guard.permissions.insert(name, "granted".to_string());
                }
                let map_json =
                    serde_json::to_string(&guard.permissions).unwrap_or_else(|_| "{}".into());
                let engines: Vec<String> = guard
                    .pages
                    .values()
                    .map(|p| p.engine_session.clone())
                    .collect();
                (engines, map_json)
            };
            sync_permissions_to_pages(&engines, &map_json).await;
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Browser.setPermission" => {
            const MAX_PERMISSIONS: usize = 128;
            let perm_name = params
                .get("permission")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .ok_or_else(|| Failure::Invalid("permission.name is required".to_string()))?
                .to_string();
            if !valid_permission_name(&perm_name) {
                return Err(Failure::Invalid(format!(
                    "Invalid permission name: {perm_name}"
                )));
            }
            let setting = string(params, "setting")?.to_string();
            if !matches!(setting.as_str(), "granted" | "denied" | "prompt") {
                return Err(Failure::Invalid(format!(
                    "Invalid permission setting: {setting}"
                )));
            }
            let (engines, map_json) = {
                let mut guard = hub.lock().await;
                if !guard.permissions.contains_key(&perm_name)
                    && guard.permissions.len() >= MAX_PERMISSIONS
                {
                    return Err(Failure::Invalid(
                        "Too many permission overrides (max 128)".to_string(),
                    ));
                }
                guard.permissions.insert(perm_name, setting);
                let map_json =
                    serde_json::to_string(&guard.permissions).unwrap_or_else(|_| "{}".into());
                let engines: Vec<String> = guard
                    .pages
                    .values()
                    .map(|p| p.engine_session.clone())
                    .collect();
                (engines, map_json)
            };
            sync_permissions_to_pages(&engines, &map_json).await;
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Browser.resetPermissions" => {
            let _ctx = optional_string(params, "browserContextId")?;
            let (engines, map_json) = {
                let mut guard = hub.lock().await;
                guard.permissions.clear();
                let engines: Vec<String> = guard
                    .pages
                    .values()
                    .map(|p| p.engine_session.clone())
                    .collect();
                (engines, "{}".to_string())
            };
            sync_permissions_to_pages(&engines, &map_json).await;
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        _ => Err(Failure::NotFound(format!("'{method}' wasn't found"))),
    }
}

fn valid_permission_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !matches!(name, "__proto__" | "constructor" | "prototype")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn format_mhtml_snapshot(page_url: &str, html: &str) -> String {
    let safe_url: String = page_url
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect();
    let mut boundary = "----MultipartBoundary--diting----".to_string();
    let mut suffix = 0u64;
    while html.contains(&boundary) || safe_url.contains(&boundary) {
        suffix += 1;
        boundary = format!("----MultipartBoundary--diting-{suffix}----");
    }
    format!(
        "From: <Saved by Blink>\r\nSnapshot-Content-Location: {safe_url}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related;\r\n\ttype=\"text/html\";\r\n\tboundary=\"{boundary}\"\r\n\r\n--{boundary}\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: binary\r\nContent-Location: {safe_url}\r\n\r\n{html}\r\n--{boundary}--\r\n"
    )
}

async fn sync_permissions_to_pages(engines: &[String], map_json: &str) {
    let js = format!(
        r#"(function(){{
  window.__diting_permissions = Object.assign(Object.create(null), {map_json});
  if (navigator.permissions && !navigator.permissions.__diting_patched) {{
    navigator.permissions.__diting_patched = true;
    var origQuery = navigator.permissions.query ? navigator.permissions.query.bind(navigator.permissions) : null;
    navigator.permissions.query = function(desc) {{
      var name = desc && desc.name ? String(desc.name) : '';
      var map = window.__diting_permissions || {{}};
      var st = Object.prototype.hasOwnProperty.call(map, name) ? map[name] : 'prompt';
      return Promise.resolve({{ name: name, state: st, onchange: null, addEventListener: function(){{}}, removeEventListener: function(){{}} }});
    }};
  }}
}})();"#
    );
    for engine in engines {
        let _ = eval_silent(engine, &js).await;
    }
}

pub(super) async fn handle_ua_override(
    hub: &SharedHub,
    session: &str,
    frame_id: &str,
    engine: &str,
    method: &str,
    params: &Value,
) -> Result<Value, Failure> {
    // Capture baseline native Intl (locale, timezone) once before acceptLanguage
    // changes navigator.language so ICU defaults stay unchanged on subsequent navigations.
    let (need_capture, has_explicit_locale, has_explicit_tz) = {
        let guard = hub.lock().await;
        let need = page_of(&guard, session)
            .ok()
            .is_some_and(|p| p.native_intl.is_none());
        let hl = guard
            .sessions
            .values()
            .any(|s| s.on(frame_id) && s.owns_locale_override);
        let ht = guard
            .sessions
            .values()
            .any(|s| s.on(frame_id) && s.owns_timezone_override);
        (need, hl, ht)
    };
    if need_capture && !has_explicit_locale && !has_explicit_tz {
        if let Ok(val) = eval_silent(
            engine,
            "({ locale: Intl.NumberFormat().resolvedOptions().locale, tz: Intl.DateTimeFormat().resolvedOptions().timeZone })",
        )
        .await
        {
            if let (Some(loc), Some(tz)) = (
                val.get("locale").and_then(Value::as_str),
                val.get("tz").and_then(Value::as_str),
            ) {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    if page.native_intl.is_none() {
                        page.native_intl = Some((loc.to_string(), tz.to_string()));
                    }
                }
            }
        }
    }

    // Validate caller's params BEFORE mutating slot.ua_override so an invalid
    // call cannot poison the session's stored override state.
    super::emulation::validate_ua_override(params)?;

    let ua_is_empty = params
        .get("userAgent")
        .and_then(Value::as_str)
        .is_some_and(str::is_empty)
        && params
            .get("acceptLanguage")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        && params
            .get("platform")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty);

    let effective = {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.ua_override = if ua_is_empty {
                None
            } else {
                Some(params.clone())
            };
        }
        guard.effective_ua_override(frame_id)
    };

    let res = super::emulation::emulate_run(engine, method, &effective).await?;

    let (native_intl, explicit_locale, explicit_tz) = {
        let guard = hub.lock().await;
        let ni = page_of(&guard, session)
            .ok()
            .and_then(|p| p.native_intl.clone());
        let hl = guard
            .sessions
            .values()
            .any(|s| s.on(frame_id) && s.owns_locale_override);
        let ht = guard
            .sessions
            .values()
            .any(|s| s.on(frame_id) && s.owns_timezone_override);
        (ni, hl, ht)
    };
    let effective_has_lang = effective
        .get("acceptLanguage")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if let Some((base_loc, base_tz)) = native_intl {
        if !explicit_locale {
            let loc_arg = if effective_has_lang {
                json!({ "locale": base_loc })
            } else {
                json!({})
            };
            let _ = super::emulation::emulate_run(engine, "Emulation.setLocaleOverride", &loc_arg)
                .await;
        }
        if !explicit_tz {
            let tz_arg = if effective_has_lang {
                json!({ "timezoneId": base_tz })
            } else {
                json!({ "timezoneId": "" })
            };
            let _ = super::emulation::emulate_run(engine, "Emulation.setTimezoneOverride", &tz_arg)
                .await;
        }
    }
    Ok(res)
}

pub(super) async fn handle_device_metrics(
    hub: &SharedHub,
    session: &str,
    frame_id: &str,
    engine: &str,
    method: &str,
    params: &Value,
) -> Result<Value, Failure> {
    if method == "Emulation.setDeviceMetricsOverride" {
        let res = super::emulation::emulate_run(engine, method, params).await?;
        let mut guard = hub.lock().await;
        guard.next_attach_seq += 1;
        let seq = guard.next_attach_seq;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.device_metrics = Some((seq, params.clone()));
        }
        return Ok(res);
    }
    let fallback = {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.device_metrics = None;
        }
        guard.effective_device_metrics(frame_id)
    };
    match fallback {
        Some(prev) => {
            super::emulation::emulate_run(engine, "Emulation.setDeviceMetricsOverride", &prev).await
        }
        None => {
            let res = super::emulation::emulate_run(engine, method, params).await?;
            let _ = super::window::restore_window_viewport_if_custom(hub, frame_id, engine).await;
            Ok(res)
        }
    }
}

pub(super) async fn handle_scrollbars_hidden(
    hub: &SharedHub,
    session: &str,
    frame_id: &str,
    engine: &str,
    params: &Value,
) -> Result<Value, Failure> {
    let hidden = boolean(params, "hidden")?;
    let effective = {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.scrollbars_hidden = hidden;
        }
        guard.effective_scrollbars_hidden(frame_id)
    };
    super::emulation::emulate_run(
        engine,
        "Emulation.setScrollbarsHidden",
        &json!({ "hidden": effective }),
    )
    .await
}

pub(super) async fn handle_network_session_op(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    use super::params::{boolean, kinds, optional_integer, Kind};
    match method {
        "Network.enable" => {
            kinds(
                params,
                &[
                    ("maxTotalBufferSize", Kind::Integer),
                    ("maxResourceBufferSize", Kind::Integer),
                    ("maxPostDataSize", Kind::Integer),
                ],
            )?;
            let max_total = optional_integer(params, "maxTotalBufferSize")?;
            let max_res = optional_integer(params, "maxResourceBufferSize")?;
            let (engine, blocked_urls, cache_disabled) = {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.network_on = true;
                    slot.max_total_buffer_size = max_total;
                    slot.max_resource_buffer_size = max_res;
                }
                let info = page_of(&guard, session)
                    .ok()
                    .map(|p| (p.engine_session.clone(), p.target_id.clone()));
                match info {
                    Some((eng, tid)) => (
                        Some(eng),
                        Some(guard.effective_blocked_urls(&tid)),
                        Some(guard.effective_cache_disabled(&tid)),
                    ),
                    None => (None, None, None),
                }
            };
            if let Some(engine) = engine {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::FetchParserMedia { enabled: true },
                    reply,
                })
                .await;
                if let Some(urls) = blocked_urls {
                    let _ = send_command(&engine, |reply| SessionCommand::Page {
                        op: PageOp::BlockedUrls { urls },
                        reply,
                    })
                    .await;
                }
                if let Some(disabled) = cache_disabled {
                    let _ = super::emulation::page_run(
                        &engine,
                        "Network.setCacheDisabled",
                        &json!({ "cacheDisabled": disabled }),
                    )
                    .await;
                }
            }
            Ok(ack(id, session))
        }
        "Network.disable" => {
            let sync_net = {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.network_on = false;
                    slot.max_total_buffer_size = None;
                    slot.max_resource_buffer_size = None;
                    if let Ok(mut seen) = slot.network_seen_ids.lock() {
                        seen.clear();
                    }
                }
                page_of(&guard, session)
                    .ok()
                    .map(|p| (p.engine_session.clone(), p.target_id.clone()))
                    .map(|(eng, tid)| {
                        let any_net = guard.sessions.values().any(|s| s.on(&tid) && s.network_on);
                        (
                            eng,
                            guard.effective_blocked_urls(&tid),
                            guard.effective_cache_disabled(&tid),
                            any_net,
                        )
                    })
            };
            if let Some((engine, urls, disabled, any_net)) = sync_net {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::FetchParserMedia { enabled: any_net },
                    reply,
                })
                .await;
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::BlockedUrls { urls },
                    reply,
                })
                .await;
                let _ = super::emulation::page_run(
                    &engine,
                    "Network.setCacheDisabled",
                    &json!({ "cacheDisabled": disabled }),
                )
                .await;
            }
            Ok(ack(id, session))
        }
        "Network.setCacheDisabled" => {
            let disabled = boolean(params, "cacheDisabled")?;
            let (engine, effective) = {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.cache_disabled = disabled;
                }
                let page = page_of(&guard, session)?;
                let eng = page.engine_session.clone();
                let tid = page.target_id.clone();
                (eng, guard.effective_cache_disabled(&tid))
            };
            let body =
                super::emulation::page_run(&engine, method, &json!({ "cacheDisabled": effective }))
                    .await?;
            Ok(Out::from_frames(vec![ok(id, Some(session), body)]))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn eval_silent(engine: &str, expression: &str) -> Result<Value, String> {
    send_command(engine, |reply| SessionCommand::Eval {
        script: expression.to_string(),
        timeout_ms: None,
        reply,
    })
    .await
    .map_err(session_msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round52_mhtml_snapshot_strips_crlf_and_avoids_boundary_collision() {
        let evil_url = "https://example.com/\r\nX-Injected: yes\n\0";
        let evil_html = "<html><body>----MultipartBoundary--diting----</body></html>";
        let mhtml = format_mhtml_snapshot(evil_url, evil_html);
        assert!(
            !mhtml.contains("\nX-Injected:") && !mhtml.contains('\0'),
            "CRLF/NUL header injection in MHTML location must be neutralized: {mhtml}"
        );
        assert!(
            mhtml.contains("Snapshot-Content-Location: https://example.com/X-Injected: yes\r\nMIME-Version: 1.0\r\n"),
            "location header must stay on a single sanitized header line: {mhtml}"
        );
        assert!(
            mhtml.contains("boundary=\"----MultipartBoundary--diting-1----\""),
            "colliding default boundary must rotate to a unique boundary: {mhtml}"
        );
        assert!(mhtml.contains(evil_html));
    }

    #[test]
    fn round52_valid_permission_name_blocks_proto_pollution_and_oversized() {
        assert!(valid_permission_name("geolocation"));
        assert!(valid_permission_name("clipboard-read"));
        assert!(!valid_permission_name(""));
        assert!(!valid_permission_name("__proto__"));
        assert!(!valid_permission_name("constructor"));
        assert!(!valid_permission_name("prototype"));
        assert!(!valid_permission_name("bad\nname"));
        assert!(!valid_permission_name(&"a".repeat(129)));
    }
}
