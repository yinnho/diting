//! W3C WebDriver BiDi `network` module: event projection, URL pattern matching,
//! request/response/auth interception commands, cache behavior control,
//! extra HTTP headers, and network data collection.

#[path = "network_auth.rs"]
mod network_auth;
#[path = "network_extra.rs"]
mod network_extra;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use diting::diting_browser::page::NetworkEvent;
use diting::diting_net::{CookieJar, InterceptResolution as Res, InterceptedRequest};
use serde_json::{Map, Value, json};

use crate::server::validate_nav_url;
use crate::server::validation::{MAX_STANDARD_URL_LEN, has_control_chars};
use crate::session::{PageOp, SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{BidiHub, BidiNetworkIntercept, BidiPendingFetch, BidiUrlPattern};
use super::storage::{parse_bytes_value, parse_bytes_value_string};

use network_auth::{
    build_request_cookies_with_override, canonical_status_text, parse_auth_challenges,
    resource_type_dest_and_initiator, split_auth_header_values,
};
#[cfg(test)]
pub(crate) use network_extra::{
    MAX_COLLECTED_DATA_TOTAL_BYTES, active_collector_count, has_collector_created_seq,
    has_intercept_order,
};
pub(crate) use network_extra::{
    PHASE_AUTH_REQUIRED, PHASE_BEFORE_REQUEST, PHASE_RESPONSE_STARTED,
    cleanup_session_network_state, fetch_response_bytes_from_engine, has_emitted_phase,
    has_matching_collector, intercept_order_seq, mark_emitted_phase, mark_request_body_collected,
    merge_extra_headers_for_slot, prune_collectors_for_user_context, store_collected_data_locked,
    was_request_body_collected,
};
use network_extra::{
    note_projected_nav_row, register_intercept_order, remember_cookie_override,
    remember_reason_phrase, take_cookie_override, take_emitted_phases, take_reason_phrase,
    unregister_intercept_order, update_doc_emitted_url,
};

const MAX_INTERCEPTS_PER_SESSION: usize = 128;
const MAX_URL_PATTERNS: usize = 256;
pub(super) const MAX_BIDI_HEADERS: usize = 256;
pub(super) const MAX_HEADER_VALUE_BYTES: usize = 64 * 1024;
const MAX_BIDI_BODY_BYTES: usize = 16 * 1024 * 1024;
const TIMING_KEYS: &str = "timeOrigin requestTime redirectStart redirectEnd fetchStart \
    dnsStart dnsEnd connectStart connectEnd tlsStart requestStart responseStart responseEnd";

pub(super) type BidiRes = Result<Value, BidiError>;
type ParsedHeaders = (Option<HashMap<String, String>>, Vec<String>);
type ParsedResponse = (
    Option<u16>,
    Option<String>,
    Option<HashMap<String, String>>,
    Vec<String>,
);

pub(super) fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

pub(super) fn no_sess() -> BidiError {
    BidiError::invalid_session_id("session not found")
}

fn req_str<'a>(v: &'a Value, k: &str, non_empty: bool) -> Result<&'a str, BidiError> {
    let s = v
        .get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| inv(format!("missing '{k}'")))?;
    if non_empty && s.is_empty() {
        return Err(inv(format!("empty '{k}'")));
    }
    Ok(s)
}

fn opt_str<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>, BidiError> {
    let Some(x) = v.get(k) else {
        return Ok(None);
    };
    x.as_str()
        .map(Some)
        .ok_or_else(|| inv(format!("'{k}' must be string")))
}

fn opt_arr<'a>(v: &'a Value, k: &str, max: usize) -> Result<Option<&'a [Value]>, BidiError> {
    let Some(x) = v.get(k) else {
        return Ok(None);
    };
    let a = x
        .as_array()
        .ok_or_else(|| inv(format!("'{k}' must be array")))?;
    if a.len() > max {
        return Err(inv(format!("'{k}' too large")));
    }
    Ok(Some(a.as_slice()))
}

fn opt_body(v: &Value) -> Result<Option<Vec<u8>>, BidiError> {
    match v.get("body") {
        None => Ok(None),
        Some(x) => parse_bytes_value(x, MAX_BIDI_BODY_BYTES).map(Some),
    }
}

fn is_internal_header(name: &str) -> bool {
    name.as_bytes()
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"__diting_"))
}

/// Dispatch any `network.*` command for active session `sid`.
pub(crate) async fn dispatch(hub: &BidiHub, sid: &str, method: &str, params: &Value) -> BidiRes {
    match method {
        "network.addIntercept" => handle_add_intercept(hub, sid, params).await,
        "network.removeIntercept" => handle_remove_intercept(hub, sid, params).await,
        "network.continueRequest" => handle_continue_request(hub, sid, params).await,
        "network.continueResponse" => handle_continue_response(hub, sid, params).await,
        "network.provideResponse" => handle_provide_response(hub, sid, params).await,
        "network.failRequest" => handle_fail_request(hub, sid, params).await,
        "network.continueWithAuth" => handle_continue_with_auth(hub, sid, params).await,
        "network.setCacheBehavior" => handle_set_cache_behavior(hub, sid, params).await,
        "network.setExtraHeaders" => {
            network_extra::handle_set_extra_headers(hub, sid, params).await
        }
        "network.addDataCollector" => {
            network_extra::handle_add_data_collector(hub, sid, params).await
        }
        "network.removeDataCollector" => {
            network_extra::handle_remove_data_collector(hub, sid, params).await
        }
        "network.getData" => network_extra::handle_get_data(hub, sid, params).await,
        "network.disownData" => network_extra::handle_disown_data(hub, sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown network command: {method}"
        ))),
    }
}

/// Convert a header map to W3C BiDi `network.Header` list, stripping internal
/// `__diting_*` sentinels and splitting multi-value `Set-Cookie`,
/// `WWW-Authenticate`, and `Proxy-Authenticate` headers into distinct entries.
pub(crate) fn headers_to_bidi(headers: &HashMap<String, String>) -> Vec<Value> {
    let mut keys: Vec<&String> = headers.keys().filter(|k| !is_internal_header(k)).collect();
    keys.sort();
    let mut out = Vec::with_capacity(keys.len());
    for k in keys {
        let val = &headers[k];
        if k.eq_ignore_ascii_case("set-cookie") {
            for line in val.split('\n') {
                out.push(json!({
                    "name": "Set-Cookie",
                    "value": { "type": "string", "value": line }
                }));
            }
        } else if k.eq_ignore_ascii_case("www-authenticate") {
            let parts = split_auth_header_values(val);
            if parts.is_empty() {
                out.push(json!({
                    "name": "WWW-Authenticate",
                    "value": { "type": "string", "value": val }
                }));
            } else {
                for part in parts {
                    out.push(json!({
                        "name": "WWW-Authenticate",
                        "value": { "type": "string", "value": part }
                    }));
                }
            }
        } else if k.eq_ignore_ascii_case("proxy-authenticate") {
            let parts = split_auth_header_values(val);
            if parts.is_empty() {
                out.push(json!({
                    "name": "Proxy-Authenticate",
                    "value": { "type": "string", "value": val }
                }));
            } else {
                for part in parts {
                    out.push(json!({
                        "name": "Proxy-Authenticate",
                        "value": { "type": "string", "value": part }
                    }));
                }
            }
        } else {
            out.push(json!({
                "name": k,
                "value": { "type": "string", "value": val }
            }));
        }
    }
    out
}

fn has_unescaped_urlpattern_special(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if matches!(bytes[i], b'*' | b'(' | b')' | b'{' | b'}') {
            return true;
        }
        i += 1;
    }
    false
}

fn unescape_urlpattern(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Match a URL string against a W3C BiDi `network.UrlPattern`.
pub(crate) fn url_pattern_matches_bidi(pattern: &BidiUrlPattern, raw_url: &str) -> bool {
    let Ok(u) = url::Url::parse(raw_url) else {
        return false;
    };
    match pattern {
        BidiUrlPattern::String(pat) => {
            let Ok(p) = url::Url::parse(pat) else {
                return false;
            };
            p.scheme() == u.scheme()
                && p.host_str() == u.host_str()
                && p.port_or_known_default() == u.port_or_known_default()
                && p.path() == u.path()
                && p.query().unwrap_or("") == u.query().unwrap_or("")
        }
        BidiUrlPattern::Pattern {
            protocol,
            hostname,
            port,
            pathname,
            search,
        } => {
            let got_port = u
                .port_or_known_default()
                .map(|n| n.to_string())
                .unwrap_or_default();
            let got_host = u.host_str().unwrap_or("");
            let got_q = u.query().unwrap_or("");
            protocol
                .as_deref()
                .is_none_or(|p| u.scheme().eq_ignore_ascii_case(p.trim_end_matches(':')))
                && hostname
                    .as_deref()
                    .is_none_or(|h| got_host.eq_ignore_ascii_case(h))
                && port.as_deref().is_none_or(|p| got_port == p)
                && pathname.as_deref().is_none_or(|pn| {
                    let norm;
                    let w = if pn.starts_with('/') {
                        pn
                    } else {
                        norm = format!("/{pn}");
                        &norm
                    };
                    u.path() == w
                })
                && search
                    .as_deref()
                    .is_none_or(|s| got_q == s.strip_prefix('?').unwrap_or(s))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_request_data(
    id: &str,
    url: &str,
    method: &str,
    hdrs: &HashMap<String, String>,
    body: usize,
    resource_type: &str,
    jar: Option<&CookieJar>,
    fallback_to_jar: bool,
    cookie_override: Option<&HashSet<String>>,
) -> Value {
    let timings: Map<String, Value> = TIMING_KEYS
        .split_whitespace()
        .map(|k| (k.into(), json!(0)))
        .collect();
    let h_sz: usize = hdrs
        .iter()
        .filter(|(k, _)| !is_internal_header(k))
        .map(|(k, v)| k.len() + v.len() + 4)
        .sum();
    let (mut destination, mut initiator_type) = resource_type_dest_and_initiator(resource_type);
    if hdrs
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("sec-fetch-dest") && v.eq_ignore_ascii_case("iframe"))
    {
        destination = "iframe";
        initiator_type = Some("iframe");
    }
    let initiator_type_val = initiator_type.map_or(Value::Null, |s| Value::String(s.to_string()));
    let cookies =
        build_request_cookies_with_override(url, hdrs, jar, fallback_to_jar, cookie_override);
    json!({
        "request": id,
        "url": url,
        "method": method,
        "headers": headers_to_bidi(hdrs),
        "cookies": cookies,
        "destination": destination,
        "initiatorType": initiator_type_val,
        "headersSize": h_sz,
        "bodySize": body,
        "timings": Value::Object(timings),
    })
}

fn resp_json(
    url: &str,
    st: u16,
    txt_override: Option<&str>,
    cache: bool,
    hdrs: &HashMap<String, String>,
    body: Option<usize>,
) -> Value {
    let is_data = url.starts_with("data:");
    let protocol = if is_data { "data" } else { "http/1.1" };
    let data_mime = is_data.then(|| {
        let raw = url
            .strip_prefix("data:")
            .and_then(|s| s.split(',').next())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        if raw.is_empty() {
            "text/plain".to_string()
        } else {
            raw.to_string()
        }
    });
    let (mime, h_sz, b_sz) = match body {
        None => (data_mime.clone().unwrap_or_default(), 0, 0),
        Some(b) => {
            let m = hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| data_mime.clone())
                .unwrap_or_default();
            let hs: usize = hdrs
                .iter()
                .filter(|(k, _)| !is_internal_header(k))
                .map(|(k, v)| k.len() + v.len() + 4)
                .sum();
            (m, hs, b)
        }
    };
    let bidi_headers = if is_data {
        let mut out = vec![json!({
            "name": "Content-Type",
            "value": { "type": "string", "value": mime },
        })];
        for (k, v) in hdrs {
            if !is_internal_header(k) && !k.eq_ignore_ascii_case("content-type") {
                out.push(json!({ "name": k, "value": { "type": "string", "value": v } }));
            }
        }
        out
    } else {
        headers_to_bidi(hdrs)
    };
    let status_text = txt_override.unwrap_or_else(|| canonical_status_text(st));
    let mut obj = json!({
        "url": url,
        "protocol": protocol,
        "status": st,
        "statusText": status_text,
        "fromCache": cache,
        "headers": bidi_headers,
        "mimeType": mime,
        "bytesReceived": b_sz + h_sz,
        "headersSize": h_sz,
        "bodySize": b_sz,
        "content": { "size": b_sz },
    });
    if matches!(st, 401 | 407) {
        obj["authChallenges"] = Value::Array(parse_auth_challenges(st, hdrs));
    }
    obj
}

fn initiator_for_resource_type(rt: &str) -> &'static str {
    match rt {
        "Fetch" | "XHR" | "Script" => "script",
        "Document" => "other",
        _ => "parser",
    }
}

/// Project one finished engine [`NetworkEvent`] into W3C BiDi `network.*` events
/// (`network.beforeRequestSent`, followed by `network.responseStarted` +
/// `network.responseCompleted`, or `network.fetchError` on failure), with
/// `userContext` tagging and live `CookieJar` cookie projection.
pub(crate) fn project_network_event_with_ctx(
    row: &NetworkEvent,
    context_id: &str,
    user_context: Option<&str>,
    navigation_id: Option<&str>,
    timestamp_ms: u64,
    jar: Option<&CookieJar>,
) -> Vec<(&'static str, Value)> {
    if navigation_id.is_some() {
        note_projected_nav_row(row, context_id);
    }
    let nav = navigation_id.map_or(Value::Null, |s| Value::String(s.to_string()));
    let is_doc = row.resource_type == "Document";
    let final_url = if !row.final_url.is_empty() {
        row.final_url.as_str()
    } else if let Some(last) = row.redirects.last() {
        last.url.as_str()
    } else {
        row.url.as_str()
    };
    let emitted = take_emitted_phases(&row.request_id, context_id, final_url, is_doc);
    let custom_rp = take_reason_phrase(&row.request_id, context_id, final_url, is_doc);
    let cookie_ov = take_cookie_override(&row.request_id, context_id, final_url, is_doc);
    let init = initiator_for_resource_type(&row.resource_type);
    let mut events = Vec::new();

    // 1. Emit intermediate redirect hops (redirectCount: 0..N-1).
    for (idx, hop) in row.redirects.iter().enumerate() {
        let hop_url = if idx == 0 {
            row.url.as_str()
        } else {
            row.redirects[idx - 1].url.as_str()
        };
        let hop_method = hop.request_method.as_deref().unwrap_or(&row.method);
        let hop_hdrs = hop.request_headers.as_ref().unwrap_or(&row.headers);
        let hop_bsz = hop.request_post_data.as_ref().map_or(0, String::len);
        let req = build_request_data(
            &row.request_id,
            hop_url,
            hop_method,
            hop_hdrs,
            hop_bsz,
            &row.resource_type,
            jar,
            false,
            None,
        );
        let mut base = json!({
            "context": context_id,
            "isBlocked": false,
            "navigation": nav,
            "redirectCount": idx,
            "request": req,
            "timestamp": timestamp_ms,
        });
        if let Some(uc) = user_context {
            base["userContext"] = json!(uc);
        }
        if idx > 0 || (emitted & PHASE_BEFORE_REQUEST) == 0 {
            let mut before = base.clone();
            before["initiator"] = json!({ "type": init });
            events.push(("network.beforeRequestSent", before));
        }
        let mut resp_ev = base;
        resp_ev["response"] = resp_json(hop_url, hop.status, None, false, &hop.headers, Some(0));
        events.push(("network.responseStarted", resp_ev.clone()));
        events.push(("network.responseCompleted", resp_ev));
    }

    // 2. Final hop (redirectCount == row.redirects.len()).
    let bsz = row.post_data.as_ref().map_or(0, String::len);
    let req = build_request_data(
        &row.request_id,
        final_url,
        &row.method,
        &row.headers,
        bsz,
        &row.resource_type,
        jar,
        false,
        cookie_ov.as_ref(),
    );
    let mut base = json!({
        "context": context_id,
        "isBlocked": false,
        "navigation": nav,
        "redirectCount": row.redirects.len(),
        "request": req,
        "timestamp": timestamp_ms,
    });
    if let Some(uc) = user_context {
        base["userContext"] = json!(uc);
    }
    let skip_final_before = row.redirects.is_empty() && (emitted & PHASE_BEFORE_REQUEST) != 0;
    if !skip_final_before {
        let mut before = base.clone();
        before["initiator"] = json!({ "type": init });
        events.push(("network.beforeRequestSent", before));
    }
    let mut ev = base;
    if row.status == 0 && (row.error.is_some() || row.failure.is_some()) {
        ev["errorText"] = json!(row.error.as_deref().unwrap_or("net::ERR_FAILED"));
        events.push(("network.fetchError", ev));
    } else {
        let rh = &row.response_headers;
        ev["response"] = resp_json(
            final_url,
            row.status,
            custom_rp.as_deref(),
            row.from_cache,
            rh,
            Some(row.body_size),
        );
        if (emitted & PHASE_RESPONSE_STARTED) == 0 {
            events.push(("network.responseStarted", ev.clone()));
        }
        if matches!(row.status, 401 | 407)
            && (emitted & PHASE_AUTH_REQUIRED) == 0
            && !parse_auth_challenges(row.status, rh).is_empty()
        {
            events.push(("network.authRequired", ev.clone()));
        }
        events.push(("network.responseCompleted", ev));
    }
    events
}

#[allow(clippy::too_many_arguments)]
fn pause_event_payload(
    req: &InterceptedRequest,
    request_id: &str,
    context_id: &str,
    user_context: Option<&str>,
    phase: &str,
    intercepts: Option<&[String]>,
    timestamp_ms: u64,
    jar: Option<&CookieJar>,
) -> (&'static str, Value) {
    let bsz = req.post_data.as_ref().map_or(0, Vec::len);
    let fallback_to_jar = phase == "beforeRequestSent" && req.resource_type != "Document";
    let rdata = build_request_data(
        request_id,
        &req.url,
        &req.method,
        &req.headers,
        bsz,
        &req.resource_type,
        jar,
        fallback_to_jar,
        None,
    );
    let mut base = json!({
        "context": context_id,
        "isBlocked": intercepts.is_some(),
        "navigation": Value::Null,
        "redirectCount": req.redirect_hops.len(),
        "request": rdata,
        "timestamp": timestamp_ms,
    });
    if let Some(ics) = intercepts {
        base["intercepts"] = json!(ics);
    }
    if let Some(uc) = user_context {
        base["userContext"] = json!(uc);
    }
    let empty = HashMap::new();
    let rh = req.response_headers.as_ref().unwrap_or(&empty);
    match phase {
        "responseStarted" => {
            let sz = Some(req.response_body.as_ref().map_or(0, Vec::len));
            let st = req.response_status.unwrap_or(200);
            base["response"] = resp_json(&req.url, st, None, false, rh, sz);
            ("network.responseStarted", base)
        }
        "authRequired" => {
            let st = req.response_status.unwrap_or(401);
            base["response"] = resp_json(&req.url, st, None, false, rh, None);
            ("network.authRequired", base)
        }
        _ => {
            base["initiator"] = json!({ "type": initiator_for_resource_type(&req.resource_type) });
            ("network.beforeRequestSent", base)
        }
    }
}

/// Build a blocked `network.beforeRequestSent` / `network.responseStarted` /
/// `network.authRequired` event frame for an intercepted engine request.
#[allow(clippy::too_many_arguments)]
pub(crate) fn blocked_request_event(
    req: &InterceptedRequest,
    request_id: &str,
    context_id: &str,
    user_context: Option<&str>,
    phase: &str,
    intercepts: &[String],
    timestamp_ms: u64,
    jar: Option<&CookieJar>,
) -> (&'static str, Value) {
    pause_event_payload(
        req,
        request_id,
        context_id,
        user_context,
        phase,
        Some(intercepts),
        timestamp_ms,
        jar,
    )
}

/// Build an unblocked (`isBlocked: false`) event frame emitted at pause time
/// when interception is armed on the context but the current phase did not
/// block this request.
pub(crate) fn unblocked_pause_event(
    req: &InterceptedRequest,
    request_id: &str,
    context_id: &str,
    user_context: Option<&str>,
    phase: &str,
    timestamp_ms: u64,
    jar: Option<&CookieJar>,
) -> (&'static str, Value) {
    pause_event_payload(
        req,
        request_id,
        context_id,
        user_context,
        phase,
        None,
        timestamp_ms,
        jar,
    )
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

pub(super) fn is_valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.is_ascii()
        && name.bytes().all(is_http_token_byte)
        && !is_internal_header(name)
}

pub(super) fn is_valid_header_value(val: &str) -> bool {
    !val.contains(['\r', '\n', '\0'])
        && !val.starts_with([' ', '\t'])
        && !val.ends_with([' ', '\t'])
}

fn insert_combined_header(map: &mut HashMap<String, String>, name: String, value: String) {
    let sep = if name.eq_ignore_ascii_case("set-cookie") {
        "\n"
    } else if name.eq_ignore_ascii_case("cookie") {
        "; "
    } else {
        ", "
    };
    if let Some(key) = map.keys().find(|k| k.eq_ignore_ascii_case(&name)).cloned()
        && let Some(cur) = map.get_mut(&key)
    {
        if cur.is_empty() {
            *cur = value;
        } else if !value.is_empty() {
            cur.push_str(sep);
            cur.push_str(&value);
        }
    } else {
        map.insert(name, value);
    }
}

fn req_bytes_str(item: &Value) -> Result<String, BidiError> {
    let vn = item.get("value").ok_or_else(|| inv("missing 'value'"))?;
    parse_bytes_value_string(vn, MAX_HEADER_VALUE_BYTES)
}

fn parse_optional_headers(params: &Value) -> Result<ParsedHeaders, BidiError> {
    let Some(arr) = opt_arr(params, "headers", MAX_BIDI_HEADERS)? else {
        return Ok((None, Vec::new()));
    };
    let (mut map, mut set_cookies) = (HashMap::with_capacity(arr.len()), Vec::new());
    for item in arr {
        if !item.is_object() {
            return Err(inv("header must be object"));
        }
        let (name, val) = (req_str(item, "name", true)?, req_bytes_str(item)?);
        if !is_valid_header_name(name) || !is_valid_header_value(&val) {
            return Err(inv(format!("invalid HTTP header '{name}'")));
        }
        if name.eq_ignore_ascii_case("set-cookie") {
            set_cookies.push(val.clone());
        }
        insert_combined_header(&mut map, name.to_string(), val);
    }
    Ok((Some(map), set_cookies))
}

fn parse_cookie_pair(item: &Value) -> Result<(String, String), BidiError> {
    if !item.is_object() {
        return Err(inv("cookie must be object"));
    }
    let name = req_str(item, "name", true)?;
    if has_control_chars(name)
        || name.contains([';', '='])
        || name.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(inv("invalid cookie name"));
    }
    let val = req_bytes_str(item)?;
    if has_control_chars(&val) || val.contains(';') {
        return Err(inv("invalid cookie value"));
    }
    Ok((name.to_string(), val))
}

fn parse_optional_set_cookie_headers(params: &Value) -> Result<Vec<String>, BidiError> {
    let Some(arr) = opt_arr(params, "cookies", MAX_BIDI_HEADERS)? else {
        return Ok(Vec::new());
    };
    let mut lines = Vec::with_capacity(arr.len());
    for item in arr {
        let (name, val) = parse_cookie_pair(item)?;
        let mut line = format!("{name}={val}");
        for (k, attr, cap, ok0) in [
            ("domain", ";Domain=", 255, false),
            ("path", ";Path=", 4096, true),
            ("expiry", ";Expires=", 128, true),
        ] {
            if let Some(s) = opt_str(item, k)? {
                if (!ok0 && s.is_empty())
                    || s.len() > cap
                    || has_control_chars(s)
                    || s.contains(';')
                {
                    return Err(inv(format!("invalid cookie '{k}'")));
                }
                line.push_str(attr);
                line.push_str(s);
            }
        }
        if let Some(v) = item.get("maxAge") {
            let ma = v.as_i64().ok_or_else(|| inv("invalid cookie 'maxAge'"))?;
            line.push_str(&format!(";Max-Age={ma}"));
        }
        for (k, flag) in [("secure", ";Secure"), ("httpOnly", ";HttpOnly")] {
            if let Some(v) = item.get(k)
                && v.as_bool()
                    .ok_or_else(|| inv(format!("invalid cookie '{k}'")))?
            {
                line.push_str(flag);
            }
        }
        if let Some(ss) = opt_str(item, "sameSite")? {
            line.push_str(match ss {
                "strict" => ";SameSite=Strict",
                "lax" => ";SameSite=Lax",
                "none" => ";SameSite=None",
                "default" => "",
                _ => return Err(inv("invalid cookie sameSite")),
            });
        }
        lines.push(line);
    }
    Ok(lines)
}

fn parse_optional_contexts(params: &Value) -> Result<Option<Vec<String>>, BidiError> {
    let Some(arr) = opt_arr(params, "contexts", usize::MAX)? else {
        return Ok(None);
    };
    if arr.is_empty() {
        return Err(inv("'contexts' must be non-empty"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for x in arr {
        out.push(
            x.as_str()
                .ok_or_else(|| inv("invalid context id"))?
                .to_string(),
        );
    }
    Ok(Some(out))
}

fn parse_url_patterns(params: &Value) -> Result<Vec<BidiUrlPattern>, BidiError> {
    let Some(arr) = opt_arr(params, "urlPatterns", MAX_URL_PATTERNS)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if !item.is_object() {
            return Err(inv("urlPattern must be object"));
        }
        match req_str(item, "type", false)? {
            "string" => {
                let pat = req_str(item, "pattern", true)?;
                if pat.len() > MAX_STANDARD_URL_LEN
                    || has_control_chars(pat)
                    || url::Url::parse(pat).is_err()
                {
                    return Err(inv("malformed URL pattern"));
                }
                out.push(BidiUrlPattern::String(pat.to_string()));
            }
            "pattern" => {
                let f = |k: &str| -> Result<Option<String>, BidiError> {
                    let Some(s) = opt_str(item, k)? else {
                        return Ok(None);
                    };
                    if s.len() > MAX_STANDARD_URL_LEN
                        || has_control_chars(s)
                        || has_unescaped_urlpattern_special(s)
                    {
                        return Err(inv(format!("invalid '{k}'")));
                    }
                    Ok(Some(s.to_string()))
                };
                let (raw_proto, raw_host, raw_port) = (f("protocol")?, f("hostname")?, f("port")?);
                let (raw_path, raw_search) = (f("pathname")?, f("search")?);
                let bad_proto = raw_proto.as_deref().is_some_and(|p| {
                    let s = p.strip_suffix(':').unwrap_or(p);
                    s.is_empty()
                        || !s.as_bytes()[0].is_ascii_alphabetic()
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                });
                let protocol = raw_proto;
                let file_with_host = protocol.as_deref().is_some_and(|p| {
                    p.strip_suffix(':')
                        .unwrap_or(p)
                        .eq_ignore_ascii_case("file")
                }) && raw_host.is_some();
                let hostname = raw_host.map(|h| unescape_urlpattern(&h));
                let port = raw_port.map(|p| unescape_urlpattern(&p));
                let pathname = raw_path.map(|pn| unescape_urlpattern(&pn));
                let search = raw_search.map(|s| unescape_urlpattern(&s));
                let bad_host = hostname
                    .as_deref()
                    .is_some_and(|h| h.is_empty() || url::Host::parse(h).is_err());
                let bad_port = port.as_deref().is_some_and(|p| {
                    p.is_empty()
                        || !p.bytes().all(|b| b.is_ascii_digit())
                        || p.parse::<u16>().is_err()
                });
                let bad_path = pathname
                    .as_deref()
                    .is_some_and(|pn| pn.contains(['?', '#']));
                let bad_search = search.as_deref().is_some_and(|s| s.contains('#'));
                if bad_proto || file_with_host || bad_host || bad_port || bad_path || bad_search {
                    return Err(inv("invalid structured urlPattern"));
                }
                out.push(BidiUrlPattern::Pattern {
                    protocol,
                    hostname,
                    port,
                    pathname,
                    search,
                });
            }
            other => return Err(inv(format!("unsupported urlPattern type: {other}"))),
        }
    }
    Ok(out)
}

fn parse_password_credentials(val: &Value) -> Result<(String, String), BidiError> {
    if !val.is_object() || req_str(val, "type", false)? != "password" {
        return Err(inv("'credentials' must have type 'password'"));
    }
    Ok((
        req_str(val, "username", false)?.to_string(),
        req_str(val, "password", false)?.to_string(),
    ))
}

fn parse_response_parts(params: &Value) -> Result<ParsedResponse, BidiError> {
    let status = match params.get("statusCode") {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|c| (100..=599).contains(c))
                .ok_or_else(|| inv("invalid 'statusCode'"))? as u16,
        ),
    };
    let reason_phrase = match opt_str(params, "reasonPhrase")? {
        None => None,
        Some(rp) => {
            if rp.len() > 1024 || rp.contains(['\r', '\n', '\0']) {
                return Err(inv("invalid 'reasonPhrase'"));
            }
            Some(rp.to_string())
        }
    };
    let (mut headers, mut set_cookies) = parse_optional_headers(params)?;
    let extra = parse_optional_set_cookie_headers(params)?;
    if !extra.is_empty() {
        let map = headers.get_or_insert_with(HashMap::new);
        for line in &extra {
            insert_combined_header(map, "Set-Cookie".into(), line.clone());
        }
        set_cookies.extend(extra);
    }
    Ok((status, reason_phrase, headers, set_cookies))
}

struct PoppedFetch {
    pending: BidiPendingFetch,
    jar: Option<Arc<CookieJar>>,
    wants_response: bool,
}

impl PoppedFetch {
    fn apply_cookies(&self, lines: &[String]) {
        if let (Some(jar), Ok(u)) = (
            self.jar.as_ref(),
            url::Url::parse(&self.pending.request.url),
        ) {
            for line in lines {
                jar.set_cookie(line, &u);
            }
        }
    }

    fn finish(self, res: Res) -> BidiRes {
        let _ = self.pending.request.resolver.send(res);
        Ok(json!({}))
    }
}

async fn pop_pending_fetch(
    hub: &BidiHub,
    sid: &str,
    request_id: &str,
    allowed_phases: Option<&[&str]>,
    next_url: Option<&str>,
) -> Result<PoppedFetch, BidiError> {
    let guard = hub.lock().await;
    let sess = guard.sessions.get(sid).ok_or_else(no_sess)?;
    for slot in sess.contexts.values() {
        let mut map = slot
            .pending_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(ex) = map.get(request_id) else {
            continue;
        };
        if allowed_phases.is_some_and(|ps| !ps.contains(&ex.phase.as_str())) {
            return Err(inv(format!("request blocked in phase '{}'", ex.phase)));
        }
        let pending = map.remove(request_id).expect("checked");
        drop(map);
        let rk = sess.user_contexts.get(&slot.user_context);
        let jar = rk.and_then(|k| guard.contexts_reg.jar(k));
        let url = next_url.unwrap_or(&pending.request.url);
        let cid = &pending.context_id;
        let wants = pending.phase == "beforeRequestSent"
            && sess.intercepts.values().any(|ic| {
                ic.phases
                    .iter()
                    .any(|p| p == "responseStarted" || p == "authRequired")
                    && ic
                        .contexts
                        .as_deref()
                        .is_none_or(|c| c.iter().any(|x| x == cid))
                    && (ic.url_patterns.is_empty()
                        || ic
                            .url_patterns
                            .iter()
                            .any(|p| url_pattern_matches_bidi(p, url)))
            });
        return Ok(PoppedFetch {
            pending,
            jar,
            wants_response: wants,
        });
    }
    Err(BidiError::no_such_request(format!(
        "unknown request: {request_id}"
    )))
}

pub(crate) async fn handle_add_intercept(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let arr = opt_arr(params, "phases", 16)?
        .filter(|a| !a.is_empty())
        .ok_or_else(|| inv("empty 'phases'"))?;
    let mut phases = Vec::with_capacity(arr.len());
    for item in arr {
        let p = item
            .as_str()
            .filter(|p| matches!(*p, "beforeRequestSent" | "responseStarted" | "authRequired"))
            .ok_or_else(|| inv("unknown phase"))?;
        if !phases.iter().any(|e: &String| e == p) {
            phases.push(p.to_string());
        }
    }
    let contexts = parse_optional_contexts(params)?;
    let url_patterns = parse_url_patterns(params)?;
    let id = {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        if let Some(ref ctxs) = contexts {
            for cid in ctxs {
                if sess.extras.child_frames.contains_key(cid) {
                    return Err(inv(format!("context '{cid}' is not a top-level context")));
                }
                if !sess.contexts.contains_key(cid) {
                    return Err(BidiError::no_such_frame(format!("unknown context: {cid}")));
                }
            }
        }
        if sess.intercepts.len() >= MAX_INTERCEPTS_PER_SESSION {
            return Err(BidiError::unknown_error("maximum intercepts reached"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        register_intercept_order(&id);
        let ic = BidiNetworkIntercept {
            id: id.clone(),
            phases,
            contexts: contexts.clone(),
            url_patterns,
        };
        sess.intercepts.insert(id.clone(), ic);
        id
    };
    super::push::ensure_fetch_armed(hub, sid, contexts.as_deref()).await;
    Ok(json!({ "intercept": id }))
}

pub(crate) async fn handle_remove_intercept(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let id = req_str(params, "intercept", false)?;
    {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        if sess.intercepts.remove(id).is_none() {
            return Err(BidiError::no_such_intercept(format!(
                "unknown intercept: {id}"
            )));
        }
        unregister_intercept_order(id);
    }
    super::push::disarm_fetch_if_unused(hub, sid).await;
    Ok(json!({}))
}

pub(crate) async fn handle_continue_request(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let req_id = req_str(params, "request", false)?;
    let allow_file = diting::diting_net::client::allow_file_access();
    let mut url = None;
    if let Some(u) = opt_str(params, "url")? {
        validate_nav_url(u, allow_file).map_err(inv)?;
        url = Some(u.to_string());
    }
    let mut method = None;
    if let Some(m) = opt_str(params, "method")? {
        if m.is_empty() || m.len() > 64 || !m.is_ascii() || !m.bytes().all(is_http_token_byte) {
            return Err(inv("invalid HTTP method"));
        }
        method = Some(m.to_string());
    }
    let (mut headers, _) = parse_optional_headers(params)?;
    let cookies = match opt_arr(params, "cookies", MAX_BIDI_HEADERS)? {
        None => None,
        Some(a) => Some(
            a.iter()
                .map(parse_cookie_pair)
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let body = opt_body(params)?;

    let popped = pop_pending_fetch(
        hub,
        sid,
        req_id,
        Some(&["beforeRequestSent"]),
        url.as_deref(),
    )
    .await?;
    if let Some(ref u) = url
        && popped.pending.request.resource_type == "Document"
    {
        update_doc_emitted_url(req_id, u);
    }
    let mut explicit_cookie_names: Option<HashSet<String>> = None;
    if let Some(ref hdrs) = headers
        && let Some((_, ck_val)) = hdrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
    {
        explicit_cookie_names = Some(
            ck_val
                .split(';')
                .filter_map(|p| p.trim().split_once('=').map(|(n, _)| n.trim()))
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect(),
        );
    }
    if let Some(pairs) = cookies {
        let names: HashSet<String> = pairs.iter().map(|(n, _)| n.clone()).collect();
        explicit_cookie_names = Some(names);
        let orig = &popped.pending.request.headers;
        let map = headers.get_or_insert_with(|| {
            orig.iter()
                .filter(|(k, _)| !is_internal_header(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        map.retain(|k, _| !k.eq_ignore_ascii_case("cookie"));
        if !pairs.is_empty() {
            let line: Vec<String> = pairs.into_iter().map(|(n, v)| format!("{n}={v}")).collect();
            map.insert("Cookie".into(), line.join("; "));
        }
    }
    if let Some(names) = explicit_cookie_names {
        let eff_url = url.as_deref().unwrap_or(&popped.pending.request.url);
        remember_cookie_override(
            req_id,
            &popped.pending.context_id,
            eff_url,
            popped.pending.request.resource_type == "Document",
            names,
        );
    }
    if popped.wants_response {
        let h = headers.get_or_insert_with(|| {
            HashMap::from([("__diting_headers_unspecified".into(), "1".into())])
        });
        h.insert("__diting_intercept_response".into(), "1".into());
    }
    popped.finish(Res::Continue {
        url,
        method,
        headers,
        body,
    })
}

pub(crate) async fn handle_continue_response(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let req_id = req_str(params, "request", false)?;
    let (status, reason_phrase, mut headers, set_cookies) = parse_response_parts(params)?;
    let creds = match params.get("credentials") {
        None => None,
        Some(v) => Some(parse_password_credentials(v)?),
    };
    let popped = pop_pending_fetch(
        hub,
        sid,
        req_id,
        Some(&["responseStarted", "authRequired"]),
        None,
    )
    .await?;
    if popped.pending.phase == "authRequired" {
        return match creds {
            Some((u, p)) => popped.finish(Res::Auth {
                username: Some(u),
                password: Some(p),
                cancel: false,
            }),
            None => popped.finish(Res::Auth {
                username: Some(String::new()),
                password: Some(String::new()),
                cancel: false,
            }),
        };
    }
    if let Some(rp) = reason_phrase {
        remember_reason_phrase(
            req_id,
            &popped.pending.context_id,
            &popped.pending.request.url,
            popped.pending.request.resource_type == "Document",
            rp,
        );
    }
    popped.apply_cookies(&set_cookies);
    if let Some(ref mut map) = headers
        && map.is_empty()
    {
        // Engine ignores empty response-header maps on `Continue`, so insert a
        // stripped internal sentinel to clear original server headers.
        map.insert("__diting_clear_headers".into(), "1".into());
    }
    if let Some(code) = status {
        headers
            .get_or_insert_with(HashMap::new)
            .insert("__diting_override_status".into(), code.to_string());
    }
    popped.finish(Res::Continue {
        url: None,
        method: None,
        headers,
        body: None,
    })
}

pub(crate) async fn handle_provide_response(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let req_id = req_str(params, "request", false)?;
    let (status, reason_phrase, headers, set_cookies) = parse_response_parts(params)?;
    let body_opt = opt_body(params)?;
    let has_override =
        status.is_some() || headers.is_some() || body_opt.is_some() || !set_cookies.is_empty();
    let body = body_opt.unwrap_or_default();
    let popped = pop_pending_fetch(hub, sid, req_id, None, None).await?;
    if popped.pending.phase == "authRequired" && !has_override {
        return popped.finish(Res::Auth {
            username: Some(String::new()),
            password: Some(String::new()),
            cancel: false,
        });
    }
    if let Some(rp) = reason_phrase {
        remember_reason_phrase(
            req_id,
            &popped.pending.context_id,
            &popped.pending.request.url,
            popped.pending.request.resource_type == "Document",
            rp,
        );
    }
    popped.apply_cookies(&set_cookies);
    let (status, headers) = (status.unwrap_or(200), headers.unwrap_or_default());
    popped.finish(Res::Fulfill {
        status,
        headers,
        body,
    })
}

pub(crate) async fn handle_fail_request(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let popped = pop_pending_fetch(
        hub,
        sid,
        req_str(params, "request", false)?,
        Some(&["beforeRequestSent", "responseStarted"]),
        None,
    )
    .await?;
    popped.finish(Res::Fail {
        reason: "BlockedByClient".into(),
    })
}

pub(crate) async fn handle_continue_with_auth(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let (req_id, action) = (
        req_str(params, "request", false)?,
        req_str(params, "action", true)?,
    );
    let (res, is_default) = match action {
        "provideCredentials" => {
            let cv = params
                .get("credentials")
                .ok_or_else(|| inv("missing 'credentials'"))?;
            let (u, p) = parse_password_credentials(cv)?;
            (
                Res::Auth {
                    username: Some(u),
                    password: Some(p),
                    cancel: false,
                },
                false,
            )
        }
        "cancel" | "default" => {
            if params.get("credentials").is_some() {
                return Err(inv("'credentials' only valid for 'provideCredentials'"));
            }
            (
                Res::Auth {
                    username: None,
                    password: None,
                    cancel: action == "cancel",
                },
                action == "default",
            )
        }
        _ => return Err(inv("invalid continueWithAuth action")),
    };
    let popped = pop_pending_fetch(hub, sid, req_id, Some(&["authRequired"]), None).await?;
    if is_default {
        // W3C BiDi `action: "default"` delegates to a native auth prompt; keep
        // the request briefly paused rather than immediately completing 401.
        let resolver = popped.pending.request.resolver;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let _ = resolver.send(res);
        });
        return Ok(json!({}));
    }
    popped.finish(res)
}

pub(crate) async fn handle_set_cache_behavior(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let behavior = req_str(params, "cacheBehavior", true)?;
    if !matches!(behavior, "default" | "bypass") {
        return Err(inv("invalid cacheBehavior"));
    }
    let contexts = parse_optional_contexts(params)?;
    let disabled = behavior == "bypass";
    let engines: Vec<String> = {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        if let Some(ref ctxs) = contexts {
            let mut seen = HashSet::with_capacity(ctxs.len());
            let mut out = Vec::with_capacity(ctxs.len());
            for cid in ctxs {
                if sess.extras.child_frames.contains_key(cid) {
                    return Err(inv(format!("context '{cid}' is not a top-level context")));
                }
                if !sess.contexts.contains_key(cid) {
                    return Err(BidiError::no_such_frame(format!("unknown context: {cid}")));
                }
            }
            for cid in ctxs {
                if let Some(slot) = sess.contexts.get_mut(cid) {
                    slot.meta.cache_bypass = disabled;
                    if seen.insert(cid.as_str()) {
                        out.push(slot.engine_session.clone());
                    }
                }
            }
            out
        } else {
            sess.cache_behavior_global = behavior.to_string();
            for slot in sess.contexts.values_mut() {
                slot.meta.cache_bypass = disabled;
            }
            sess.contexts
                .values()
                .map(|s| s.engine_session.clone())
                .collect()
        }
    };
    for engine in engines {
        let op = PageOp::CacheDisabled { disabled };
        send_command(&engine, |reply| SessionCommand::Page { op, reply })
            .await
            .map_err(BidiError::from_session_err)?;
    }
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use tokio::sync::{Mutex, Notify, oneshot, watch};

    use super::*;
    use crate::bidi::hub::{BidiContextSlot, BidiHubState, BidiSession, DEFAULT_USER_CONTEXT};
    use crate::context_registry::BrowserContextRegistry;

    async fn test_hub_with_session(sid: &str, ctx_id: &str) -> BidiHub {
        let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
        let mut guard = hub.lock().await;
        let reg_key = format!("test:{sid}:default");
        let iso = BrowserContextRegistry::new_isolated(
            reg_key.clone(),
            None,
            None,
            reg_key.clone(),
            vec![],
        );
        guard.contexts_reg.insert(iso);
        let (nav_tx, _) = watch::channel(false);
        let slot = BidiContextSlot {
            context_id: ctx_id.to_string(),
            engine_session: "nonexistent-engine".to_string(),
            user_context: DEFAULT_USER_CONTEXT.to_string(),
            url: "https://example.com/page".to_string(),
            title: String::new(),
            realm_id: "realm-1".to_string(),
            sandbox_realms: HashMap::new(),
            nav_commit_in_flight: Arc::new(nav_tx),
            nav_barrier: Arc::new(Notify::new()),
            pending_fetches: Arc::new(StdMutex::new(HashMap::new())),
            pending_dialog: Arc::new(StdMutex::new(None)),
            fetch_armed: true,
            pressed_keys: Vec::new(),
            pressed_buttons: Vec::new(),
            push_task: None,
            dialog_task: None,
            fetch_task: None,
            meta: Default::default(),
        };
        let mut contexts = HashMap::new();
        contexts.insert(ctx_id.to_string(), slot);
        let mut user_contexts = HashMap::new();
        user_contexts.insert(DEFAULT_USER_CONTEXT.to_string(), reg_key);
        guard.sessions.insert(
            sid.to_string(),
            BidiSession {
                id: sid.to_string(),
                is_standalone: true,
                default_user_context: DEFAULT_USER_CONTEXT.to_string(),
                user_contexts,
                contexts,
                context_order: vec![ctx_id.to_string()],
                clients: HashMap::new(),
                intercepts: HashMap::new(),
                bidi_init_scripts: HashMap::new(),
                accept_insecure_certs: false,
                unhandled_prompt_behavior: json!("dismiss"),
                cache_behavior_global: "default".to_string(),
                extras: Default::default(),
            },
        );
        drop(guard);
        hub
    }

    async fn insert_pending(
        hub: &BidiHub,
        sid: &str,
        ctx_id: &str,
        req_id: &str,
        phase: &str,
        url: &str,
    ) -> oneshot::Receiver<Res> {
        let (tx, rx) = oneshot::channel();
        let guard = hub.lock().await;
        let slot = &guard.sessions[sid].contexts[ctx_id];
        slot.pending_fetches.lock().unwrap().insert(
            req_id.to_string(),
            BidiPendingFetch {
                request_id: req_id.to_string(),
                context_id: ctx_id.to_string(),
                phase: phase.to_string(),
                intercepts: vec!["intercept-1".to_string()],
                request: InterceptedRequest {
                    url: url.to_string(),
                    method: "GET".to_string(),
                    headers: HashMap::from([("x-orig".to_string(), "1".to_string())]),
                    post_data: None,
                    resource_type: "Fetch".to_string(),
                    request_id: req_id.to_string(),
                    initial_url: None,
                    redirect_hops: Vec::new(),
                    response_status: (phase != "beforeRequestSent").then_some(200),
                    response_headers: None,
                    response_body: None,
                    resolver: tx,
                },
            },
        );
        rx
    }

    #[tokio::test]
    async fn add_and_remove_intercept_validation_and_cap() {
        let hub = test_hub_with_session("s1", "c1").await;

        assert_eq!(
            handle_add_intercept(&hub, "s1", &json!({"phases": []}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(&hub, "s1", &json!({"phases": ["bogus"]}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "contexts": []})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "contexts": ["missing"]})
            )
            .await
            .unwrap_err()
            .error,
            "no such frame"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "string", "pattern": "not-a-url"}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "port": "abc"}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "hostname": "bad/host"}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "pathname": "*"}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_add_intercept(
                &hub,
                "s1",
                &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "protocol": "file", "hostname": "example.com"}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );

        let added = handle_add_intercept(
            &hub,
            "s1",
            &json!({
                "phases": ["beforeRequestSent", "responseStarted"],
                "contexts": ["c1"],
                "urlPatterns": [
                    {"type": "string", "pattern": "https://example.com/path"},
                    {"type": "pattern", "protocol": "https", "hostname": "example.com", "port": "443"}
                ]
            }),
        )
        .await
        .unwrap();
        let ic_id = added["intercept"].as_str().unwrap().to_string();
        assert!(uuid::Uuid::parse_str(&ic_id).is_ok());
        assert_eq!(
            handle_remove_intercept(&hub, "s1", &json!({"intercept": ic_id}))
                .await
                .unwrap(),
            json!({})
        );
        assert_eq!(
            handle_remove_intercept(&hub, "s1", &json!({"intercept": ic_id}))
                .await
                .unwrap_err()
                .error,
            "no such intercept"
        );

        for _ in 0..MAX_INTERCEPTS_PER_SESSION {
            handle_add_intercept(&hub, "s1", &json!({"phases": ["beforeRequestSent"]}))
                .await
                .unwrap();
        }
        assert_eq!(
            handle_add_intercept(&hub, "s1", &json!({"phases": ["beforeRequestSent"]}))
                .await
                .unwrap_err()
                .error,
            "unknown error"
        );
    }

    #[tokio::test]
    async fn continue_provide_fail_and_auth_resolutions() {
        let hub = test_hub_with_session("s1", "c1").await;

        handle_add_intercept(&hub, "s1", &json!({"phases": ["responseStarted"]}))
            .await
            .unwrap();
        let rx1 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r1",
            "beforeRequestSent",
            "https://example.com/a",
        )
        .await;
        assert_eq!(
            handle_continue_request(
                &hub,
                "s1",
                &json!({"request": "r1", "headers": [{"name": "X-A", "value": {"type": "string", "value": "bad\r\n"}}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_continue_request(
                &hub,
                "s1",
                &json!({"request": "r1", "headers": [{"name": "X-A", "value": {"type": "string", "value": " leading"}}]})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_continue_response(&hub, "s1", &json!({"request": "r1"}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        handle_continue_request(
            &hub,
            "s1",
            &json!({
                "request": "r1",
                "url": "https://example.com/b",
                "method": "POST",
                "headers": [{"name": "X-Test", "value": {"type": "string", "value": "ok"}}],
                "cookies": [{"name": "sid", "value": {"type": "string", "value": "42"}}],
                "body": {"type": "base64", "value": "aGVsbG8="}
            }),
        )
        .await
        .unwrap();
        match rx1.await.unwrap() {
            Res::Continue {
                url,
                method,
                headers,
                body,
            } => {
                assert_eq!(url.as_deref(), Some("https://example.com/b"));
                assert_eq!(method.as_deref(), Some("POST"));
                let h = headers.unwrap();
                assert_eq!(h.get("X-Test").map(String::as_str), Some("ok"));
                assert_eq!(h.get("Cookie").map(String::as_str), Some("sid=42"));
                assert_eq!(
                    h.get("__diting_intercept_response").map(String::as_str),
                    Some("1")
                );
                assert_eq!(body.as_deref(), Some(b"hello".as_slice()));
            }
            other => panic!("expected Continue, got {other:?}"),
        }

        let rx2 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r2",
            "responseStarted",
            "https://example.com/b",
        )
        .await;
        handle_continue_response(
            &hub,
            "s1",
            &json!({
                "request": "r2",
                "statusCode": 201,
                "cookies": [{"name": "resp_ck", "value": {"type": "string", "value": "v1"}, "path": "/"}]
            }),
        )
        .await
        .unwrap();
        match rx2.await.unwrap() {
            Res::Continue { headers, .. } => {
                let h = headers.unwrap();
                assert_eq!(
                    h.get("__diting_override_status").map(String::as_str),
                    Some("201")
                );
                assert_eq!(
                    h.get("Set-Cookie").map(String::as_str),
                    Some("resp_ck=v1;Path=/")
                );
            }
            other => panic!("expected Continue, got {other:?}"),
        }

        let rx3 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r3",
            "beforeRequestSent",
            "https://example.com/c",
        )
        .await;
        handle_provide_response(
            &hub,
            "s1",
            &json!({
                "request": "r3",
                "statusCode": 202,
                "headers": [{"name": "Content-Type", "value": {"type": "string", "value": "text/plain"}}],
                "cookies": [{"name": "prov_ck", "value": {"type": "string", "value": "ok"}, "path": "/"}],
                "body": {"type": "string", "value": "mocked"}
            }),
        )
        .await
        .unwrap();
        match rx3.await.unwrap() {
            Res::Fulfill {
                status,
                headers,
                body,
            } => {
                assert_eq!(status, 202);
                assert_eq!(
                    headers.get("Content-Type").map(String::as_str),
                    Some("text/plain")
                );
                assert_eq!(body, b"mocked");
            }
            other => panic!("expected Fulfill, got {other:?}"),
        }
        {
            let guard = hub.lock().await;
            let jar = guard.contexts_reg.jar("test:s1:default").unwrap();
            let names: Vec<String> = jar.get_all_cookies().into_iter().map(|c| c.name).collect();
            assert!(names.contains(&"resp_ck".to_string()));
            assert!(names.contains(&"prov_ck".to_string()));
        }

        let rx4 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r4",
            "beforeRequestSent",
            "https://example.com/d",
        )
        .await;
        handle_fail_request(&hub, "s1", &json!({"request": "r4"}))
            .await
            .unwrap();
        assert!(matches!(rx4.await.unwrap(), Res::Fail { .. }));

        let rx5 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r5",
            "authRequired",
            "https://example.com/auth",
        )
        .await;
        assert_eq!(
            handle_fail_request(&hub, "s1", &json!({"request": "r5"}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            handle_continue_with_auth(
                &hub,
                "s1",
                &json!({"request": "r5", "action": "provideCredentials"})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        handle_continue_with_auth(
            &hub,
            "s1",
            &json!({"request": "r5", "action": "provideCredentials", "credentials": {"type": "password", "username": "u", "password": "p"}}),
        )
        .await
        .unwrap();
        assert!(matches!(
            rx5.await.unwrap(),
            Res::Auth { username: Some(u), password: Some(p), cancel: false } if u == "u" && p == "p"
        ));

        let rx6 = insert_pending(
            &hub,
            "s1",
            "c1",
            "r6",
            "authRequired",
            "https://example.com/auth",
        )
        .await;
        handle_continue_with_auth(&hub, "s1", &json!({"request": "r6", "action": "cancel"}))
            .await
            .unwrap();
        assert!(matches!(
            rx6.await.unwrap(),
            Res::Auth {
                username: None,
                password: None,
                cancel: true
            }
        ));

        assert_eq!(
            handle_fail_request(&hub, "s1", &json!({"request": ""}))
                .await
                .unwrap_err()
                .error,
            "no such request"
        );
        assert_eq!(
            handle_fail_request(&hub, "s1", &json!({"request": "missing"}))
                .await
                .unwrap_err()
                .error,
            "no such request"
        );
    }

    #[tokio::test]
    async fn set_cache_behavior_and_data_collector_validation() {
        let hub = test_hub_with_session("s1", "c1").await;
        assert_eq!(
            handle_set_cache_behavior(&hub, "s1", &json!({"cacheBehavior": "bogus"}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            handle_set_cache_behavior(
                &hub,
                "s1",
                &json!({"cacheBehavior": "bypass", "contexts": []})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            handle_set_cache_behavior(
                &hub,
                "s1",
                &json!({"cacheBehavior": "bypass", "contexts": ["no-ctx"]})
            )
            .await
            .unwrap_err()
            .error,
            "no such frame"
        );

        // Data collector lifecycle & validation.
        assert_eq!(
            dispatch(
                &hub,
                "s1",
                "network.addDataCollector",
                &json!({"dataTypes": [], "maxEncodedDataSize": 100})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        assert_eq!(
            dispatch(
                &hub,
                "s1",
                "network.addDataCollector",
                &json!({"dataTypes": ["response"], "maxEncodedDataSize": 0})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
        let added = dispatch(
            &hub,
            "s1",
            "network.addDataCollector",
            &json!({"dataTypes": ["request", "response"], "maxEncodedDataSize": 1024}),
        )
        .await
        .unwrap();
        let cid = added["collector"].as_str().unwrap().to_string();
        {
            let mut g = hub.lock().await;
            let s = g.sessions.get_mut("s1").unwrap();
            store_collected_data_locked(s, "req-1", "c1", "default", "response", b"hello".to_vec());
        }
        let got = dispatch(
            &hub,
            "s1",
            "network.getData",
            &json!({"request": "req-1", "dataType": "response", "collector": cid, "disown": true}),
        )
        .await
        .unwrap();
        assert_eq!(got, json!({"bytes": {"type": "string", "value": "hello"}}));
        assert_eq!(
            dispatch(
                &hub,
                "s1",
                "network.getData",
                &json!({"request": "req-1", "dataType": "response"})
            )
            .await
            .unwrap_err()
            .error,
            "no such network data"
        );
        assert_eq!(
            dispatch(
                &hub,
                "s1",
                "network.removeDataCollector",
                &json!({"collector": cid})
            )
            .await
            .unwrap(),
            json!({})
        );
        assert_eq!(
            dispatch(
                &hub,
                "s1",
                "network.removeDataCollector",
                &json!({"collector": cid})
            )
            .await
            .unwrap_err()
            .error,
            "no such network collector"
        );
    }

    #[test]
    fn auth_challenges_and_canonical_status_text() {
        assert_eq!(canonical_status_text(203), "Non-Authoritative Information");
        assert_eq!(canonical_status_text(200), "OK");
        let hdrs = HashMap::from([(
            "www-authenticate".to_string(),
            "Basic REALM=\"testrealm\", Digest realm=\"other\"".to_string(),
        )]);
        let ch = parse_auth_challenges(401, &hdrs);
        assert_eq!(
            ch,
            vec![
                json!({"scheme": "Basic", "realm": "testrealm"}),
                json!({"scheme": "Digest", "realm": "other"})
            ]
        );
        let bidi_hdrs = headers_to_bidi(&HashMap::from([
            ("set-cookie".to_string(), "a=1\nb=2".to_string()),
            ("__diting_internal".to_string(), "x".to_string()),
        ]));
        assert_eq!(
            bidi_hdrs,
            vec![
                json!({"name": "Set-Cookie", "value": {"type": "string", "value": "a=1"}}),
                json!({"name": "Set-Cookie", "value": {"type": "string", "value": "b=2"}}),
            ]
        );
    }
}
