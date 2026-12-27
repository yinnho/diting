//! W3C WebDriver BiDi `log` module (event projection and buffered dispatch for
//! `log.entryAdded` and script-scoped `script.message`).

use serde_json::{Value, json};

use super::hub::{self, BidiHub, BidiSession, BidiTargetRef};
use super::remote_value::{BIDI_CHANNEL_PREFIX, BIDI_EV_PREFIX, BIDI_LOG_PREFIX};

/// Map a console method/level name to W3C WebDriver BiDi `(level, method)`.
fn map_console_level_and_method(raw: &str) -> (&'static str, &'static str) {
    match raw {
        "assert" => ("error", "assert"),
        "error" => ("error", "error"),
        "warn" | "warning" => ("warn", "warn"),
        "debug" => ("debug", "debug"),
        "trace" => ("debug", "trace"),
        "info" => ("info", "info"),
        "log" => ("info", "log"),
        "dir" => ("info", "dir"),
        "dirxml" => ("info", "dirxml"),
        "table" => ("info", "table"),
        "count" => ("info", "count"),
        "countReset" => ("info", "countReset"),
        "time" => ("info", "time"),
        "timeLog" => ("info", "timeLog"),
        "timeEnd" => ("info", "timeEnd"),
        "group" => ("info", "group"),
        "groupCollapsed" => ("info", "groupCollapsed"),
        "groupEnd" => ("info", "groupEnd"),
        "clear" => ("info", "clear"),
        "profile" => ("info", "profile"),
        "profileEnd" => ("info", "profileEnd"),
        "timeStamp" => ("info", "timeStamp"),
        _ => ("info", "log"),
    }
}

/// Convert a JSON value (from a structured console payload, if ever supplied)
/// into a W3C BiDi `script.RemoteValue`.
fn json_value_to_remote_value(val: &Value) -> Value {
    match val {
        Value::Null => json!({ "type": "null" }),
        Value::Bool(b) => json!({ "type": "boolean", "value": b }),
        Value::Number(n) => json!({ "type": "number", "value": n }),
        Value::String(s) => json!({ "type": "string", "value": s }),
        Value::Array(items) => json!({
            "type": "array",
            "value": items.iter().map(json_value_to_remote_value).collect::<Vec<_>>(),
        }),
        Value::Object(map) => json!({
            "type": "object",
            "value": map
                .iter()
                .map(|(k, v)| json!([k, json_value_to_remote_value(v)]))
                .collect::<Vec<_>>(),
        }),
    }
}

/// Build the `args` array for a `ConsoleLogEntry` while preserving exact `text`.
fn build_console_args(method: &str, text: &str) -> Vec<Value> {
    if text.is_empty() && matches!(method, "clear" | "groupEnd") {
        return Vec::new();
    }
    if text.starts_with("{\"__diting_console_args\":")
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
        && let Some(arr) = parsed
            .get("__diting_console_args")
            .and_then(Value::as_array)
    {
        return arr.iter().map(json_value_to_remote_value).collect();
    }
    vec![json!({ "type": "string", "value": text })]
}

fn patch_empty_window_contexts(val: &mut Value, context_id: &str, depth: usize) {
    if depth > 32 {
        return;
    }
    match val {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("window")
                && let Some(Value::Object(vmap)) = map.get_mut("value")
                && vmap.get("context").and_then(Value::as_str) == Some("")
            {
                vmap.insert("context".to_string(), Value::String(context_id.to_string()));
            }
            for child in map.values_mut() {
                patch_empty_window_contexts(child, context_id, depth + 1);
            }
        }
        Value::Array(items) => {
            for child in items {
                patch_empty_window_contexts(child, context_id, depth + 1);
            }
        }
        _ => {}
    }
}

fn build_source(context_id: &str, realm_id: &str, user_context: Option<&str>) -> Value {
    let mut source = json!({
        "realm": realm_id,
        "context": context_id,
    });
    if let Some(uc) = user_context {
        source["userContext"] = json!(uc);
    }
    source
}

/// Map an engine console entry `(level, text, url)` into a W3C WebDriver BiDi
/// `log.ConsoleLogEntry` or `log.JavascriptLogEntry` payload for `log.entryAdded`.
///
/// Returns `None` for non-console internal levels (such as `"dialog"`) and
/// internal NUL-prefixed engine/CDP/BiDi sentinel frames.
#[cfg(test)]
pub(crate) fn console_event_to_log_entry(
    level: &str,
    text: &str,
    url: &str,
    context_id: &str,
    realm_id: &str,
    timestamp_ms: u64,
) -> Option<Value> {
    console_event_to_log_entry_with_uc(level, text, url, context_id, realm_id, None, timestamp_ms)
}

/// Full variant of `console_event_to_log_entry` that also attaches
/// `source.userContext` when known.
pub(crate) fn console_event_to_log_entry_with_uc(
    level: &str,
    text: &str,
    _url: &str,
    context_id: &str,
    realm_id: &str,
    user_context: Option<&str>,
    timestamp_ms: u64,
) -> Option<Value> {
    if level == "dialog" || text.starts_with('\0') {
        return None;
    }
    if let Some(rest) = text.strip_prefix(BIDI_LOG_PREFIX)
        && let Ok(Value::Object(mut env)) = serde_json::from_str::<Value>(rest)
    {
        let source = build_source(context_id, realm_id, user_context);
        let kind = env
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("console")
            .to_string();
        let entry_text = env
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let stack_trace = env.remove("stackTrace").filter(|v| v.is_object());
        if kind == "javascript" {
            let mut out = json!({
                "type": "javascript",
                "level": "error",
                "source": source,
                "text": entry_text,
                "timestamp": timestamp_ms,
            });
            if let Some(st) = stack_trace {
                out["stackTrace"] = st;
            }
            return Some(out);
        }
        let raw_method = env.get("method").and_then(Value::as_str).unwrap_or(level);
        let (default_lvl, norm_method) = map_console_level_and_method(raw_method);
        let norm_method = norm_method.to_string();
        let bidi_level = env
            .get("level")
            .and_then(Value::as_str)
            .filter(|l| matches!(*l, "debug" | "info" | "warn" | "error"))
            .unwrap_or(default_lvl)
            .to_string();
        let mut args = env
            .remove("args")
            .filter(|v| v.is_array())
            .unwrap_or_else(|| Value::Array(Vec::new()));
        patch_empty_window_contexts(&mut args, context_id, 0);
        let mut out = json!({
            "type": "console",
            "level": bidi_level,
            "source": source,
            "text": entry_text,
            "timestamp": timestamp_ms,
            "method": norm_method,
            "args": args,
        });
        if let Some(st) = stack_trace {
            out["stackTrace"] = st;
        }
        return Some(out);
    }

    let (bidi_level, method) = map_console_level_and_method(level);
    let args = build_console_args(method, text);
    let source = build_source(context_id, realm_id, user_context);
    Some(json!({
        "type": "console",
        "level": bidi_level,
        "source": source,
        "text": text,
        "timestamp": timestamp_ms,
        "method": method,
        "args": args,
    }))
}

/// Build a W3C WebDriver BiDi `log.JavascriptLogEntry` payload (`type: "javascript"`,
/// `level: "error"`) for uncaught JavaScript exceptions.
#[cfg(test)]
pub(crate) fn javascript_exception_to_log_entry(
    text: &str,
    context_id: &str,
    realm_id: &str,
    timestamp_ms: u64,
) -> Value {
    javascript_exception_to_log_entry_full(text, context_id, realm_id, None, None, timestamp_ms)
}

/// Full variant of `javascript_exception_to_log_entry` supporting
/// `source.userContext` and `stackTrace`.
pub(crate) fn javascript_exception_to_log_entry_full(
    text: &str,
    context_id: &str,
    realm_id: &str,
    user_context: Option<&str>,
    stack_trace: Option<Value>,
    timestamp_ms: u64,
) -> Value {
    let source = build_source(context_id, realm_id, user_context);
    let mut out = json!({
        "type": "javascript",
        "level": "error",
        "source": source,
        "text": text,
        "timestamp": timestamp_ms,
    });
    if let Some(st) = stack_trace {
        out["stackTrace"] = st;
    }
    out
}

/// Consume an internal BiDi DOM event envelope emitted via `BIDI_EV_PREFIX`
/// (`historyUpdated`, `fragmentNavigated`, `fileDialog`, `popup`, `windowClose`,
/// `cookieDefaultSS`) while holding `BidiHub`, returning any async action to run
/// immediately after dropping the lock.
pub(crate) fn handle_bidi_internal_ev_locked(
    session: &mut BidiSession,
    context_id: &str,
    uc: &str,
    rest: &str,
    ts: u64,
) -> Option<super::popup::BidiAsyncAction> {
    let Ok(payload) = serde_json::from_str::<Value>(rest) else {
        return None;
    };
    let ev_name = payload.get("e").and_then(Value::as_str)?;
    let url = payload
        .get("u")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let target_ctx = payload
        .get("c")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(context_id);
    let dedup_flag = payload.get("ps").and_then(Value::as_bool).unwrap_or(false)
        || payload.get("hc").and_then(Value::as_bool).unwrap_or(false);
    if matches!(ev_name, "historyUpdated" | "fragmentNavigated") && !url.is_empty() {
        if let Some(slot) = session.contexts.get_mut(target_ctx) {
            if dedup_flag
                && slot.meta.last_sd_url == url
                && ts.saturating_sub(slot.meta.last_sd_ts_ms) < 500
            {
                return None;
            }
            slot.url = url.clone();
            slot.meta.last_sd_url = url.clone();
            slot.meta.last_sd_ts_ms = ts;
        } else if let Some(cf) = session.extras.child_frames.get_mut(target_ctx) {
            cf.url = url.clone();
        }
    }
    match ev_name {
        "historyUpdated" => {
            hub::emit_event_locked(
                session,
                Some(target_ctx),
                Some(uc),
                "browsingContext.historyUpdated",
                json!({
                    "context": target_ctx,
                    "timestamp": ts,
                    "url": url,
                    "userContext": uc,
                }),
            );
            None
        }
        "fragmentNavigated" => {
            hub::emit_event_locked(
                session,
                Some(target_ctx),
                Some(uc),
                "browsingContext.fragmentNavigated",
                json!({
                    "context": target_ctx,
                    "navigation": Value::Null,
                    "timestamp": ts,
                    "url": url,
                    "userContext": uc,
                }),
            );
            None
        }
        "childFragNav" => {
            if let Some((top_cid, prev_url)) =
                session.extras.child_frames.get_mut(target_ctx).map(|cf| {
                    let prev = cf.url.clone();
                    if !url.is_empty() {
                        cf.url = url.clone();
                    }
                    (cf.top_context_id.clone(), prev)
                })
            {
                super::browsing_context::record_child_nav_locked(
                    session, &top_cid, target_ctx, &prev_url, &url, false,
                );
                hub::emit_event_locked(
                    session,
                    Some(target_ctx),
                    Some(uc),
                    "browsingContext.fragmentNavigated",
                    json!({
                        "context": target_ctx,
                        "navigation": Value::Null,
                        "timestamp": ts,
                        "url": url,
                        "userContext": uc,
                    }),
                );
            }
            None
        }
        "childNavStart" => {
            if let Some((top_cid, prev_url)) = session
                .extras
                .child_frames
                .get_mut(target_ctx)
                .map(|cf| (cf.top_context_id.clone(), cf.url.clone()))
            {
                super::browsing_context::record_child_nav_locked(
                    session, &top_cid, target_ctx, &prev_url, &url, false,
                );
            }
            if let Some(cf) = session.extras.child_frames.get_mut(target_ctx) {
                let old_pending = cf.pending_nav.take();
                let child_nav = uuid::Uuid::new_v4().to_string();
                cf.pending_nav = Some((child_nav.clone(), url.clone(), false));
                if let Some((old_nav, old_url, _)) = old_pending {
                    hub::emit_event_locked(
                        session,
                        Some(target_ctx),
                        Some(uc),
                        "browsingContext.navigationFailed",
                        json!({
                            "context": target_ctx,
                            "navigation": old_nav,
                            "timestamp": ts,
                            "url": old_url,
                            "userContext": uc,
                        }),
                    );
                }
                hub::emit_event_locked(
                    session,
                    Some(target_ctx),
                    Some(uc),
                    "browsingContext.navigationStarted",
                    json!({
                        "context": target_ctx,
                        "navigation": child_nav,
                        "timestamp": ts,
                        "url": url,
                        "userContext": uc,
                    }),
                );
            }
            None
        }
        "childNavDone" => {
            let req_nav = payload.get("n").and_then(Value::as_str).unwrap_or("");
            let blocked = payload.get("b").and_then(Value::as_bool).unwrap_or(false);
            let taken = session
                .extras
                .child_frames
                .get_mut(target_ctx)
                .and_then(|cf| {
                    let matches = cf
                        .pending_nav
                        .as_ref()
                        .is_some_and(|(id, _, _)| req_nav.is_empty() || id == req_nav);
                    if matches { cf.pending_nav.take() } else { None }
                });
            if let Some((nav_id, orig_url, _)) = taken {
                if blocked {
                    hub::emit_event_locked(
                        session,
                        Some(target_ctx),
                        Some(uc),
                        "browsingContext.navigationFailed",
                        json!({
                            "context": target_ctx,
                            "navigation": nav_id,
                            "timestamp": ts,
                            "url": orig_url,
                            "userContext": uc,
                        }),
                    );
                } else {
                    let landed = if url.is_empty() { orig_url } else { url };
                    let (old_r, old_sbs, new_r) = if let Some(cf) =
                        session.extras.child_frames.get_mut(target_ctx)
                    {
                        cf.url = landed.clone();
                        let old = std::mem::replace(&mut cf.realm_id, hub::new_realm_id());
                        let sbs: Vec<String> = cf.sandbox_realms.drain().map(|(_, r)| r).collect();
                        let rinfo = hub::child_realm_info_json_hub(cf, None);
                        (Some(old), sbs, Some(rinfo))
                    } else {
                        (None, Vec::new(), None)
                    };
                    for sb_r in old_sbs {
                        hub::emit_event_locked(
                            session,
                            Some(target_ctx),
                            Some(uc),
                            "script.realmDestroyed",
                            json!({ "realm": sb_r }),
                        );
                    }
                    if let (Some(old), Some(rinfo)) = (old_r, new_r) {
                        hub::emit_event_locked(
                            session,
                            Some(target_ctx),
                            Some(uc),
                            "script.realmDestroyed",
                            json!({ "realm": old }),
                        );
                        hub::emit_event_locked(
                            session,
                            Some(target_ctx),
                            Some(uc),
                            "script.realmCreated",
                            rinfo,
                        );
                    }
                    let ev = json!({
                        "context": target_ctx,
                        "navigation": nav_id,
                        "timestamp": ts,
                        "url": landed,
                        "userContext": uc,
                    });
                    for m in [
                        "browsingContext.navigationCommitted",
                        "browsingContext.domContentLoaded",
                        "browsingContext.load",
                    ] {
                        hub::emit_event_locked(session, Some(target_ctx), Some(uc), m, ev.clone());
                    }
                }
            }
            None
        }
        "fileDialog" => {
            let multiple = payload.get("m").and_then(Value::as_bool).unwrap_or(false);
            let mut ev = json!({
                "context": target_ctx,
                "multiple": multiple,
                "userContext": uc,
            });
            if let Some(sid_str) = payload
                .get("s")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                ev["element"] = json!({ "sharedId": sid_str });
            }
            hub::emit_event_locked(
                session,
                Some(target_ctx),
                Some(uc),
                "input.fileDialogOpened",
                ev,
            );
            None
        }
        "popup" => {
            let popup_id = payload
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(hub::new_context_id);
            let resolved_url = payload
                .get("r")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let features = payload
                .get("feat")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let from_target_blank = payload.get("tb").and_then(Value::as_bool).unwrap_or(false);
            Some(super::popup::BidiAsyncAction::OpenPopup {
                opener_id: target_ctx.to_string(),
                popup_id,
                raw_url: url,
                resolved_url,
                features,
                from_target_blank,
            })
        }
        "windowClose" => {
            let close_id = payload
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(target_ctx)
                .to_string();
            Some(super::popup::BidiAsyncAction::CloseContext {
                context_id: close_id,
            })
        }
        "cookieDefaultSS" => {
            let name = payload
                .get("n")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let domain = payload
                .get("d")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let path = payload
                .get("p")
                .and_then(Value::as_str)
                .unwrap_or("/")
                .to_string();
            if name.is_empty() || domain.is_empty() {
                None
            } else {
                Some(super::popup::BidiAsyncAction::DocCookieDefaultSameSite {
                    context_id: target_ctx.to_string(),
                    domain,
                    name,
                    path,
                })
            }
        }
        _ => None,
    }
}

/// Resolve any iframe context override (`"c": frameId`) embedded inside a
/// `BIDI_LOG_PREFIX` envelope against `session.extras.child_frames`, then build
/// the W3C BiDi `log.entryAdded` payload.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_and_build_log_entry_locked(
    session: &BidiSession,
    level: &str,
    text: &str,
    url: &str,
    default_ctx: &str,
    default_realm: &str,
    uc: &str,
    ts: u64,
) -> Option<(String, String, Value)> {
    let mut ctx_id = default_ctx.to_string();
    let mut realm_id = default_realm.to_string();
    if let Some(rest) = text.strip_prefix(BIDI_LOG_PREFIX)
        && let Ok(Value::Object(ref env)) = serde_json::from_str::<Value>(rest)
        && let Some(fid) = env
            .get("c")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        if let Some(cf) = session.extras.child_frames.get(fid) {
            ctx_id = cf.frame_id.clone();
            realm_id = cf.realm_id.clone();
        } else {
            ctx_id = fid.to_string();
        }
    }
    let entry =
        console_event_to_log_entry_with_uc(level, text, url, &ctx_id, &realm_id, Some(uc), ts)?;
    Some((ctx_id, realm_id, entry))
}

/// Detect an adjacent `(historyUpdated {hp: true}, historyUpdated {ps: true})` pair
/// for the same URL emitted synchronously by `window_shims.rs` during a same-document
/// fragment navigation (`location.hash = ...`, `location.href = '#...'`, `<a href="#...">`),
/// returning the fragment URL so callers collapse it into a single `fragmentNavigated`.
pub(crate) fn is_hp_ps_fragment_pair(rest1: &str, rest2: &str) -> Option<String> {
    let v1: Value = serde_json::from_str(rest1).ok()?;
    if v1.get("e").and_then(Value::as_str) != Some("historyUpdated")
        || !v1.get("hp").and_then(Value::as_bool).unwrap_or(false)
    {
        return None;
    }
    let u1 = v1
        .get("u")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())?;
    let v2: Value = serde_json::from_str(rest2).ok()?;
    if v2.get("e").and_then(Value::as_str) != Some("historyUpdated")
        || !v2.get("ps").and_then(Value::as_bool).unwrap_or(false)
    {
        return None;
    }
    let u2 = v2.get("u").and_then(Value::as_str)?;
    (u1 == u2).then(|| u1.to_string())
}

/// Collapse any adjacent `window_shims.rs` same-document fragment `(pushState, popstate)`
/// pairs in a drained console batch into single `fragmentNavigated` internal envelopes.
pub(crate) fn normalize_loc_fragment_calls(
    calls: Vec<(String, String, String)>,
) -> Vec<(String, String, String)> {
    let mut out = Vec::with_capacity(calls.len());
    let mut i = 0;
    while i < calls.len() {
        if i + 1 < calls.len()
            && let Some(r1) = calls[i].1.strip_prefix(BIDI_EV_PREFIX)
            && let Some(r2) = calls[i + 1].1.strip_prefix(BIDI_EV_PREFIX)
            && let Some(frag_url) = is_hp_ps_fragment_pair(r1, r2)
        {
            let collapsed = format!(
                "{BIDI_EV_PREFIX}{}",
                json!({"e": "fragmentNavigated", "u": frag_url, "hc": true})
            );
            out.push((calls[i].0.clone(), collapsed, calls[i].2.clone()));
            i += 2;
            continue;
        }
        out.push(calls[i].clone());
        i += 1;
    }
    out
}

/// Emit drained console & channel calls for a resolved script target (supporting
/// top-level contexts, child iframes, and sandboxes), routing `log.entryAdded`
/// through `hub::emit_and_buffer_log_locked` so late subscribers replay buffered logs.
pub(crate) async fn emit_script_console_calls(
    hub: &BidiHub,
    sid: &str,
    target: &BidiTargetRef,
    calls: Vec<(String, String, String)>,
) {
    if calls.is_empty() {
        return;
    }
    let calls = normalize_loc_fragment_calls(calls);
    let ts = hub::now_millis();
    let mut async_actions = Vec::new();
    {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return;
        };
        for (level, text, url) in calls {
            if let Some(rest) = text.strip_prefix(BIDI_CHANNEL_PREFIX) {
                if let Ok(payload) = serde_json::from_str::<Value>(rest)
                    && let Some(channel) = payload.get("channel").and_then(Value::as_str)
                {
                    let mut data = payload
                        .get("value")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "undefined" }));
                    patch_empty_window_contexts(&mut data, &target.context_id, 0);
                    hub::emit_event_locked(
                        session,
                        Some(&target.context_id),
                        Some(&target.user_context),
                        "script.message",
                        json!({
                            "channel": channel,
                            "data": data,
                            "source": {
                                "realm": target.realm_id,
                                "context": target.context_id,
                                "userContext": target.user_context,
                            }
                        }),
                    );
                }
                continue;
            }
            if let Some(rest) = text.strip_prefix(BIDI_EV_PREFIX) {
                if let Some(act) = handle_bidi_internal_ev_locked(
                    session,
                    &target.context_id,
                    &target.user_context,
                    rest,
                    ts,
                ) {
                    async_actions.push(act);
                }
                continue;
            }
            if let Some(rest) =
                text.strip_prefix(super::browsing_context_frames::ENGINE_FRAME_EVENT_PREFIX)
            {
                super::browsing_context_frames::handle_engine_frame_event_locked(
                    session,
                    &target.top_context_id,
                    &target.user_context,
                    rest,
                    ts,
                );
                continue;
            }
            if text.starts_with('\0') {
                continue;
            }
            if let Some((log_ctx, _log_realm, entry)) = resolve_and_build_log_entry_locked(
                session,
                &level,
                &text,
                &url,
                &target.context_id,
                &target.realm_id,
                &target.user_context,
                ts,
            ) {
                hub::emit_and_buffer_log_locked(session, &log_ctx, &target.user_context, entry);
            }
        }
    }
    if !async_actions.is_empty() {
        super::popup::run_async_actions(hub, sid, async_actions).await;
    }
}

/// Emit and buffer a `log.JavascriptLogEntry` for an uncaught script exception.
pub(crate) async fn emit_script_exception_log(
    hub: &BidiHub,
    sid: &str,
    target: &BidiTargetRef,
    text: &str,
    stack_trace: Option<Value>,
) {
    let entry = javascript_exception_to_log_entry_full(
        text,
        &target.context_id,
        &target.realm_id,
        Some(&target.user_context),
        stack_trace,
        hub::now_millis(),
    );
    let mut guard = hub.lock().await;
    if let Some(session) = guard.sessions.get_mut(sid) {
        hub::emit_and_buffer_log_locked(session, &target.context_id, &target.user_context, entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_dialog_and_nul_sentinels() {
        assert!(console_event_to_log_entry("dialog", "alert", "", "c1", "r1", 10).is_none());
        assert!(
            console_event_to_log_entry("debug", "\0__diting_bidi_ch__:{}", "", "c1", "r1", 10)
                .is_none()
        );
        assert!(
            console_event_to_log_entry("debug", "\0__diting_cdp_ev__:{}", "", "c1", "r1", 10)
                .is_none()
        );
    }

    #[test]
    fn maps_standard_console_methods_and_levels() {
        let cases = [
            ("assert", "error", "assert"),
            ("error", "error", "error"),
            ("warn", "warn", "warn"),
            ("warning", "warn", "warn"),
            ("debug", "debug", "debug"),
            ("trace", "debug", "trace"),
            ("info", "info", "info"),
            ("log", "info", "log"),
            ("dir", "info", "dir"),
            ("dirxml", "info", "dirxml"),
            ("table", "info", "table"),
            ("count", "info", "count"),
            ("timeEnd", "info", "timeEnd"),
            ("group", "info", "group"),
            ("groupCollapsed", "info", "groupCollapsed"),
            ("groupEnd", "info", "groupEnd"),
            ("clear", "info", "clear"),
            ("unknown_method", "info", "log"),
        ];
        for (raw, want_level, want_method) in cases {
            let ev = console_event_to_log_entry(raw, "msg", "https://ex/", "ctx-1", "rlm-1", 42)
                .expect("expected log entry");
            assert_eq!(ev["type"], "console");
            assert_eq!(ev["level"], want_level, "raw={raw}");
            assert_eq!(ev["method"], want_method, "raw={raw}");
            assert_eq!(ev["text"], "msg");
            assert_eq!(ev["timestamp"], 42);
            assert_eq!(
                ev["source"],
                json!({ "realm": "rlm-1", "context": "ctx-1" })
            );
            assert_eq!(ev["args"], json!([{ "type": "string", "value": "msg" }]));
        }
    }

    #[test]
    fn decodes_structured_console_and_javascript_envelopes() {
        let raw = format!(
            "{BIDI_LOG_PREFIX}{}",
            json!({
                "type": "console",
                "level": "info",
                "method": "info",
                "text": "foo 42",
                "args": [
                    { "type": "string", "value": "foo" },
                    { "type": "number", "value": 42 },
                    { "type": "window", "value": { "context": "" } }
                ],
                "stackTrace": { "callFrames": [{ "columnNumber": 1, "functionName": "f", "lineNumber": 2, "url": "https://a/" }] }
            })
        );
        let ev = console_event_to_log_entry_with_uc(
            "log",
            &raw,
            "",
            "ctx-9",
            "rlm-9",
            Some("default"),
            100,
        )
        .expect("decoded console entry");
        assert_eq!(ev["type"], "console");
        assert_eq!(ev["method"], "info");
        assert_eq!(ev["level"], "info");
        assert_eq!(ev["text"], "foo 42");
        assert_eq!(ev["source"]["userContext"], "default");
        assert_eq!(ev["args"][2]["value"]["context"], "ctx-9");
        assert_eq!(ev["stackTrace"]["callFrames"][0]["functionName"], "f");

        let js_raw = format!(
            "{BIDI_LOG_PREFIX}{}",
            json!({
                "type": "javascript",
                "level": "error",
                "text": "Error: boom",
                "stackTrace": { "callFrames": [] }
            })
        );
        let jev = console_event_to_log_entry_with_uc(
            "log",
            &js_raw,
            "",
            "ctx-9",
            "rlm-9",
            Some("default"),
            101,
        )
        .expect("decoded javascript entry");
        assert_eq!(jev["type"], "javascript");
        assert_eq!(jev["level"], "error");
        assert_eq!(jev["text"], "Error: boom");
        assert_eq!(jev["source"]["userContext"], "default");
    }

    #[test]
    fn builds_javascript_exception_entry() {
        let ev =
            javascript_exception_to_log_entry("ReferenceError: x is not defined", "c1", "r1", 99);
        assert_eq!(
            ev,
            json!({
                "type": "javascript",
                "level": "error",
                "source": { "realm": "r1", "context": "c1" },
                "text": "ReferenceError: x is not defined",
                "timestamp": 99,
            })
        );
    }

    #[test]
    fn internal_dom_envelopes_parse_popup_close_file_dialog_and_cookie() {
        use super::super::popup::BidiAsyncAction;
        let mut session = BidiSession {
            id: "s1".to_string(),
            is_standalone: true,
            default_user_context: "default".to_string(),
            user_contexts: Default::default(),
            contexts: Default::default(),
            context_order: Vec::new(),
            clients: Default::default(),
            intercepts: Default::default(),
            bidi_init_scripts: Default::default(),
            accept_insecure_certs: false,
            unhandled_prompt_behavior: Value::Null,
            cache_behavior_global: "default".to_string(),
            extras: Default::default(),
        };
        session.extras.child_frames.insert(
            "iframe-1".to_string(),
            super::hub::BidiChildFrame {
                frame_id: "iframe-1".to_string(),
                parent_context_id: "top-1".to_string(),
                top_context_id: "top-1".to_string(),
                user_context: "default".to_string(),
                url: "https://example.com/frame".to_string(),
                realm_id: "realm-iframe-1".to_string(),
                sandbox_realms: Default::default(),
                pending_nav: None,
            },
        );

        let pop_act = handle_bidi_internal_ev_locked(
            &mut session,
            "top-1",
            "default",
            r#"{"e":"popup","id":"pop-9","u":"https://ex/p","r":"https://ex/p","feat":"popup","tb":false}"#,
            100,
        );
        assert!(matches!(
            pop_act,
            Some(BidiAsyncAction::OpenPopup { ref opener_id, ref popup_id, .. })
                if opener_id == "top-1" && popup_id == "pop-9"
        ));

        let close_act = handle_bidi_internal_ev_locked(
            &mut session,
            "pop-9",
            "default",
            r#"{"e":"windowClose"}"#,
            101,
        );
        assert!(matches!(
            close_act,
            Some(BidiAsyncAction::CloseContext { ref context_id }) if context_id == "pop-9"
        ));

        let ck_act = handle_bidi_internal_ev_locked(
            &mut session,
            "top-1",
            "default",
            r#"{"e":"cookieDefaultSS","n":"foo","d":"example.com","p":"/"}"#,
            102,
        );
        assert!(matches!(
            ck_act,
            Some(BidiAsyncAction::DocCookieDefaultSameSite { ref name, ref domain, .. })
                if name == "foo" && domain == "example.com"
        ));

        // Child iframe console log resolves frame_id + child realm_id.
        let frame_log = format!(
            "{BIDI_LOG_PREFIX}{}",
            json!({
                "type": "console",
                "level": "info",
                "method": "log",
                "text": "from iframe",
                "c": "iframe-1",
                "args": [{"type": "string", "value": "from iframe"}]
            })
        );
        let (ctx, rlm, entry) = resolve_and_build_log_entry_locked(
            &session,
            "log",
            &frame_log,
            "",
            "top-1",
            "realm-top",
            "default",
            200,
        )
        .expect("resolved iframe console log");
        assert_eq!(ctx, "iframe-1");
        assert_eq!(rlm, "realm-iframe-1");
        assert_eq!(entry["source"]["context"], "iframe-1");
        assert_eq!(entry["source"]["realm"], "realm-iframe-1");
    }
}
