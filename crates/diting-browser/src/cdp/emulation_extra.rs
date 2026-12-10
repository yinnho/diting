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
            | "Input.dispatchTouchEvent"
            | "Input.dispatchDragEvent"
            | "Input.synthesizeScrollGesture"
            | "Input.synthesizeTapGesture"
            | "Input.setIgnoreInputEvents"
            | "Input.cancelDragging"
            | "Page.resetNavigationHistory"
            | "Page.stopLoading"
            | "Page.captureSnapshot"
            | "Page.startScreencast"
            | "Page.stopScreencast"
            | "Page.screencastFrameAck"
            | "Page.getAppManifest"
            | "Page.setInterceptFileChooserDialog"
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
            let _active = boolean(params, "isUserActive")?;
            let _unlocked = boolean(params, "isScreenUnlocked")?;
            Ok(ack(id, session))
        }
        "Emulation.clearIdleOverride" => Ok(ack(id, session)),
        "Emulation.setHardwareConcurrencyOverride" => {
            let hc = super::params::integer(params, "hardwareConcurrency")?;
            if hc < 1 {
                return Err(Failure::Invalid(
                    "Hardware concurrency must be >= 1".to_string(),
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
        "Input.dispatchTouchEvent" => {
            let kind = string(params, "type")?;
            let dom_type = match kind {
                "touchStart" => "touchstart",
                "touchEnd" => "touchend",
                "touchMove" => "touchmove",
                "touchCancel" => "touchcancel",
                other => {
                    return Err(Failure::Invalid(format!(
                        "Invalid touch event type: {other}"
                    )))
                }
            };
            let points = params
                .get("touchPoints")
                .and_then(Value::as_array)
                .ok_or_else(|| Failure::Invalid("touchPoints must be an array".to_string()))?;
            let (engine, ignore) = {
                let mut guard = hub.lock().await;
                let page = page_of_mut(&mut guard, session)?;
                match kind {
                    "touchStart" => page.touch_active = true,
                    "touchEnd" | "touchCancel" => {
                        if !page.touch_active {
                            return Err(Failure::Invalid(
                                "Must send a TouchStart first to start a new touch.".to_string(),
                            ));
                        }
                        page.touch_active = false;
                    }
                    _ => {}
                }
                (page.engine_session.clone(), page.ignore_input_events)
            };
            if !ignore {
                let first_x = points
                    .first()
                    .and_then(|p| p.get("x"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let first_y = points
                    .first()
                    .and_then(|p| p.get("y"))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let js = format!(
                    r#"(function(){{
  var el = (document.elementFromPoint && document.elementFromPoint({first_x}, {first_y})) || document.body || document.documentElement;
  if (el) {{
    var ev = new Event({dom_type:?}, {{ bubbles: true, cancelable: true }});
    el.dispatchEvent(ev);
  }}
}})();"#
                );
                let _ = eval_silent(&engine, &js).await;
            }
            Ok(ack(id, session))
        }
        "Input.synthesizeScrollGesture" => {
            let _x = number(params, "x")?;
            let _y = number(params, "y")?;
            let dx = optional_number(params, "xDistance")?.unwrap_or(0.0);
            let dy = optional_number(params, "yDistance")?.unwrap_or(0.0);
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
        "Input.dispatchDragEvent" => {
            let kind = string(params, "type")?;
            if !matches!(kind, "dragEnter" | "dragOver" | "drop" | "dragCancel") {
                return Err(Failure::Invalid(format!("Invalid drag event type: {kind}")));
            }
            let _x = number(params, "x")?;
            let _y = number(params, "y")?;
            if !params.get("data").is_some_and(Value::is_object) {
                return Err(Failure::Invalid("data must be an object".to_string()));
            }
            Ok(ack(id, session))
        }
        "Input.synthesizeTapGesture" => {
            let x = number(params, "x")?;
            let y = number(params, "y")?;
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
            let boundary = "----MultipartBoundary--diting----";
            let mhtml = format!(
                "From: <Saved by Blink>\r\nSnapshot-Content-Location: {page_url}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related;\r\n\ttype=\"text/html\";\r\n\tboundary=\"{boundary}\"\r\n\r\n--{boundary}\r\nContent-Type: text/html\r\nContent-Transfer-Encoding: binary\r\nContent-Location: {page_url}\r\n\r\n{html}\r\n--{boundary}--\r\n"
            );
            Ok(Out::from_frames(vec![ok(id, on, json!({ "data": mhtml }))]))
        }
        "Page.startScreencast" => {
            let _fmt = optional_string(params, "format")?;
            let _q = optional_number(params, "quality")?;
            let mut out = Out::default();
            {
                let mut guard = hub.lock().await;
                let target_id = page_of(&guard, session)?.target_id.clone();
                let visible = guard.active_target.is_none()
                    || guard.active_target.as_deref() == Some(target_id.as_str());
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.screencast_on = true;
                }
                let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
                let level = guard.level(Some(session));
                super::deliver(
                    &guard,
                    &mut out,
                    local,
                    (local, level),
                    "Page.screencastVisibilityChanged",
                    json!({ "visible": visible }),
                );
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Page.stopScreencast" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.screencast_on = false;
            }
            Ok(ack(id, session))
        }
        "Page.screencastFrameAck" => {
            let _sid = number(params, "sessionId")?;
            Ok(ack(id, session))
        }
        "Page.stopLoading" => {
            let target_id = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.target_id.clone()
            };
            super::fetch::abort_pending_document_requests(&hub, &target_id).await;
            Ok(ack(id, session))
        }
        "Page.getAppManifest" => {
            let _manifest_id = optional_string(params, "manifestId")?;
            let engine = {
                let guard = hub.lock().await;
                page_of(&guard, session)?.engine_session.clone()
            };
            let href = send_command(&engine, |reply| SessionCommand::Eval {
                script: r#"(function(){
  var link = document.querySelector('link[rel="manifest"]');
  if (!link) return '';
  try { return new URL(link.getAttribute('href') || '', location.href).href; } catch(e) { return link.getAttribute('href') || ''; }
})()"#
                    .to_string(),
                timeout_ms: None,
                reply,
            })
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
            if href.is_empty() {
                let page_url = {
                    let guard = hub.lock().await;
                    page_of(&guard, session)
                        .map(|p| p.url.clone())
                        .unwrap_or_default()
                };
                let scope = url::Url::parse(&page_url)
                    .ok()
                    .and_then(|u| u.join("./").ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| "/".to_string());
                return Ok(Out::from_frames(vec![ok(
                    id,
                    on,
                    json!({
                        "url": "",
                        "errors": [],
                        "data": "",
                        "parsed": {
                            "scope": scope,
                        },
                        "manifest": {
                            "display": "kUndefined",
                            "id": page_url,
                            "orientation": "DEFAULT",
                            "preferRelatedApplications": false,
                            "scope": scope,
                            "startUrl": page_url,
                        }
                    }),
                )]));
            }
            match send_command(&engine, |reply| SessionCommand::LoadNetworkResource {
                url: href.clone(),
                reply,
            })
            .await
            {
                Ok((status, _hdrs, bytes)) if (200..400).contains(&status) => {
                    let raw = String::from_utf8_lossy(&bytes).into_owned();
                    let parsed_json: Value =
                        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
                    let base = url::Url::parse(&href).ok();
                    let start_url = parsed_json
                        .get("start_url")
                        .and_then(Value::as_str)
                        .and_then(|s| base.as_ref().and_then(|b| b.join(s).ok()))
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| href.clone());
                    let scope = parsed_json
                        .get("scope")
                        .and_then(Value::as_str)
                        .and_then(|s| base.as_ref().and_then(|b| b.join(s).ok()))
                        .map(|u| u.to_string())
                        .unwrap_or_else(|| {
                            url::Url::parse(&start_url)
                                .ok()
                                .and_then(|u| u.join("./").ok())
                                .map(|u| u.to_string())
                                .unwrap_or_else(|| "/".to_string())
                        });
                    let manifest_id_val = parsed_json
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| start_url.clone());
                    let mut parsed = json!({
                        "id": manifest_id_val,
                        "startUrl": start_url,
                        "scope": scope,
                    });
                    if let Some(name) = parsed_json.get("name").and_then(Value::as_str) {
                        parsed["shortName"] = json!(name);
                        parsed["name"] = json!(name);
                    }
                    if let Some(sn) = parsed_json.get("short_name").and_then(Value::as_str) {
                        parsed["shortName"] = json!(sn);
                    }
                    if let Some(display) = parsed_json.get("display").and_then(Value::as_str) {
                        parsed["display"] = json!(display);
                    }
                    Ok(Out::from_frames(vec![ok(
                        id,
                        on,
                        json!({
                            "url": href,
                            "errors": [],
                            "data": raw,
                            "parsed": parsed,
                        }),
                    )]))
                }
                _ => Ok(Out::from_frames(vec![ok(
                    id,
                    on,
                    json!({ "url": href, "errors": [{ "message": "Failed to fetch manifest", "critical": 1, "line": 0, "column": 0 }] }),
                )])),
            }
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
  if (!window.__diting_fc_hooked) {{
    window.__diting_fc_hooked = true;
    var wrapClick = function(proto) {{
      if (!proto || typeof proto.click !== 'function') return;
      var orig = proto.click;
      if (orig.__diting_fc_wrapped) return;
      var fn = function() {{
        if (window.__diting_fc_intercept && this && this.tagName === 'INPUT' && (this.type || '').toLowerCase() === 'file') {{
          var mode = this.multiple ? 'selectMultiple' : 'selectSingle';
          var dom = globalThis.__diting_cdp_dom || ({node_js})(1);
          var bid = (dom && dom.id) ? dom.id(this) : 0;
          window.__diting_fc_queue.push({{ mode: mode, backendNodeId: bid }});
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
            var dom = globalThis.__diting_cdp_dom || ({node_js})(1);
            var bid = (dom && dom.id) ? dom.id(this) : 0;
            window.__diting_fc_queue.push({{ mode: mode, backendNodeId: bid }});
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
    let guard = hub.lock().await;
    for item in items {
        let mode = item
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("selectSingle");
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
            let args: Vec<String> = std::env::args().collect();
            Ok(Out::from_frames(vec![ok(
                id,
                session,
                json!({ "arguments": args }),
            )]))
        }
        "Browser.grantPermissions" => {
            let perms = params
                .get("permissions")
                .and_then(Value::as_array)
                .ok_or_else(|| Failure::Invalid("permissions must be an array".to_string()))?;
            let names: Vec<String> = perms
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let (engines, map_json) = {
                let mut guard = hub.lock().await;
                for name in names {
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
            let perm_name = params
                .get("permission")
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .ok_or_else(|| Failure::Invalid("permission.name is required".to_string()))?
                .to_string();
            let setting = string(params, "setting")?.to_string();
            if !matches!(setting.as_str(), "granted" | "denied" | "prompt") {
                return Err(Failure::Invalid(format!(
                    "Invalid permission setting: {setting}"
                )));
            }
            let (engines, map_json) = {
                let mut guard = hub.lock().await;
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

async fn sync_permissions_to_pages(engines: &[String], map_json: &str) {
    let js = format!(
        r#"(function(){{
  window.__diting_permissions = {map_json};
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

    // Validate parameters first via emulation::emulate_run on effective params.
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

    // Run validation on caller's params first if invalid, then pick attachment-order winner.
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

    // Validate caller's params even if another session wins by attachment order.
    let _ = super::emulation::emulate_run(engine, method, params).await?;
    let res = if effective != *params {
        super::emulation::emulate_run(engine, method, &effective).await?
    } else {
        json!({})
    };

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
        None => super::emulation::emulate_run(engine, method, params).await,
    }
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
                        (
                            eng,
                            guard.effective_blocked_urls(&tid),
                            guard.effective_cache_disabled(&tid),
                        )
                    })
            };
            if let Some((engine, urls, disabled)) = sync_net {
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
