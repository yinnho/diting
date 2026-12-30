//! Bounded session recorder trimming, storage-seed parsing, and active-worker
//! registration guard for `SessionActor`.

use std::collections::HashMap;

use serde_json::Value;

use super::super::super::record::RecordedAction;

/// Apply session-creation overrides (`user_agent`, `locale`, `timezone`,
/// `geolocation`, `viewport` / `mobile`) to `page` BEFORE the initial
/// `start_url` navigation so even the first HTTP request and inline scripts
/// observe the requested persona/location.
pub(super) async fn apply_launch_overrides(
    page: &mut crate::page::Page,
    overrides: crate::runtime_pool::SessionOverrides,
    recorder: &mut Vec<RecordedAction>,
) {
    if let Some(ua) = overrides.user_agent.as_deref()
        && !ua.is_empty()
    {
        page.inner.set_user_agent_override(ua, None, None).await;
    }
    let has_explicit_locale = overrides
        .locale
        .as_deref()
        .is_some_and(|raw| diting::locale::normalize_locale_override(raw).is_some());
    if let Some(raw_locale) = overrides.locale.as_deref()
        && let Some((primary, accept_lang)) = diting::locale::normalize_locale_override(raw_locale)
    {
        page.inner.set_session_locale(&primary, &accept_lang).await;
    }
    if let Some(geo) = overrides.geolocation {
        page.inner.set_geolocation_override(Some(geo));
    }
    if let Some(tz) = overrides.timezone.filter(|tz| !tz.is_empty()) {
        page.inner.set_timezone_override(Some(tz));
    } else if let Some((lat, lon, _)) = overrides.geolocation {
        let inferred = diting::locale::infer_timezone_from_geo(lat, lon);
        page.inner.set_timezone_override(Some(inferred.to_string()));
    } else if !has_explicit_locale
        && !diting::locale::has_explicit_locale_env()
        && let Some(env_tz) = diting::locale::default_timezone_from_env()
    {
        page.inner.set_timezone_override(Some(env_tz));
    }
    if let Some((w, h, mobile)) = overrides.viewport {
        let ew = w.unwrap_or(if mobile { 390 } else { 1440 }).clamp(1, 16384);
        let eh = h.unwrap_or(if mobile { 844 } else { 900 }).clamp(1, 16384);
        page.set_viewport_override(ew as f32, eh as f32, mobile, None);
        if mobile {
            let orient = if ew >= eh {
                ("landscape-primary", 0)
            } else {
                ("portrait-primary", 0)
            };
            page.inner
                .set_screen_override(Some((ew as f32, eh as f32)), Some(orient));
        }
        recorder.push(RecordedAction::Viewport {
            width: Some(ew),
            height: Some(eh),
            mobile,
        });
    }
}

/// Bounds on `SessionActor.recorder` so long-running sessions or repeated large
/// `SetContent`/`Eval` payloads cannot pin unbounded heap memory.
#[cfg(test)]
pub(super) const MAX_RECORDER_ENTRIES: usize = 512;
#[cfg(not(test))]
const MAX_RECORDER_ENTRIES: usize = 512;
#[cfg(test)]
pub(super) const MAX_RECORDER_BYTES: usize = 2 * 1024 * 1024;
#[cfg(not(test))]
const MAX_RECORDER_BYTES: usize = 2 * 1024 * 1024;
#[cfg(test)]
pub(super) const MAX_RECORDED_SET_CONTENT_BYTES: usize = 64 * 1024;
#[cfg(not(test))]
const MAX_RECORDED_SET_CONTENT_BYTES: usize = 64 * 1024;

pub(super) fn truncate_recorded_html(html: String) -> String {
    if html.len() <= MAX_RECORDED_SET_CONTENT_BYTES {
        return html;
    }
    let mut cut = MAX_RECORDED_SET_CONTENT_BYTES;
    while cut > 0 && !html.is_char_boundary(cut) {
        cut -= 1;
    }
    format!(
        "{}<!-- truncated ({} bytes total) -->",
        &html[..cut],
        html.len()
    )
}

pub(super) fn recorded_action_bytes(action: &RecordedAction) -> usize {
    match action {
        RecordedAction::Create { .. } => 0,
        RecordedAction::Navigate { url, .. } => url.len(),
        RecordedAction::SetContent { html, .. } => html.len(),
        RecordedAction::Input { text, .. } => text.len(),
        RecordedAction::Eval { script } => script.len(),
        RecordedAction::SetFiles {
            selector, names, ..
        } => {
            selector.as_ref().map_or(0, String::len) + names.iter().map(String::len).sum::<usize>()
        }
        RecordedAction::Scroll { direction, .. } => direction.len(),
        RecordedAction::Click { .. }
        | RecordedAction::ClickXY { .. }
        | RecordedAction::Drag { .. }
        | RecordedAction::Viewport { .. } => 64,
    }
}

pub(super) fn trim_recorder(recorder: &mut Vec<RecordedAction>) {
    // Keep entry 0 (RecordedAction::Create): replay/export needs it to rebuild
    // the session.
    if recorder.len() > MAX_RECORDER_ENTRIES {
        let drop_n = recorder.len() - MAX_RECORDER_ENTRIES;
        recorder.drain(1..1 + drop_n);
    }
    let mut total_bytes: usize = recorder.iter().skip(1).map(recorded_action_bytes).sum();
    if total_bytes > MAX_RECORDER_BYTES {
        let mut drop_n = 0usize;
        for action in recorder.iter().skip(1) {
            if total_bytes <= MAX_RECORDER_BYTES {
                break;
            }
            total_bytes = total_bytes.saturating_sub(recorded_action_bytes(action));
            drop_n += 1;
        }
        if drop_n > 0 {
            recorder.drain(1..1 + drop_n);
        }
    }
    if recorder.capacity() > MAX_RECORDER_ENTRIES * 2 {
        recorder.shrink_to(MAX_RECORDER_ENTRIES);
    }
}

/// Parse a storage seed JSON blob (`{"origin"?, "local_storage"?, "session_storage"?}`)
/// into `(origin, local_storage, session_storage)` for pre-script injection inside
/// `Page::init_js`.
pub(super) fn parse_storage_seed(
    blob: &Value,
) -> (
    Option<String>,
    HashMap<String, String>,
    HashMap<String, String>,
) {
    let origin = blob
        .get("origin")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let parse_map = |key: &str| -> HashMap<String, String> {
        blob.get(key)
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .map(|(k, v)| {
                        let s = match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        (k.clone(), s)
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    (
        origin,
        parse_map("local_storage"),
        parse_map("session_storage"),
    )
}

pub(super) struct WorkerActiveSessionReg {
    session_id: String,
    actor_gen: u64,
}

impl WorkerActiveSessionReg {
    pub(super) fn register(
        session_id: String,
        actor_gen: u64,
        active_slot: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) -> Self {
        super::super::pause_eval::register_worker_active_session_gen(
            &session_id,
            actor_gen,
            active_slot,
        );
        Self {
            session_id,
            actor_gen,
        }
    }
}

impl Drop for WorkerActiveSessionReg {
    fn drop(&mut self) {
        super::super::pause_eval::clear_pause_handle_if_gen(&self.session_id, self.actor_gen);
        super::super::pause_eval::clear_isolate_handle_if_gen(&self.session_id, self.actor_gen);
        super::super::pause_eval::clear_session_worker_handles_if_gen(
            &self.session_id,
            self.actor_gen,
        );
        super::super::pause_eval::clear_worker_active_session_if_gen(
            &self.session_id,
            self.actor_gen,
        );
    }
}

/// Quiet-period idle shrink threshold (ms of uninterrupted V8 silence).
pub(super) const QUIET_SHRINK_IDLE_MS: u64 = 1000;
/// Time without working commands before a noisy page (whose `<1s` timers or
/// heartbeats keep resetting `idle_ms`) triggers a backstop heap/cache shrink.
pub(super) const NOISY_SHRINK_IDLE_CMD_SECS: u64 = 15;
/// Cooldown between noisy-idle backstop shrinks so timer-heavy tabs reclaim
/// V8/Rust heap periodically without burning CPU on repeated GCs.
pub(super) const NOISY_SHRINK_COOLDOWN_SECS: u64 = 30;
/// Minimum pause after a working command before the long-interval polled
/// backstop may fire (never interrupts back-to-back RPC bursts).
pub(super) const ACTIVE_NOISY_SHRINK_CMD_GAP_SECS: u64 = 3;
/// Maximum interval between shrinks on a noisy page that is also polled by
/// an agent every ~10–20s.
pub(super) const ACTIVE_NOISY_SHRINK_COOLDOWN_SECS: u64 = 60;

#[cfg(feature = "screenshot")]
pub(super) const TIER1_QUIET_IDLE_MS: u64 = 200;
#[cfg(feature = "screenshot")]
pub(super) const TIER1_NOISY_BACKSTOP_MS: u64 = 1000;
#[cfg(feature = "screenshot")]
pub(super) const TIER1_LONG_ASYNC_BACKSTOP_SECS: u64 = 5;
#[cfg(feature = "screenshot")]
pub(super) const TIER2_QUIET_WAIT_SECS: u64 = 5;
#[cfg(feature = "screenshot")]
pub(super) const TIER2_LONG_ASYNC_WAIT_SECS: u64 = 30;
#[cfg(feature = "screenshot")]
pub(super) const TIER2_LONG_ASYNC_RECENT_SOLVE_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IdleShrinkTrigger {
    None,
    /// Tab had >= 1s of uninterrupted V8 silence: shrink and enter `deep_idle`.
    Quiet,
    /// Tab has active timers/heartbeats resetting `idle_ms`: reclaim on a low-frequency
    /// cooldown without marking the tab `deep_idle`.
    NoisyBackstop,
}

/// Decide whether an idle pump tick should run `shrink_js_heap_with_gc` + `release_to_os`.
///
/// Requires `drain_budget == 0 && !shrunk_this_idle`:
/// - `Quiet`: >= 1000ms with zero V8 execution (existing #276 fast path).
/// - `NoisyBackstop`: breaks starvation when periodic `<1s` timers reset `idle_ms` —
///   either after 15s with no working commands (30s cooldown), or after 60s since the
///   previous shrink (or session start) during any >= 3s gap between commands.
pub(super) fn classify_idle_shrink(
    drain_budget: u64,
    shrunk_this_idle: bool,
    idle_ms: u64,
    cmd_idle: std::time::Duration,
    last_shrink_elapsed: Option<std::time::Duration>,
    session_elapsed: std::time::Duration,
) -> IdleShrinkTrigger {
    if drain_budget != 0 || shrunk_this_idle {
        return IdleShrinkTrigger::None;
    }
    if idle_ms >= QUIET_SHRINK_IDLE_MS {
        return IdleShrinkTrigger::Quiet;
    }
    if cmd_idle >= std::time::Duration::from_secs(NOISY_SHRINK_IDLE_CMD_SECS)
        && last_shrink_elapsed
            .is_none_or(|d| d >= std::time::Duration::from_secs(NOISY_SHRINK_COOLDOWN_SECS))
    {
        return IdleShrinkTrigger::NoisyBackstop;
    }
    let since_last_or_start = last_shrink_elapsed.unwrap_or(session_elapsed);
    if cmd_idle >= std::time::Duration::from_secs(ACTIVE_NOISY_SHRINK_CMD_GAP_SECS)
        && since_last_or_start >= std::time::Duration::from_secs(ACTIVE_NOISY_SHRINK_COOLDOWN_SECS)
    {
        return IdleShrinkTrigger::NoisyBackstop;
    }
    IdleShrinkTrigger::None
}

/// Tier 1 layout-run & decoded-RGBA release decision:
/// - Quiet (`!async_busy`): 200ms quiet + 200ms since last command/screenshot.
/// - Noisy timer backstop (`!async_busy`): 1s since cache seen + 1s since last command/screenshot.
/// - Long-polling async backstop (`async_busy`): 5s since cache seen + 5s since last
///   command/screenshot, so a hanging long-poll XHR/SSE never pins layout trees and up to
///   32 MiB of decoded RGBA8 pixels indefinitely.
#[cfg(feature = "screenshot")]
pub(super) fn should_release_layout_run(
    async_busy: bool,
    layout_idle_ms: u64,
    release_idle: std::time::Duration,
    cache_seen_elapsed: std::time::Duration,
) -> bool {
    let quiet_ready = !async_busy
        && layout_idle_ms >= TIER1_QUIET_IDLE_MS
        && release_idle >= std::time::Duration::from_millis(TIER1_QUIET_IDLE_MS);
    let noisy_backstop = !async_busy
        && release_idle >= std::time::Duration::from_millis(TIER1_NOISY_BACKSTOP_MS)
        && cache_seen_elapsed >= std::time::Duration::from_millis(TIER1_NOISY_BACKSTOP_MS);
    let long_async_backstop = async_busy
        && release_idle >= std::time::Duration::from_secs(TIER1_LONG_ASYNC_BACKSTOP_SECS)
        && cache_seen_elapsed >= std::time::Duration::from_secs(TIER1_LONG_ASYNC_BACKSTOP_SECS);
    quiet_ready || noisy_backstop || long_async_backstop
}

/// Tier 2 parsed-stylesheet / DomTree / image-dims release decision:
/// - Quiet (`!async_busy`): 5s parse-idle, 5s since last command, no solve within 5s.
/// - Long-polling async backstop (`async_busy`): 30s parse-idle, 30s since last command,
///   and no solve within 15s.
#[cfg(feature = "screenshot")]
pub(super) fn should_release_layout_parse(
    async_busy: bool,
    parse_idle_elapsed: std::time::Duration,
    cmd_idle: std::time::Duration,
    had_recent_solve_5s: bool,
    had_recent_solve_15s: bool,
) -> bool {
    if !async_busy {
        let wait = std::time::Duration::from_secs(TIER2_QUIET_WAIT_SECS);
        parse_idle_elapsed >= wait && cmd_idle >= wait && !had_recent_solve_5s
    } else {
        let wait = std::time::Duration::from_secs(TIER2_LONG_ASYNC_WAIT_SECS);
        parse_idle_elapsed >= wait && cmd_idle >= wait && !had_recent_solve_15s
    }
}
