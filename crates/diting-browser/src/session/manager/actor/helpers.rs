//! Bounded session recorder trimming, storage-seed parsing, and active-worker
//! registration guard for `SessionActor`.

use std::collections::HashMap;

use serde_json::Value;

use super::super::super::record::RecordedAction;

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
}

impl WorkerActiveSessionReg {
    pub(super) fn register(
        session_id: String,
        active_slot: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) -> Self {
        super::super::pause_eval::register_worker_active_session(&session_id, active_slot);
        Self { session_id }
    }
}

impl Drop for WorkerActiveSessionReg {
    fn drop(&mut self) {
        super::super::pause_eval::clear_worker_active_session(&self.session_id);
    }
}
