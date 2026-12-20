//! Bounded console/network/response-body telemetry buffers shared between
//! Dedicated Web Worker threads and their parent [`crate::worker_thread::JsWorkerSupervisor`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::ops::{JsNetworkEvent, JsState, StoredNetworkResponseBody};

pub(crate) const MAX_WORKER_CONSOLE_CALLS: usize = 2048;
const MAX_WORKER_NETWORK_EVENTS: usize = 4096;
const MAX_WORKER_RESPONSE_BODIES: usize = 128;
pub(crate) const MAX_WORKER_RESPONSE_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct WorkerTelemetrySink {
    pub(crate) network_epoch: AtomicU64,
}

impl WorkerTelemetrySink {
    pub(crate) fn ingest_from_state(
        &self,
        wid: &str,
        inner: &Mutex<WorkerTelemetryInner>,
        state: &mut JsState,
    ) {
        let has_console = !state.pending_console_calls.is_empty();
        let has_events = !state.js_network_events.is_empty();
        let has_bodies = !state.network_response_bodies.is_empty();
        if !has_console && !has_events && !has_bodies {
            return;
        }
        if has_events {
            self.network_epoch
                .fetch_add(state.js_network_events.len() as u64, Ordering::Relaxed);
        }
        let Ok(mut g) = inner.lock() else {
            return;
        };
        if has_console {
            for (level, msg, _url) in state.pending_console_calls.drain(..) {
                if msg.starts_with('\0') {
                    if msg.starts_with("\0__diting_cdp_ev__:") {
                        g.push_console_call(level, msg, String::new());
                    }
                } else {
                    let ev = serde_json::json!({
                        "method": "__diting_worker_console",
                        "params": {
                            "wid": wid,
                            "level": level,
                            "text": msg,
                        }
                    });
                    g.push_console_call(
                        "debug".to_string(),
                        format!("\0__diting_cdp_ev__:{ev}"),
                        String::new(),
                    );
                }
            }
        }
        if has_events {
            for ev in state.js_network_events.drain(..) {
                g.push_network_event(ev);
            }
        }
        if has_bodies {
            for (k, v) in state.network_response_bodies.drain() {
                g.insert_response_body(k, v.into_stored());
            }
            state.network_response_body_order.clear();
            state.network_response_body_bytes = 0;
        }
    }

    pub(crate) fn push_cdp_worker_destroyed(&self, inner: &Mutex<WorkerTelemetryInner>, wid: &str) {
        if let Ok(mut g) = inner.lock() {
            let msg = format!(
                "\0__diting_cdp_ev__:{{\"method\":\"__diting_worker_destroyed\",\"params\":{{\"wid\":{}}}}}",
                serde_json::to_string(wid).unwrap_or_else(|_| "\"\"".to_string())
            );
            g.push_console_call("debug".to_string(), msg, String::new());
        }
    }
}

#[derive(Default)]
pub(crate) struct WorkerTelemetryInner {
    pub(crate) console_calls: Vec<(String, String, String)>,
    pub(crate) network_events: Vec<JsNetworkEvent>,
    pub(crate) response_bodies: HashMap<String, StoredNetworkResponseBody>,
    pub(crate) response_body_order: VecDeque<String>,
    pub(crate) response_body_bytes: usize,
}

impl WorkerTelemetryInner {
    pub(crate) fn push_console_call(&mut self, level: String, msg: String, url: String) {
        if self.console_calls.len() >= MAX_WORKER_CONSOLE_CALLS {
            let drop_n = self.console_calls.len() - MAX_WORKER_CONSOLE_CALLS + 1;
            self.console_calls.drain(..drop_n);
        }
        self.console_calls.push((level, msg, url));
    }

    pub(crate) fn push_network_event(&mut self, ev: JsNetworkEvent) {
        if self.network_events.len() >= MAX_WORKER_NETWORK_EVENTS {
            let drop_n = self.network_events.len() - MAX_WORKER_NETWORK_EVENTS + 1;
            self.network_events.drain(..drop_n);
        }
        self.network_events.push(ev);
    }

    pub(crate) fn insert_response_body(&mut self, k: String, v: StoredNetworkResponseBody) {
        let sz = v.body.len();
        if sz > MAX_WORKER_RESPONSE_BODY_BYTES {
            return;
        }
        if let Some(prev) = self.response_bodies.insert(k.clone(), v) {
            self.response_body_bytes = self.response_body_bytes.saturating_sub(prev.body.len());
        } else {
            self.response_body_order.push_back(k);
        }
        self.response_body_bytes = self.response_body_bytes.saturating_add(sz);
        while self.response_body_order.len() > MAX_WORKER_RESPONSE_BODIES
            || (self.response_body_bytes > MAX_WORKER_RESPONSE_BODY_BYTES
                && self.response_body_order.len() > 1)
        {
            if let Some(old) = self.response_body_order.pop_front() {
                if let Some(rem) = self.response_bodies.remove(&old) {
                    self.response_body_bytes =
                        self.response_body_bytes.saturating_sub(rem.body.len());
                }
            }
        }
    }
}
