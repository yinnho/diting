//! `Tracing.*` at either level. Chrome's tracing is browser-global: one
//! recording at a time, owned by the session that started it; any other
//! `Tracing.start` is refused until it ends. Output goes to the owner, and
//! `ReturnAsStream` output is a handle on the hub's own `IO` table (read
//! with `IO.read` at any level).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::params::optional_string;
use super::{deliver, ok, Failure, Out, SharedHub};

static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// The recording in progress.
pub(super) struct Recording {
    client: u64,
    level: Option<String>,
    started_us: u64,
    mode: String,
    cpu_profiler: bool,
    profiled_targets: HashSet<String>,
    captured_profiles: Vec<Value>,
    syncs: Vec<(String, u64)>,
}

impl Recording {
    pub(super) fn owner(&self) -> u64 {
        self.client
    }

    pub(super) fn level_is(&self, level: Option<&str>) -> bool {
        self.level.as_deref() == level
    }

    pub(super) fn is_cpu_profiler(&self) -> bool {
        self.cpu_profiler
    }
}

fn wants_cpu_profiler(params: &Value) -> bool {
    if let Some(cats) = params.get("categories").and_then(Value::as_str) {
        if cats.contains("v8.cpu_profiler") {
            return true;
        }
    }
    if let Some(tc) = params.get("traceConfig").and_then(Value::as_object) {
        if let Some(inc) = tc.get("includedCategories").and_then(Value::as_array) {
            if inc
                .iter()
                .filter_map(Value::as_str)
                .any(|c| c.contains("v8.cpu_profiler"))
            {
                return true;
            }
        }
    }
    false
}

fn cpu_profile_to_trace_events(profile: &Value, tid: u64) -> Vec<Value> {
    let nodes = profile
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let samples = profile
        .get("samples")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let time_deltas = profile
        .get("timeDeltas")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if samples.is_empty() || nodes.is_empty() {
        return Vec::new();
    }
    let start_time = profile
        .get("startTime")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| now_us() as i64);
    let end_time = profile
        .get("endTime")
        .and_then(Value::as_i64)
        .unwrap_or(start_time + 1);
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let profile_id = format!("0x{seq:x}");
    vec![
        json!({
            "cat": "disabled-by-default-v8.cpu_profiler",
            "name": "Profile",
            "ph": "P",
            "pid": 1,
            "tid": tid,
            "id": profile_id,
            "ts": start_time,
            "args": {
                "data": {
                    "source": "Internal",
                    "startTime": start_time,
                }
            }
        }),
        json!({
            "cat": "disabled-by-default-v8.cpu_profiler",
            "name": "ProfileChunk",
            "ph": "P",
            "pid": 1,
            "tid": tid,
            "id": profile_id,
            "ts": end_time,
            "args": {
                "data": {
                    "source": "Internal",
                    "cpuProfile": {
                        "nodes": nodes,
                        "samples": samples,
                    },
                    "timeDeltas": time_deltas,
                }
            }
        }),
    ]
}

/// Start V8 CPU profiler on `target_id` if a CPU-profiled trace is active.
pub(super) async fn maybe_start_page_profiler(hub: &SharedHub, target_id: &str) {
    let active = {
        let guard = hub.lock().await;
        guard.recording.as_ref().is_some_and(|rec| rec.cpu_profiler)
    };
    if !active {
        return;
    }
    let _ =
        super::inspector_v8::call_target_raw(hub, target_id, "Profiler.enable", json!({})).await;
    let _ = super::inspector_v8::call_target_raw(
        hub,
        target_id,
        "Profiler.setSamplingInterval",
        json!({ "interval": 100 }),
    )
    .await;
    if super::inspector_v8::call_target_raw(hub, target_id, "Profiler.start", json!({}))
        .await
        .is_some()
    {
        let mut guard = hub.lock().await;
        if let Some(rec) = guard.recording.as_mut() {
            rec.profiled_targets.insert(target_id.to_string());
        }
    }
}

/// Stop V8 CPU profiler on `target_id` and save its events into the active trace
/// before navigation replaces the isolate or target teardown destroys it.
pub(super) async fn maybe_harvest_page_profiler(hub: &SharedHub, target_id: &str) {
    let tracked = {
        let mut guard = hub.lock().await;
        guard
            .recording
            .as_mut()
            .is_some_and(|rec| rec.cpu_profiler && rec.profiled_targets.remove(target_id))
    };
    if !tracked {
        return;
    }
    if let Some(res) =
        super::inspector_v8::call_target_raw(hub, target_id, "Profiler.stop", json!({})).await
    {
        if let Some(profile) = res.get("profile") {
            let evs = cpu_profile_to_trace_events(profile, 1);
            if !evs.is_empty() {
                let mut guard = hub.lock().await;
                if let Some(rec) = guard.recording.as_mut() {
                    const MAX_CAPTURED_PROFILES: usize = 256;
                    let room = MAX_CAPTURED_PROFILES.saturating_sub(rec.captured_profiles.len());
                    if room > 0 {
                        rec.captured_profiles.extend(evs.into_iter().take(room));
                    }
                }
            }
        }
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
            if !matches!(mode.as_str(), "ReportEvents" | "ReturnAsStream") {
                return Err(Failure::Invalid(format!("Invalid transferMode: {mode}")));
            }
            let cpu_profiler = wants_cpu_profiler(params);
            let open_targets: Vec<String> = {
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
                    cpu_profiler,
                    profiled_targets: HashSet::new(),
                    captured_profiles: Vec::new(),
                    syncs: Vec::new(),
                });
                if cpu_profiler {
                    guard.pages.keys().cloned().collect()
                } else {
                    Vec::new()
                }
            };
            if cpu_profiler {
                diting::diting_js::set_worker_cpu_profiler_active(true);
            }
            for target_id in open_targets {
                maybe_start_page_profiler(&hub, &target_id).await;
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Tracing.recordClockSyncMarker" => {
            const MAX_SYNC_ID_BYTES: usize = 256;
            const MAX_TRACE_SYNC_MARKERS: usize = 10_000;
            let sync = super::params::string(params, "syncId")?.to_string();
            if sync.len() > MAX_SYNC_ID_BYTES {
                return Err(Failure::Invalid(
                    "syncId exceeds maximum length".to_string(),
                ));
            }
            let mut guard = hub.lock().await;
            match guard.recording.as_mut() {
                Some(rec) => {
                    if rec.syncs.len() < MAX_TRACE_SYNC_MARKERS {
                        rec.syncs.push((sync, now_us()));
                    }
                }
                None => return Err(Failure::from("Tracing is not started")),
            }
            Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
        }
        "Tracing.end" => {
            let (was_cpu_profiler, profiled, streams) = {
                let guard = hub.lock().await;
                let level = guard.level(session);
                match guard.recording.as_ref() {
                    Some(rec) if rec.client == client && rec.level == level => (
                        rec.cpu_profiler,
                        if rec.cpu_profiler {
                            rec.profiled_targets.iter().cloned().collect::<Vec<_>>()
                        } else {
                            Vec::new()
                        },
                        guard.io.clone(),
                    ),
                    _ => return Err(Failure::from("Tracing is not started")),
                }
            };
            let mut harvested = Vec::new();
            for (idx, target_id) in profiled.iter().enumerate() {
                if let Some(res) = super::inspector_v8::call_target_raw(
                    &hub,
                    target_id,
                    "Profiler.stop",
                    json!({}),
                )
                .await
                {
                    if let Some(profile) = res.get("profile") {
                        harvested.extend(cpu_profile_to_trace_events(profile, (idx + 1) as u64));
                    }
                }
            }
            if was_cpu_profiler {
                let worker_raw = diting::diting_js::stop_and_harvest_worker_cpu_profiles().await;
                for (w_idx, raw_json) in worker_raw.iter().enumerate() {
                    if let Ok(parsed) = serde_json::from_str::<Value>(raw_json) {
                        if let Some(profile) = parsed
                            .get("result")
                            .and_then(|r| r.get("profile"))
                            .or_else(|| parsed.get("profile"))
                        {
                            harvested
                                .extend(cpu_profile_to_trace_events(profile, 100 + w_idx as u64));
                        }
                    }
                }
            }
            let rec = {
                let mut guard = hub.lock().await;
                let level = guard.level(session);
                match guard.recording.take() {
                    Some(rec) if rec.client == client && rec.level == level => rec,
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
            events.extend(rec.captured_profiles);
            events.extend(harvested);
            // The reply goes first; the trace follows it.
            let mut out = Out::from_frames(vec![ok(id, session, json!({}))]);
            let handle = if rec.mode == "ReturnAsStream" {
                let payload = json!({ "traceEvents": events, "metadata": {} })
                    .to_string()
                    .into_bytes();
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
                    json!({
                        "dataLossOccurred": false,
                        "stream": handle,
                        "traceFormat": "json",
                        "streamCompression": "none",
                    }),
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
            json!({ "categories": [
                "__metadata",
                "devtools.timeline",
                "disabled-by-default-devtools.timeline",
                "disabled-by-default-v8.cpu_profiler",
                "v8.execute",
                "blink.user_timing",
            ] }),
        )])),
        _ => Err(Failure::NotFound(method.to_string())),
    }
}
