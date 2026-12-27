//! Extended W3C WebDriver BiDi `network` commands and projection helpers:
//! - `network.setExtraHeaders`
//! - `network.addDataCollector`, `network.removeDataCollector`,
//!   `network.getData`, `network.disownData`
//! - Shared HTTP status text, auth challenge parsing, cookie projection,
//!   phase deduplication, intercept insertion-order tracking, and lazy/eager
//!   data collection helpers for `network.rs` and `push.rs`.
//!
//! Loaded from `network.rs` via `#[path = "network_extra.rs"]`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use diting::diting_browser::page::NetworkEvent;
use diting::diting_net::CookieJar;
use diting::diting_net::cookies::{CookieInfo, domain_matches_host};
use serde_json::{Value, json};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;

use crate::session::{PageOp, SessionCommand, send_command};

use super::super::envelope::BidiError;
use super::super::hub::{
    BidiCollectedBody, BidiDataCollector, BidiHub, BidiHubState, BidiSession, BidiSessionExtras,
};
use super::super::storage::parse_bytes_value;
use super::{
    BidiRes, MAX_BIDI_HEADERS, MAX_HEADER_VALUE_BYTES, inv, is_valid_header_name,
    is_valid_header_value, no_sess,
};

const MAX_DATA_COLLECTORS_PER_SESSION: usize = 64;
const MAX_COLLECTOR_ENCODED_DATA_SIZE: u64 = 16 * 1024 * 1024;
const MAX_COLLECTED_DATA_ENTRIES: usize = 2048;
const MAX_TRACKED_AUX_ENTRIES: usize = 1024;

pub(crate) const PHASE_BEFORE_REQUEST: u8 = 1 << 0;
pub(crate) const PHASE_RESPONSE_STARTED: u8 = 1 << 1;
pub(crate) const PHASE_AUTH_REQUIRED: u8 = 1 << 2;

static MONOTONIC_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_COLLECTOR_COUNT: AtomicUsize = AtomicUsize::new(0);

fn next_seq() -> u64 {
    MONOTONIC_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn no_such_collector(msg: impl Into<String>) -> BidiError {
    BidiError::new("no such network collector", msg)
}

fn no_such_data(msg: impl Into<String>) -> BidiError {
    BidiError::new("no such network data", msg)
}

fn collected_key(data_type: &str, request_id: &str) -> String {
    format!("{data_type}:{request_id}")
}

/// Map an HTTP status code to its RFC 9110 / WPT canonical reason phrase.
pub(crate) fn canonical_status_text(status: u16) -> &'static str {
    if status == 203 {
        return "Non-Authoritative Information";
    }
    axum::http::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("")
}

/// Map Diting's `resource_type` string to W3C BiDi `RequestData`'s
/// `(destination, initiatorType)` pair.
pub(crate) fn resource_type_dest_and_initiator(rt: &str) -> (&'static str, Option<&'static str>) {
    match rt {
        "Document" => ("document", None),
        "Script" => ("script", Some("script")),
        "Stylesheet" => ("style", Some("link")),
        "Image" => ("image", Some("img")),
        "Font" => ("font", Some("css")),
        "Media" => ("video", Some("video")),
        "TextTrack" => ("track", Some("track")),
        "Fetch" => ("", Some("fetch")),
        "XHR" => ("", Some("xmlhttprequest")),
        "Manifest" => ("manifest", Some("link")),
        "Iframe" | "SubDocument" => ("iframe", Some("iframe")),
        _ => ("", None),
    }
}

/// Split a combined `WWW-Authenticate` or `Proxy-Authenticate` header string
/// into individual challenge strings, respecting quoted strings and params.
pub(crate) fn split_auth_header_values(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let bytes = line.as_bytes();
        let (mut start, mut in_quotes, mut escaped) = (0usize, false, false);
        for (i, &b) in bytes.iter().enumerate() {
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
            } else if b == b'"' {
                in_quotes = true;
            } else if b == b',' && starts_with_auth_scheme(line[i + 1..].trim_start()) {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg.to_string());
                }
                start = i + 1;
            }
        }
        let tail = line[start..].trim();
        if !tail.is_empty() {
            out.push(tail.to_string());
        }
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn starts_with_auth_scheme(rest: &str) -> bool {
    let tok_end = rest
        .char_indices()
        .find(|(_, c)| !is_token_char(*c))
        .map_or(rest.len(), |(i, _)| i);
    if tok_end == 0 {
        return false;
    }
    let after = &rest[tok_end..];
    after.is_empty()
        || (!after.trim_start_matches([' ', '\t']).starts_with('=')
            && after.starts_with([' ', '\t']))
}

/// Parse `WWW-Authenticate` (401) or `Proxy-Authenticate` (407) headers into
/// W3C BiDi `network.AuthChallenge` objects (`{ scheme, realm }`).
pub(crate) fn parse_auth_challenges(status: u16, headers: &HashMap<String, String>) -> Vec<Value> {
    let target = match status {
        401 => "www-authenticate",
        407 => "proxy-authenticate",
        _ => return Vec::new(),
    };
    let mut challenges = Vec::new();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case(target) {
            continue;
        }
        for seg in split_auth_header_values(v) {
            let mut parts = seg.splitn(2, |c: char| c.is_ascii_whitespace());
            let scheme = parts.next().unwrap_or("").trim();
            if !scheme.is_empty() {
                let realm =
                    extract_auth_realm(parts.next().unwrap_or("").trim()).unwrap_or_default();
                challenges.push(json!({ "scheme": scheme, "realm": realm }));
            }
        }
    }
    challenges
}

fn extract_auth_realm(params: &str) -> Option<String> {
    let bytes = params.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',') {
            i += 1;
        }
        let ks = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let key = &params[ks..i];
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let (mut out, mut esc) = (String::new(), false);
            while i < bytes.len() {
                let c = params[i..].chars().next()?;
                i += c.len_utf8();
                if esc {
                    out.push(c);
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    break;
                } else {
                    out.push(c);
                }
            }
            out
        } else {
            let vs = i;
            while i < bytes.len() && !matches!(bytes[i], b',' | b' ' | b'\t') {
                i += 1;
            }
            params[vs..i].to_string()
        };
        if key.eq_ignore_ascii_case("realm") {
            return Some(val);
        }
    }
    None
}

fn cookie_path_matches(req_path: &str, cookie_path: &str) -> bool {
    let cp = if cookie_path.is_empty() {
        "/"
    } else {
        cookie_path
    };
    req_path == cp
        || (req_path.starts_with(cp)
            && (cp.ends_with('/') || req_path.as_bytes().get(cp.len()) == Some(&b'/')))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cookie_expiry_secs(c: &CookieInfo) -> Option<u64> {
    c.expires_f64
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| t.floor() as u64)
        .or_else(|| c.expires.filter(|&t| t > 0).map(|t| t as u64))
}

fn cookie_info_to_bidi_json(c: &CookieInfo) -> Value {
    let path = if c.path.is_empty() {
        "/"
    } else {
        c.path.as_str()
    };
    let same_site = if c.same_site.eq_ignore_ascii_case("strict") {
        "strict"
    } else if c.same_site.eq_ignore_ascii_case("none") {
        "none"
    } else {
        "lax"
    };
    let mut obj = json!({
        "name": c.name,
        "value": { "type": "string", "value": c.value },
        "domain": c.domain,
        "path": path,
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "sameSite": same_site,
    });
    if let Some(exp) = cookie_expiry_secs(c) {
        obj["expiry"] = json!(exp);
    }
    obj
}

/// Build the W3C BiDi `request.cookies` array for `raw_url` from outbound
/// `Cookie` header names cross-referenced against `jar` (or directly from `jar`
/// when `fallback_to_jar` is true at `beforeRequestSent` pause time).
pub(crate) fn build_request_cookies_with_override(
    raw_url: &str,
    headers: &HashMap<String, String>,
    jar: Option<&CookieJar>,
    fallback_to_jar: bool,
    cookie_override: Option<&HashSet<String>>,
) -> Vec<Value> {
    let (Some(jar), Ok(u)) = (jar, Url::parse(raw_url)) else {
        return Vec::new();
    };
    let Some(host) = u.host_str() else {
        return Vec::new();
    };
    let cookie_hdr = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        .map(|(_, v)| v.as_str());
    let header_names: Option<HashSet<String>> = if let Some(ov) = cookie_override {
        Some(ov.clone())
    } else {
        match cookie_hdr {
            Some(raw) => Some(
                raw.split(';')
                    .filter_map(|p| p.trim().split_once('=').map(|(n, _)| n.trim()))
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
            None if fallback_to_jar => None,
            None => return Vec::new(),
        }
    };
    let (now, is_https, req_path) = (
        now_secs(),
        u.scheme().eq_ignore_ascii_case("https"),
        u.path(),
    );
    let mut matched: Vec<CookieInfo> = jar
        .get_all_cookies()
        .into_iter()
        .filter(|c| {
            let host_ok = if c.host_only == Some(true) {
                host.eq_ignore_ascii_case(c.domain.trim_start_matches('.'))
            } else {
                domain_matches_host(host, &c.domain)
            };
            host_ok
                && (!c.secure || is_https)
                && cookie_path_matches(req_path, &c.path)
                && cookie_expiry_secs(c).is_none_or(|e| e > now)
                && header_names.as_ref().is_none_or(|ns| ns.contains(&c.name))
        })
        .collect();
    matched.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| a.path.cmp(&b.path))
    });
    matched.iter().map(cookie_info_to_bidi_json).collect()
}

// ---------------------------------------------------------------------------
// Bounded auxiliary tables (intercept insertion order, emitted phase dedup,
// custom reason phrases, collector metadata, and nav-row data capture).
// ---------------------------------------------------------------------------

fn intercept_orders() -> &'static StdMutex<HashMap<String, u64>> {
    static TABLE: OnceLock<StdMutex<HashMap<String, u64>>> = OnceLock::new();
    TABLE.get_or_init(|| StdMutex::new(HashMap::new()))
}

pub(crate) fn register_intercept_order(id: &str) {
    if let Ok(mut map) = intercept_orders().lock() {
        if map.len() >= MAX_TRACKED_AUX_ENTRIES {
            map.clear();
        }
        map.insert(id.to_string(), next_seq());
    }
}

pub(crate) fn unregister_intercept_order(id: &str) {
    if let Ok(mut map) = intercept_orders().lock() {
        map.remove(id);
    }
}

pub(crate) fn intercept_order_seq(id: &str) -> u64 {
    intercept_orders()
        .lock()
        .ok()
        .and_then(|map| map.get(id).copied())
        .unwrap_or(u64::MAX)
}

/// Bounded map keyed by `request_id` with secondary `(context_id, url)` lookup
/// for Document pauses whose engine `NetworkEvent` carries a different ID.
struct DocScopedMap<V> {
    by_id: HashMap<String, V>,
    id_order: VecDeque<String>,
    doc_entries: VecDeque<(String, String, String, V)>,
}

impl<V> Default for DocScopedMap<V> {
    fn default() -> Self {
        Self {
            by_id: HashMap::new(),
            id_order: VecDeque::new(),
            doc_entries: VecDeque::new(),
        }
    }
}

impl<V: Clone> DocScopedMap<V> {
    fn upsert(
        &mut self,
        request_id: &str,
        context_id: &str,
        url: &str,
        is_doc: bool,
        merge: impl Fn(Option<V>) -> V,
    ) {
        if request_id.is_empty() {
            return;
        }
        let prev = self.by_id.get(request_id).cloned();
        let next = merge(prev);
        if !self.by_id.contains_key(request_id) {
            if self.id_order.len() >= MAX_TRACKED_AUX_ENTRIES
                && let Some(old) = self.id_order.pop_front()
            {
                self.by_id.remove(&old);
            }
            self.id_order.push_back(request_id.to_string());
        }
        self.by_id.insert(request_id.to_string(), next.clone());
        if is_doc {
            if let Some(e) = self.doc_entries.iter_mut().find(|e| e.0 == request_id) {
                e.2 = url.to_string();
                e.3 = next;
            } else {
                if self.doc_entries.len() >= 256 {
                    self.doc_entries.pop_front();
                }
                self.doc_entries.push_back((
                    request_id.to_string(),
                    context_id.to_string(),
                    url.to_string(),
                    next,
                ));
            }
        }
    }

    fn take(&mut self, request_id: &str, context_id: &str, url: &str, is_doc: bool) -> Option<V> {
        if let Some(val) = self.by_id.remove(request_id) {
            if is_doc {
                self.doc_entries.retain(|e| e.0 != request_id);
            }
            return Some(val);
        }
        if is_doc
            && let Some(pos) = self
                .doc_entries
                .iter()
                .position(|e| e.1 == context_id && e.2 == url)
            && let Some((rid, _, _, val)) = self.doc_entries.remove(pos)
        {
            self.by_id.remove(&rid);
            return Some(val);
        }
        None
    }
}

fn phase_dedup() -> &'static StdMutex<DocScopedMap<u8>> {
    static STATE: OnceLock<StdMutex<DocScopedMap<u8>>> = OnceLock::new();
    STATE.get_or_init(|| StdMutex::new(DocScopedMap::default()))
}

fn cookie_overrides() -> &'static StdMutex<DocScopedMap<HashSet<String>>> {
    static STATE: OnceLock<StdMutex<DocScopedMap<HashSet<String>>>> = OnceLock::new();
    STATE.get_or_init(|| StdMutex::new(DocScopedMap::default()))
}

pub(crate) fn remember_cookie_override(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
    names: HashSet<String>,
) {
    if let Ok(mut st) = cookie_overrides().lock() {
        st.upsert(request_id, context_id, url, is_doc, |_| names.clone());
    }
}

pub(crate) fn take_cookie_override(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
) -> Option<HashSet<String>> {
    cookie_overrides()
        .lock()
        .ok()
        .and_then(|mut st| st.take(request_id, context_id, url, is_doc))
}

fn reason_phrases() -> &'static StdMutex<DocScopedMap<String>> {
    static STATE: OnceLock<StdMutex<DocScopedMap<String>>> = OnceLock::new();
    STATE.get_or_init(|| StdMutex::new(DocScopedMap::default()))
}

pub(crate) fn mark_emitted_phase(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
    bit: u8,
) {
    if let Ok(mut st) = phase_dedup().lock() {
        st.upsert(request_id, context_id, url, is_doc, |prev| {
            prev.unwrap_or(0) | bit
        });
    }
}

pub(crate) fn has_emitted_phase(request_id: &str, bit: u8) -> bool {
    phase_dedup()
        .lock()
        .ok()
        .and_then(|st| st.by_id.get(request_id).copied())
        .is_some_and(|m| (m & bit) != 0)
}

pub(crate) fn update_doc_emitted_url(request_id: &str, new_url: &str) {
    if let Ok(mut st) = phase_dedup().lock()
        && let Some(e) = st.doc_entries.iter_mut().find(|e| e.0 == request_id)
    {
        e.2 = new_url.to_string();
    }
}

pub(crate) fn take_emitted_phases(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
) -> u8 {
    phase_dedup()
        .lock()
        .ok()
        .and_then(|mut st| st.take(request_id, context_id, url, is_doc))
        .unwrap_or(0)
}

pub(crate) fn remember_reason_phrase(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
    phrase: String,
) {
    if let Ok(mut st) = reason_phrases().lock() {
        st.upsert(request_id, context_id, url, is_doc, |_| phrase.clone());
    }
}

pub(crate) fn take_reason_phrase(
    request_id: &str,
    context_id: &str,
    url: &str,
    is_doc: bool,
) -> Option<String> {
    reason_phrases()
        .lock()
        .ok()
        .and_then(|mut st| st.take(request_id, context_id, url, is_doc))
}

#[derive(Default)]
struct CollectorAuxState {
    collector_created_seq: HashMap<String, u64>,
    collected_req_ids: VecDeque<String>,
    collected_req_set: HashSet<String>,
    recent_nav_rows: VecDeque<PendingNavRow>,
    hubs: Vec<Weak<AsyncMutex<BidiHubState>>>,
}

#[derive(Clone)]
struct PendingNavRow {
    request_id: String,
    context_id: String,
    status: u16,
    body_size: usize,
    post_data: Option<String>,
    seen_seq: u64,
    req_materialized: bool,
    resp_materialized: bool,
}

fn collector_aux() -> &'static StdMutex<CollectorAuxState> {
    static STATE: OnceLock<StdMutex<CollectorAuxState>> = OnceLock::new();
    STATE.get_or_init(|| StdMutex::new(CollectorAuxState::default()))
}

fn register_hub_weak(hub: &BidiHub) {
    if let Ok(mut st) = collector_aux().lock() {
        st.hubs.retain(|w| w.strong_count() > 0);
        let ptr = Arc::as_ptr(hub);
        if !st.hubs.iter().any(|w| w.as_ptr() == ptr) {
            st.hubs.push(Arc::downgrade(hub));
        }
    }
}

pub(crate) fn mark_request_body_collected(request_id: &str) {
    if !request_id.is_empty()
        && let Ok(mut st) = collector_aux().lock()
        && st.collected_req_set.insert(request_id.to_string())
    {
        if st.collected_req_ids.len() >= MAX_TRACKED_AUX_ENTRIES
            && let Some(old) = st.collected_req_ids.pop_front()
        {
            st.collected_req_set.remove(&old);
        }
        st.collected_req_ids.push_back(request_id.to_string());
    }
}

pub(crate) fn was_request_body_collected(request_id: &str) -> bool {
    collector_aux()
        .lock()
        .ok()
        .is_some_and(|st| st.collected_req_set.contains(request_id))
}

/// Record a navigation row projected by `browsing_context.rs` so active data
/// collectors capture its bodies both eagerly and lazily on `network.getData`.
pub(crate) fn note_projected_nav_row(row: &NetworkEvent, context_id: &str) {
    if ACTIVE_COLLECTOR_COUNT.load(Ordering::Relaxed) == 0 || row.request_id.is_empty() {
        return;
    }
    let entry = PendingNavRow {
        request_id: row.request_id.clone(),
        context_id: context_id.to_string(),
        status: row.status,
        body_size: row.body_size,
        post_data: row.post_data.clone(),
        seen_seq: next_seq(),
        req_materialized: false,
        resp_materialized: false,
    };
    let hubs: Vec<BidiHub> = {
        let Ok(mut st) = collector_aux().lock() else {
            return;
        };
        if st.recent_nav_rows.len() >= 256 {
            st.recent_nav_rows.pop_front();
        }
        st.recent_nav_rows.push_back(entry.clone());
        st.hubs.retain(|w| w.strong_count() > 0);
        st.hubs.iter().filter_map(Weak::upgrade).collect()
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            for hub in hubs {
                let sid_opt = {
                    let g = hub.lock().await;
                    g.sessions.iter().find_map(|(sid, s)| {
                        (!s.extras.data_collectors.is_empty()
                            && s.contexts.contains_key(&entry.context_id))
                        .then(|| sid.clone())
                    })
                };
                if let Some(sid) = sid_opt {
                    materialize_nav_row(&hub, &sid, &entry, "request").await;
                    materialize_nav_row(&hub, &sid, &entry, "response").await;
                    break;
                }
            }
        });
    }
}

fn claim_nav_row_slot(request_id: &str, data_type: &str) -> bool {
    let Ok(mut st) = collector_aux().lock() else {
        return false;
    };
    let Some(row) = st
        .recent_nav_rows
        .iter_mut()
        .rev()
        .find(|r| r.request_id == request_id)
    else {
        return false;
    };
    let flag = if data_type == "request" {
        &mut row.req_materialized
    } else {
        &mut row.resp_materialized
    };
    if *flag {
        return false;
    }
    *flag = true;
    true
}

async fn materialize_nav_row(hub: &BidiHub, sid: &str, entry: &PendingNavRow, data_type: &str) {
    let lookup = {
        let g = hub.lock().await;
        let Some(sess) = g.sessions.get(sid) else {
            return;
        };
        let Some(slot) = sess.contexts.get(&entry.context_id) else {
            return;
        };
        if !has_matching_collector_at(
            sess,
            &entry.context_id,
            &slot.user_context,
            data_type,
            Some(entry.seen_seq),
        ) {
            return;
        }
        (slot.engine_session.clone(), slot.user_context.clone())
    };
    let bytes = if data_type == "request" {
        entry
            .post_data
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
    } else if entry.status > 0 {
        fetch_response_bytes_from_engine(&lookup.0, &entry.request_id, entry.body_size).await
    } else {
        None
    };
    if let Some(bytes) = bytes
        && claim_nav_row_slot(&entry.request_id, data_type)
    {
        let mut g = hub.lock().await;
        if let Some(sess) = g.sessions.get_mut(sid) {
            store_collected_data_at(
                sess,
                &entry.request_id,
                &entry.context_id,
                &lookup.1,
                data_type,
                bytes,
                Some(entry.seen_seq),
            );
        }
    }
}

pub(crate) async fn fetch_response_bytes_from_engine(
    engine_session: &str,
    request_id: &str,
    body_size: usize,
) -> Option<Vec<u8>> {
    let req_id = request_id.to_string();
    let res = tokio::time::timeout(
        Duration::from_millis(500),
        send_command(engine_session, |reply| SessionCommand::ResponseBody {
            request_id: req_id,
            reply,
        }),
    )
    .await;
    match res {
        Ok(Ok(Some(stored))) => {
            if stored.base64_encoded {
                BASE64.decode(&stored.body).ok()
            } else {
                Some(stored.body.into_bytes())
            }
        }
        Ok(Ok(None)) if body_size == 0 => Some(Vec::new()),
        _ => None,
    }
}

fn collector_matches_scope(
    collector: &BidiDataCollector,
    session: &BidiSession,
    context_id: &str,
    user_context: &str,
    data_type: &str,
    seen_seq: Option<u64>,
) -> bool {
    if !collector.data_types.iter().any(|t| t == data_type) {
        return false;
    }
    if let Some(seq) = seen_seq
        && let Ok(st) = collector_aux().lock()
        && let Some(&created) = st.collector_created_seq.get(&collector.id)
        && created > seq
    {
        return false;
    }
    if let Some(ref ctxs) = collector.contexts {
        let top_id = session
            .extras
            .child_frames
            .get(context_id)
            .map_or(context_id, |c| c.top_context_id.as_str());
        if !ctxs.iter().any(|c| c == context_id || c == top_id) {
            return false;
        }
    }
    collector
        .user_contexts
        .as_ref()
        .is_none_or(|ucs| ucs.iter().any(|u| u == user_context))
}

fn has_matching_collector_at(
    session: &BidiSession,
    context_id: &str,
    user_context: &str,
    data_type: &str,
    seen_seq: Option<u64>,
) -> bool {
    session
        .extras
        .data_collectors
        .values()
        .any(|c| collector_matches_scope(c, session, context_id, user_context, data_type, seen_seq))
}

pub(crate) fn has_matching_collector(
    session: &BidiSession,
    context_id: &str,
    user_context: &str,
    data_type: &str,
) -> bool {
    has_matching_collector_at(session, context_id, user_context, data_type, None)
}

fn store_collected_data_at(
    session: &mut BidiSession,
    request_id: &str,
    context_id: &str,
    user_context: &str,
    data_type: &str,
    body: Vec<u8>,
    seen_seq: Option<u64>,
) {
    let is_utf8 = std::str::from_utf8(&body).is_ok();
    let enc_sz = if is_utf8 {
        body.len() as u64
    } else {
        (body.len().div_ceil(3) * 4) as u64
    };
    let collector_ids: Vec<String> = session
        .extras
        .data_collectors
        .values()
        .filter(|c| {
            enc_sz <= c.max_encoded_data_size
                && collector_matches_scope(
                    c,
                    session,
                    context_id,
                    user_context,
                    data_type,
                    seen_seq,
                )
        })
        .map(|c| c.id.clone())
        .collect();
    if collector_ids.is_empty() {
        return;
    }
    if session.extras.collected_data.len() >= MAX_COLLECTED_DATA_ENTRIES
        && let Some(drop_key) = session.extras.collected_data.keys().next().cloned()
    {
        session.extras.collected_data.remove(&drop_key);
    }
    session.extras.collected_data.insert(
        collected_key(data_type, request_id),
        BidiCollectedBody {
            collector_ids,
            context_id: context_id.to_string(),
            user_context: user_context.to_string(),
            data_type: data_type.to_string(),
            body,
            is_utf8,
        },
    );
}

pub(crate) fn store_collected_data_locked(
    session: &mut BidiSession,
    request_id: &str,
    context_id: &str,
    user_context: &str,
    data_type: &str,
    body: Vec<u8>,
) {
    store_collected_data_at(
        session,
        request_id,
        context_id,
        user_context,
        data_type,
        body,
        None,
    );
}

// ---------------------------------------------------------------------------
// Extra headers merging + `network.setExtraHeaders`
// ---------------------------------------------------------------------------

fn insert_ci_replace(map: &mut HashMap<String, String>, name: &str, value: &str) {
    if let Some(old) = map.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned() {
        map.remove(&old);
    }
    map.insert(name.to_string(), value.to_string());
}

/// Merge global, userContext, and context extra headers in ascending
/// specificity (`global` < `userContext` < `context`).
pub(crate) fn merge_extra_headers_for_slot(
    extras: &BidiSessionExtras,
    context_id: &str,
    user_context: &str,
) -> HashMap<String, String> {
    let mut merged = HashMap::new();
    for (k, v) in &extras.extra_headers_global {
        insert_ci_replace(&mut merged, k, v);
    }
    if let Some(uc_hdrs) = extras.extra_headers_by_uc.get(user_context) {
        for (k, v) in uc_hdrs {
            insert_ci_replace(&mut merged, k, v);
        }
    }
    if let Some(ctx_hdrs) = extras.extra_headers_by_ctx.get(context_id) {
        for (k, v) in ctx_hdrs {
            insert_ci_replace(&mut merged, k, v);
        }
    }
    merged
}

fn parse_strict_opt_string_list(
    params: &Value,
    key: &str,
) -> Result<Option<Vec<String>>, BidiError> {
    let Some(val) = params.get(key) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .ok_or_else(|| inv(format!("'{key}' must be an array")))?;
    if arr.is_empty() {
        return Err(inv(format!("'{key}' must be non-empty")));
    }
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| inv(format!("'{key}' entries must be strings")))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn validate_scopes_locked(
    sess: &BidiSession,
    contexts: Option<&[String]>,
    user_contexts: Option<&[String]>,
) -> Result<(), BidiError> {
    if let Some(ctxs) = contexts {
        for cid in ctxs {
            if sess.extras.child_frames.contains_key(cid) {
                return Err(inv(format!("context '{cid}' is not a top-level context")));
            }
            if !sess.contexts.contains_key(cid) {
                return Err(BidiError::no_such_frame(format!("unknown context: {cid}")));
            }
        }
    }
    if let Some(ucs) = user_contexts {
        for uc in ucs {
            if !sess.user_contexts.contains_key(uc) {
                return Err(BidiError::no_such_user_context(format!(
                    "unknown user context: {uc}"
                )));
            }
        }
    }
    Ok(())
}

fn parse_extra_headers_list(params: &Value) -> Result<Vec<(String, String)>, BidiError> {
    let arr = params
        .get("headers")
        .and_then(Value::as_array)
        .ok_or_else(|| inv("'headers' must be an array"))?;
    if arr.len() > MAX_BIDI_HEADERS {
        return Err(inv("'headers' too large"));
    }
    let mut out: Vec<(String, String)> = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| inv("header must be an object"))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| inv("header requires string 'name'"))?;
        if !is_valid_header_name(name) {
            return Err(inv(format!("invalid HTTP header name '{name}'")));
        }
        let val_node = obj
            .get("value")
            .ok_or_else(|| inv("header requires 'value'"))?;
        let bytes = parse_bytes_value(val_node, MAX_HEADER_VALUE_BYTES)?;
        let val_str = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => e.into_bytes().into_iter().map(char::from).collect(),
        };
        if !is_valid_header_value(&val_str) {
            return Err(inv(format!("invalid HTTP header value for '{name}'")));
        }
        out.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        out.push((name.to_string(), val_str));
    }
    Ok(out)
}

pub(super) async fn handle_set_extra_headers(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    if params.get("contexts").is_some() && params.get("userContexts").is_some() {
        return Err(inv("'contexts' and 'userContexts' are mutually exclusive"));
    }
    let headers = parse_extra_headers_list(params)?;
    let contexts = parse_strict_opt_string_list(params, "contexts")?;
    let user_contexts = parse_strict_opt_string_list(params, "userContexts")?;

    let updates: Vec<(String, HashMap<String, String>)> = {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        validate_scopes_locked(sess, contexts.as_deref(), user_contexts.as_deref())?;

        let affected_cids: Vec<String> = if let Some(ref ctxs) = contexts {
            for cid in ctxs {
                if headers.is_empty() {
                    sess.extras.extra_headers_by_ctx.remove(cid);
                } else {
                    sess.extras
                        .extra_headers_by_ctx
                        .insert(cid.clone(), headers.clone());
                }
            }
            let mut seen = HashSet::with_capacity(ctxs.len());
            ctxs.iter()
                .filter(|c| seen.insert(c.as_str()))
                .cloned()
                .collect()
        } else if let Some(ref ucs) = user_contexts {
            for uc in ucs {
                if headers.is_empty() {
                    sess.extras.extra_headers_by_uc.remove(uc);
                } else {
                    sess.extras
                        .extra_headers_by_uc
                        .insert(uc.clone(), headers.clone());
                }
            }
            let uc_set: HashSet<&str> = ucs.iter().map(String::as_str).collect();
            sess.contexts
                .values()
                .filter(|s| uc_set.contains(s.user_context.as_str()))
                .map(|s| s.context_id.clone())
                .collect()
        } else {
            sess.extras.extra_headers_global = headers;
            sess.contexts.keys().cloned().collect()
        };

        affected_cids
            .into_iter()
            .filter_map(|cid| {
                let slot = sess.contexts.get(&cid)?;
                let merged = merge_extra_headers_for_slot(
                    &sess.extras,
                    &slot.context_id,
                    &slot.user_context,
                );
                Some((slot.engine_session.clone(), merged))
            })
            .collect()
    };

    for (engine, merged) in updates {
        let op = PageOp::ExtraHeaders { headers: merged };
        send_command(&engine, |reply| SessionCommand::Page { op, reply })
            .await
            .map_err(BidiError::from_session_err)?;
    }
    Ok(json!({}))
}

// ---------------------------------------------------------------------------
// Data collector commands: addDataCollector / removeDataCollector / getData /
// disownData
// ---------------------------------------------------------------------------

pub(super) async fn handle_add_data_collector(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    if params.get("contexts").is_some() && params.get("userContexts").is_some() {
        return Err(inv("'contexts' and 'userContexts' are mutually exclusive"));
    }
    let dt_arr = params
        .get("dataTypes")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| inv("'dataTypes' must be a non-empty array"))?;
    let mut data_types = Vec::with_capacity(dt_arr.len());
    for item in dt_arr {
        let dt = item
            .as_str()
            .filter(|s| matches!(*s, "request" | "response"))
            .ok_or_else(|| inv("dataTypes entries must be 'request' or 'response'"))?;
        if !data_types.iter().any(|e: &String| e == dt) {
            data_types.push(dt.to_string());
        }
    }
    let max_encoded_data_size = params
        .get("maxEncodedDataSize")
        .and_then(Value::as_u64)
        .filter(|&n| (1..=MAX_COLLECTOR_ENCODED_DATA_SIZE).contains(&n))
        .ok_or_else(|| inv("'maxEncodedDataSize' must be a positive integer within limit"))?;
    if let Some(ct_val) = params.get("collectorType") {
        let ct = ct_val
            .as_str()
            .ok_or_else(|| inv("'collectorType' must be a string"))?;
        if ct != "blob" {
            return Err(inv(format!("unsupported collectorType: {ct}")));
        }
    }
    let contexts = parse_strict_opt_string_list(params, "contexts")?;
    let user_contexts = parse_strict_opt_string_list(params, "userContexts")?;

    let id = {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        validate_scopes_locked(sess, contexts.as_deref(), user_contexts.as_deref())?;
        if sess.extras.data_collectors.len() >= MAX_DATA_COLLECTORS_PER_SESSION {
            return Err(BidiError::unknown_error("maximum data collectors reached"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        if let Ok(mut st) = collector_aux().lock() {
            st.collector_created_seq.insert(id.clone(), next_seq());
        }
        sess.extras.data_collectors.insert(
            id.clone(),
            BidiDataCollector {
                id: id.clone(),
                data_types,
                max_encoded_data_size,
                contexts,
                user_contexts,
            },
        );
        id
    };
    ACTIVE_COLLECTOR_COUNT.fetch_add(1, Ordering::Relaxed);
    register_hub_weak(hub);
    Ok(json!({ "collector": id }))
}

pub(super) async fn handle_remove_data_collector(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> BidiRes {
    let collector_id = params
        .get("collector")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("'collector' must be a string"))?;
    {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        if sess.extras.data_collectors.remove(collector_id).is_none() {
            return Err(no_such_collector(format!(
                "unknown collector: {collector_id}"
            )));
        }
        sess.extras.collected_data.retain(|_, entry| {
            entry.collector_ids.retain(|c| c != collector_id);
            !entry.collector_ids.is_empty()
        });
    }
    if let Ok(mut st) = collector_aux().lock() {
        st.collector_created_seq.remove(collector_id);
    }
    let _ = ACTIVE_COLLECTOR_COUNT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        Some(n.saturating_sub(1))
    });
    Ok(json!({}))
}

fn parse_data_type_and_request(params: &Value) -> Result<(&str, &str), BidiError> {
    let data_type = params
        .get("dataType")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "request" | "response"))
        .ok_or_else(|| inv("'dataType' must be 'request' or 'response'"))?;
    let request_id = params
        .get("request")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("'request' must be a string"))?;
    Ok((data_type, request_id))
}

async fn ensure_nav_row_materialized(
    hub: &BidiHub,
    sid: &str,
    request_id: &str,
    data_type: &str,
    collector: Option<&str>,
) -> Result<(), BidiError> {
    let key = collected_key(data_type, request_id);
    let need = {
        let g = hub.lock().await;
        let sess = g.sessions.get(sid).ok_or_else(no_sess)?;
        if let Some(cid) = collector
            && !sess.extras.data_collectors.contains_key(cid)
        {
            return Err(no_such_collector(format!("unknown collector: {cid}")));
        }
        !sess.extras.collected_data.contains_key(&key)
    };
    if need
        && let Some(entry) = collector_aux().lock().ok().and_then(|st| {
            st.recent_nav_rows
                .iter()
                .rev()
                .find(|r| {
                    r.request_id == request_id
                        && if data_type == "request" {
                            !r.req_materialized
                        } else {
                            !r.resp_materialized
                        }
                })
                .cloned()
        })
    {
        materialize_nav_row(hub, sid, &entry, data_type).await;
    }
    Ok(())
}

pub(super) async fn handle_get_data(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let (data_type, request_id) = parse_data_type_and_request(params)?;
    let collector = match params.get("collector") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .ok_or_else(|| inv("'collector' must be a string"))?,
        ),
    };
    let disown = match params.get("disown") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| inv("'disown' must be a boolean"))?,
    };
    if disown && collector.is_none() {
        return Err(inv("'disown' requires 'collector'"));
    }
    ensure_nav_row_materialized(hub, sid, request_id, data_type, collector).await?;

    let key = collected_key(data_type, request_id);
    let mut guard = hub.lock().await;
    let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
    if let Some(cid) = collector
        && !sess.extras.data_collectors.contains_key(cid)
    {
        return Err(no_such_collector(format!("unknown collector: {cid}")));
    }
    let Some(entry) = sess.extras.collected_data.get_mut(&key) else {
        return Err(no_such_data(format!(
            "no {data_type} data collected for request '{request_id}'"
        )));
    };
    if let Some(cid) = collector
        && !entry.collector_ids.iter().any(|c| c == cid)
    {
        return Err(no_such_data(format!(
            "collector '{cid}' does not own {data_type} data for '{request_id}'"
        )));
    }
    let bytes_val = match std::str::from_utf8(&entry.body) {
        Ok(text) => json!({ "type": "string", "value": text }),
        Err(_) => json!({ "type": "base64", "value": BASE64.encode(&entry.body) }),
    };
    if disown && let Some(cid) = collector {
        entry.collector_ids.retain(|c| c != cid);
        if entry.collector_ids.is_empty() {
            sess.extras.collected_data.remove(&key);
        }
    }
    Ok(json!({ "bytes": bytes_val }))
}

pub(super) async fn handle_disown_data(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let (data_type, request_id) = parse_data_type_and_request(params)?;
    let collector_id = params
        .get("collector")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("'collector' must be a string"))?;
    ensure_nav_row_materialized(hub, sid, request_id, data_type, Some(collector_id)).await?;

    let key = collected_key(data_type, request_id);
    let mut guard = hub.lock().await;
    let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
    if !sess.extras.data_collectors.contains_key(collector_id) {
        return Err(no_such_collector(format!(
            "unknown collector: {collector_id}"
        )));
    }
    let Some(entry) = sess.extras.collected_data.get_mut(&key) else {
        return Err(no_such_data(format!(
            "no {data_type} data collected for request '{request_id}'"
        )));
    };
    let before = entry.collector_ids.len();
    entry.collector_ids.retain(|c| c != collector_id);
    if entry.collector_ids.len() == before {
        return Err(no_such_data(format!(
            "collector '{collector_id}' does not own {data_type} data for '{request_id}'"
        )));
    }
    if entry.collector_ids.is_empty() {
        sess.extras.collected_data.remove(&key);
    }
    Ok(json!({}))
}
