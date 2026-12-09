//! `Tracing.*` at either level. Chrome's tracing is browser-global: one
//! recording at a time, owned by the session that started it; any other
//! `Tracing.start` is refused until it ends. Output goes to the owner, and
//! `ReturnAsStream` output is a handle on the hub's own `IO` table (read
//! with `IO.read` at any level).

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::params::optional_string;
use super::{deliver, ok, Failure, Out, SharedHub};

/// The recording in progress.
pub(super) struct Recording {
    client: u64,
    level: Option<String>,
    started_us: u64,
    mode: String,
    syncs: Vec<(String, u64)>,
}

impl Recording {
    pub(super) fn owner(&self) -> u64 {
        self.client
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

pub(super) async fn handle(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Tracing.start" => {
            let mode = optional_string(params, "transferMode")?
                .unwrap_or("ReportEvents")
                .to_string();
            let mut guard = hub.lock().await;
            if guard.recording.is_some() {
                return Err(Failure::from(
                    "Tracing has already been started (possibly in another tab).",
                ));
            }
            let level = guard.level(session);
            guard.recording = Some(Recording {
                client,
                level,
                started_us: now_us(),
                mode,
                syncs: Vec::new(),
            });
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Tracing.recordClockSyncMarker" => {
            let sync = super::params::string(params, "syncId")?.to_string();
            let mut guard = hub.lock().await;
            match guard.recording.as_mut() {
                Some(rec) => rec.syncs.push((sync, now_us())),
                None => return Err(Failure::from("Tracing is not started")),
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Tracing.end" => {
            let (rec, streams) = {
                let mut guard = hub.lock().await;
                let level = guard.level(session);
                match guard.recording.take() {
                    Some(rec) if rec.client == client && rec.level == level => {
                        (rec, guard.io.clone())
                    }
                    other => {
                        guard.recording = other;
                        return Err(Failure::from("Tracing is not started"));
                    }
                }
            };
            let end_us = now_us().max(rec.started_us + 1);
            let mut events = vec![
                json!({"cat": "__metadata", "name": "process_name", "ph": "M", "pid": 1, "tid": 0,
                       "ts": 0, "args": {"name": "Browser"}}),
                json!({"cat": "__metadata", "name": "thread_name", "ph": "M", "pid": 1, "tid": 1,
                       "ts": 0, "args": {"name": "CrRendererMain"}}),
                json!({"cat": "disabled-by-default-devtools.timeline", "name": "TracingStartedInBrowser",
                       "ph": "I", "pid": 1, "tid": 1, "ts": rec.started_us,
                       "args": {"data": {"frameTreeNodeId": 1, "frames": []}}}),
                json!({"cat": "devtools.timeline", "name": "RunTask", "ph": "X", "pid": 1, "tid": 1,
                       "ts": rec.started_us, "dur": end_us - rec.started_us, "args": {}}),
            ];
            for (sync, ts) in &rec.syncs {
                events.push(
                    json!({"cat": "__metadata", "name": "clock_sync", "ph": "c", "pid": 1,
                    "tid": 1, "ts": ts, "args": {"sync_id": sync, "issue_ts": ts}}),
                );
            }
            // The reply goes first; the trace follows it.
            let mut out = Out::from_frames(vec![ok(id, session, json!({}))]);
            let handle = if rec.mode == "ReturnAsStream" {
                let payload = json!({ "traceEvents": events }).to_string().into_bytes();
                Some(super::fetch::register_io_stream(&streams, payload).await)
            } else {
                None
            };
            let guard = hub.lock().await;
            let to = (rec.client, rec.level.clone());
            if let Some(handle) = handle {
                deliver(
                    &guard,
                    &mut out,
                    client,
                    to,
                    "Tracing.tracingComplete",
                    json!({ "dataLossOccurred": false, "stream": handle }),
                );
            } else {
                deliver(
                    &guard,
                    &mut out,
                    client,
                    to.clone(),
                    "Tracing.dataCollected",
                    json!({ "value": events }),
                );
                deliver(
                    &guard,
                    &mut out,
                    client,
                    to,
                    "Tracing.tracingComplete",
                    json!({ "dataLossOccurred": false }),
                );
            }
            Ok(out)
        }
        "Tracing.getCategories" => Ok(Out::from_frames(vec![ok(
            id,
            session,
            json!({ "categories": ["__metadata", "devtools.timeline", "v8.execute", "blink.user_timing"] }),
        )])),
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
