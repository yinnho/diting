//! Cooperative sliced `SessionCommand::Wait` helpers split out of `manager.rs`
//! so short wait slices yield the session actor queue between polls for
//! concurrent `/qr`, `/screenshot`, and `/live` requests.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::commands::SessionCommand;
use super::super::state::SessionError;
use super::{send_command, SessionManager};

/// Maximum per-slice duration for cooperative waits. One 120ms slice runs a
/// predicate check, pumps the page event loop once (150ms), and returns to the
/// actor's `mpsc::recv()` loop so concurrent `/session/:id/qr`, `/screenshot`,
/// and `/live` commands are serviced within ~160ms instead of queueing behind
/// a 120-180s blocking `wait`.
const COOPERATIVE_WAIT_SLICE_MS: u64 = 120;

enum WaitSliceStep {
    Matched(String),
    Continue(Option<String>),
    Fail(SessionError),
}

struct WaitSliceSpec<'a> {
    started: Instant,
    deadline: Instant,
    timeout_ms: u64,
    selector: Option<&'a str>,
    predicate: Option<&'a str>,
}

fn eval_wait_slice_result(
    res: Result<String, SessionError>,
    slice_ms: u64,
    spec: &WaitSliceSpec<'_>,
    last_error: Option<String>,
) -> WaitSliceStep {
    match res {
        Ok(text) => {
            let elapsed = spec.started.elapsed().as_millis() as u64;
            if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("elapsed_ms".into(), serde_json::json!(elapsed));
                    return WaitSliceStep::Matched(v.to_string());
                }
            }
            WaitSliceStep::Matched(text)
        }
        Err(SessionError::Command(msg)) => {
            let slice_prefix = format!("timeout after {slice_ms}ms waiting for ");
            if !msg.starts_with(&slice_prefix) {
                return WaitSliceStep::Fail(SessionError::Command(msg));
            }
            let updated_err = if let Some(pos) = msg.rfind(" (last error: ") {
                let tail = &msg[pos + " (last error: ".len()..];
                Some(tail.strip_suffix(')').unwrap_or(tail).to_string())
            } else {
                last_error
            };
            if Instant::now() >= spec.deadline {
                let what = spec
                    .selector
                    .map(|s| format!("selector \"{s}\""))
                    .unwrap_or_else(|| format!("predicate \"{}\"", spec.predicate.unwrap_or("")));
                let mut out = format!("timeout after {}ms waiting for {what}", spec.timeout_ms);
                if let Some(e) = updated_err {
                    out.push_str(&format!(" (last error: {e})"));
                }
                return WaitSliceStep::Fail(SessionError::Command(out));
            }
            WaitSliceStep::Continue(updated_err)
        }
        Err(other) => WaitSliceStep::Fail(other),
    }
}

/// Run `SessionCommand::Wait` in short cooperative slices up to `timeout_ms`
/// (clamped to `1..=300_000`) via [`send_command`], yielding the session actor
/// queue between slices so concurrent `/qr`, `/screenshot`, and `/live`
/// requests are never starved.
pub(crate) async fn wait_cooperative(
    session_id: &str,
    selector: Option<String>,
    predicate: Option<String>,
    timeout_ms: u64,
) -> Result<String, SessionError> {
    if selector.is_some() == predicate.is_some() {
        return Err(SessionError::Command(
            "wait takes exactly one of `selector` or `predicate`".to_string(),
        ));
    }
    let timeout_ms = timeout_ms.clamp(1, 300_000);
    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let spec = WaitSliceSpec {
        started,
        deadline,
        timeout_ms,
        selector: selector.as_deref(),
        predicate: predicate.as_deref(),
    };
    let mut last_error: Option<String> = None;
    loop {
        let remaining_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u64;
        let slice_ms = remaining_ms.clamp(1, COOPERATIVE_WAIT_SLICE_MS);
        let sel = selector.clone();
        let pred = predicate.clone();
        let res = send_command(session_id, |reply| SessionCommand::Wait {
            selector: sel,
            predicate: pred,
            timeout_ms: slice_ms,
            reply,
        })
        .await;
        match eval_wait_slice_result(res, slice_ms, &spec, last_error.take()) {
            WaitSliceStep::Matched(text) => return Ok(text),
            WaitSliceStep::Continue(err) => {
                last_error = err;
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            WaitSliceStep::Fail(e) => return Err(e),
        }
    }
}

impl SessionManager {
    /// Same cooperative wait contract as [`wait_cooperative`], targeting this
    /// local [`SessionManager`] instance (used by in-process flow tests).
    pub(crate) async fn wait_cooperative(
        &mut self,
        session_id: &str,
        selector: Option<String>,
        predicate: Option<String>,
        timeout_ms: u64,
    ) -> Result<String, SessionError> {
        if selector.is_some() == predicate.is_some() {
            return Err(SessionError::Command(
                "wait takes exactly one of `selector` or `predicate`".to_string(),
            ));
        }
        let timeout_ms = timeout_ms.clamp(1, 300_000);
        let started = Instant::now();
        let deadline = started + Duration::from_millis(timeout_ms);
        let spec = WaitSliceSpec {
            started,
            deadline,
            timeout_ms,
            selector: selector.as_deref(),
            predicate: predicate.as_deref(),
        };
        let mut last_error: Option<String> = None;
        loop {
            let remaining_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u64;
            let slice_ms = remaining_ms.clamp(1, COOPERATIVE_WAIT_SLICE_MS);
            let sel = selector.clone();
            let pred = predicate.clone();
            let res = self
                .send(session_id, |reply| SessionCommand::Wait {
                    selector: sel,
                    predicate: pred,
                    timeout_ms: slice_ms,
                    reply,
                })
                .await;
            match eval_wait_slice_result(res, slice_ms, &spec, last_error.take()) {
                WaitSliceStep::Matched(text) => return Ok(text),
                WaitSliceStep::Continue(err) => {
                    last_error = err;
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                WaitSliceStep::Fail(e) => return Err(e),
            }
        }
    }
}
