//! Tracker-request neutering: what a blocked tracker gets instead of a
//! network failure, and why. Split from client/mod.rs when the god-file
//! ratchet bit — the logic is self-contained response synthesis.

use std::collections::HashMap;

use url::Url;

use crate::client::{ResourceType, Response};

/// A 1x1 transparent GIF — the classic neutering body for blocked tracker
/// pixels. An empty body with a 200 would still fail image decoding and
/// fire `onerror`, which is exactly the retry trigger the neuter exists to
/// disarm; these 43 bytes decode clean and fire `onload` like a real pixel.
pub(crate) const GIF_1X1: [u8; 43] = [
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

/// `DITING_TRACKER_NEUTER=0` restores the legacy hard-fail shape (status-0
/// synthesized response). Diagnostic backdoor, same reasoning as the other
/// env releases: reproducing a failure that only happens when trackers
/// error out needs the old shape without recompiling.
pub(crate) fn tracker_neuter_enabled() -> bool {
    diting_env::env_knobs::parse_env_bool(
        std::env::var("DITING_TRACKER_NEUTER").ok().as_deref(),
        true,
    )
}

/// What a blocked tracker request returns when neutering (the default).
///
/// Why neuter instead of fail: the hard-fail shape (status 0, instantly)
/// is technically what a browser with a content blocker produces — but in
/// a real browser the failure costs the engine nothing, while here every
/// retry is a full op round-trip through the event loop. Tracker SDKs
/// retry failed beacons without backoff (the 2026-11-28 buyertrade shape:
/// 663 failures to one mmstat host inside minutes, the retry flood starving
/// real fetches into 76-114s latencies on a network that answers curl in
/// 170ms). A synthesized empty success terminates the retry loop at the
/// source: the SDK believes the beacon landed, nothing is ever transmitted,
/// and the page's remaining traffic flows at full speed. Brave ships the
/// same shape for the same reason. The neutered response carries
/// `access-control-allow-origin: *` because that is what the real tracker
/// endpoints answer — without it the walk's own CORS check would re-fail
/// the fetch and the storm would survive the neuter.
pub(crate) fn neutered_tracker_response(url: &Url, resource_type: ResourceType) -> Response {
    let mut headers = HashMap::new();
    headers.insert("access-control-allow-origin".to_string(), "*".to_string());
    let body = match resource_type {
        ResourceType::Image => {
            headers.insert("content-type".to_string(), "image/gif".to_string());
            GIF_1X1.to_vec()
        }
        ResourceType::Script
        | ResourceType::ModuleScript
        | ResourceType::CorsScript
        | ResourceType::CorsScriptCredentials => {
            headers.insert(
                "content-type".to_string(),
                "application/javascript".to_string(),
            );
            Vec::new()
        }
        ResourceType::Stylesheet
        | ResourceType::CorsStylesheet
        | ResourceType::CorsStylesheetCredentials => {
            headers.insert("content-type".to_string(), "text/css".to_string());
            Vec::new()
        }
        _ => Vec::new(),
    };
    Response {
        status: 200,
        url: url.clone(),
        headers,
        body,
        redirected_from: Vec::new(),
        redirect_hops: Vec::new(),
        request_headers: HashMap::new(),
        from_cache: false,
        via_proxy: false,
    }
}
