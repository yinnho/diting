//! "The response has started" signal for callers that bound a fetch by wall
//! clock. A total-duration cap cannot tell a dead server from a live but slow
//! body; the transport's own timeouts can (connect 10s, per-chunk read stall
//! 30s, #49), so a caller that wants to keep waiting on live transfers only
//! needs to know whether the response headers came back. Scoped per future
//! with a task-local, so no transport signature changes: the script loader
//! wraps each fetch in [`track_response_start`]; both transports call
//! [`mark_response_started`] when headers arrive.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Per-navigation wire timing capture recorded by transports via a task-local
/// slot so callers like `Page::navigate_single` observe real redirect end,
/// wire TTFB, interim 1xx, protocol, and encoded-body measurements without
/// changing every `HttpClient` method signature.
#[derive(Debug, Default, Clone)]
pub struct NavWireCapture {
    pub redirect_end_at: Option<Instant>,
    pub wire_meta: Option<crate::WireResponseMeta>,
}

tokio::task_local! {
    static RESPONSE_STARTED: Arc<AtomicBool>;
    static NAV_WIRE_CAPTURE: Arc<Mutex<NavWireCapture>>;
}

/// Run `fut` with `flag` set to true once a response (headers) arrives.
pub async fn track_response_start<F: std::future::Future>(
    flag: Arc<AtomicBool>,
    fut: F,
) -> F::Output {
    RESPONSE_STARTED.scope(flag, fut).await
}

/// Run `fut` while capturing redirect completion and final response
/// [`crate::WireResponseMeta`] into `slot`.
pub async fn track_nav_wire_meta<F: std::future::Future>(
    slot: Arc<Mutex<NavWireCapture>>,
    fut: F,
) -> F::Output {
    NAV_WIRE_CAPTURE.scope(slot, fut).await
}

/// Called by the transports right after the response headers arrive; a no-op
/// outside [`track_response_start`].
pub(crate) fn mark_response_started() {
    let _ = RESPONSE_STARTED.try_with(|f| f.store(true, Ordering::Relaxed));
}

/// Called by the transports right after a redirect hop resolves; a no-op
/// outside [`track_nav_wire_meta`].
pub(crate) fn note_redirect_resolved() {
    let _ = NAV_WIRE_CAPTURE.try_with(|slot| {
        if let Ok(mut guard) = slot.lock() {
            guard.redirect_end_at = Some(Instant::now());
        }
    });
}

/// Called by the transports when returning the final response's wire metadata;
/// a no-op outside [`track_nav_wire_meta`].
pub(crate) fn note_wire_meta(meta: &crate::WireResponseMeta) {
    let _ = NAV_WIRE_CAPTURE.try_with(|slot| {
        if let Ok(mut guard) = slot.lock() {
            guard.wire_meta = Some(meta.clone());
        }
    });
}
