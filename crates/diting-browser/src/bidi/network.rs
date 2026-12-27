//! W3C WebDriver BiDi `network` module: event projection, URL pattern matching,
//! request/response/auth interception commands, and cache behavior control.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use diting::diting_browser::page::NetworkEvent;
use diting::diting_net::{InterceptResolution as Res, InterceptedRequest};
use serde_json::{Map, Value, json};

use crate::server::validate_nav_url;
use crate::server::validation::{MAX_STANDARD_URL_LEN, has_control_chars};
use crate::session::{PageOp, SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{BidiHub, BidiNetworkIntercept, BidiPendingFetch, BidiUrlPattern};
use super::storage::{parse_bytes_value, parse_bytes_value_string};

const MAX_INTERCEPTS_PER_SESSION: usize = 128;
const MAX_URL_PATTERNS: usize = 256;
const MAX_BIDI_HEADERS: usize = 256;
const MAX_HEADER_VALUE_BYTES: usize = 64 * 1024;
const MAX_BIDI_BODY_BYTES: usize = 16 * 1024 * 1024;
const TIMING_KEYS: &str = "timeOrigin requestTime redirectStart redirectEnd fetchStart \
    dnsStart dnsEnd connectStart connectEnd tlsStart requestStart responseStart responseEnd";

type BidiRes = Result<Value, BidiError>;
type ParsedHeaders = (Option<HashMap<String, String>>, Vec<String>);
type ParsedResponse = (Option<u16>, Option<HashMap<String, String>>, Vec<String>);

fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

fn no_sess() -> BidiError {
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
    let Some(x) = v.get(k).filter(|x| !x.is_null()) else {
        return Ok(None);
    };
    x.as_str()
        .map(Some)
        .ok_or_else(|| inv(format!("'{k}' must be string")))
}

fn opt_arr<'a>(v: &'a Value, k: &str, max: usize) -> Result<Option<&'a [Value]>, BidiError> {
    let Some(x) = v.get(k).filter(|x| !x.is_null()) else {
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
    match v.get("body").filter(|x| !x.is_null()) {
        None => Ok(None),
        Some(x) => parse_bytes_value(x, MAX_BIDI_BODY_BYTES).map(Some),
    }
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
        _ => Err(BidiError::unknown_command(format!(
            "unknown network command: {method}"
        ))),
    }
}

/// Convert a header map to W3C BiDi `network.Header` list.
pub(crate) fn headers_to_bidi(headers: &HashMap<String, String>) -> Vec<Value> {
    let mut keys: Vec<&String> = headers.keys().collect();
    keys.sort();
    keys.into_iter()
        .map(|k| json!({ "name": k, "value": { "type": "string", "value": headers[k] } }))
        .collect()
}

/// Match a URL string against a W3C BiDi `network.UrlPattern`.
pub(crate) fn url_pattern_matches_bidi(pattern: &BidiUrlPattern, raw_url: &str) -> bool {
    match pattern {
        BidiUrlPattern::String(pat) => {
            pat == raw_url || diting::diting_net::url_pattern_matches(pat, raw_url)
        }
        BidiUrlPattern::Pattern {
            protocol,
            hostname,
            port,
            pathname,
            search,
        } => {
            let Ok(u) = url::Url::parse(raw_url) else {
                return false;
            };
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
                    u.path() == w || diting::diting_net::url_pattern_matches(w, u.path())
                })
                && search
                    .as_deref()
                    .is_none_or(|s| got_q == s.strip_prefix('?').unwrap_or(s))
        }
    }
}

fn build_request_data(
    id: &str,
    url: &str,
    method: &str,
    hdrs: &HashMap<String, String>,
    body: usize,
) -> Value {
    let timings: Map<String, Value> = TIMING_KEYS
        .split_whitespace()
        .map(|k| (k.into(), json!(0)))
        .collect();
    let h_sz: usize = hdrs.iter().map(|(k, v)| k.len() + v.len() + 4).sum();
    json!({
        "request": id, "url": url, "method": method, "headers": headers_to_bidi(hdrs),
        "cookies": [], "headersSize": h_sz, "bodySize": body, "timings": Value::Object(timings),
    })
}

fn resp_json(
    url: &str,
    st: u16,
    txt: &str,
    cache: bool,
    hdrs: &HashMap<String, String>,
    body: Option<usize>,
) -> Value {
    let (mime, h_sz, b_sz) = match body {
        None => (String::new(), 0, 0),
        Some(b) => {
            let m = hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.split(';').next().unwrap_or("").trim().to_string())
                .unwrap_or_default();
            (m, hdrs.iter().map(|(k, v)| k.len() + v.len() + 4).sum(), b)
        }
    };
    json!({
        "url": url, "protocol": "http/1.1", "status": st, "statusText": txt,
        "fromCache": cache, "headers": headers_to_bidi(hdrs), "mimeType": mime,
        "bytesReceived": b_sz + h_sz, "headersSize": h_sz, "bodySize": b_sz,
        "content": { "size": b_sz },
    })
}

/// Project one finished engine [`NetworkEvent`] into W3C BiDi `network.*` events
/// (`network.beforeRequestSent`, followed by `network.responseStarted` +
/// `network.responseCompleted`, or `network.fetchError` on failure).
pub(crate) fn project_network_event(
    row: &NetworkEvent,
    context_id: &str,
    navigation_id: Option<&str>,
    timestamp_ms: u64,
) -> Vec<(&'static str, Value)> {
    let nav = navigation_id.map_or(Value::Null, |s| Value::String(s.to_string()));
    let bsz = row.post_data.as_ref().map_or(0, String::len);
    let url = if row.final_url.is_empty() {
        &row.url
    } else {
        &row.final_url
    };
    let req = build_request_data(&row.request_id, url, &row.method, &row.headers, bsz);
    let base = json!({
        "context": context_id, "isBlocked": false, "navigation": nav,
        "redirectCount": row.redirects.len(), "request": req, "timestamp": timestamp_ms,
    });
    let init = match row.resource_type.as_str() {
        "Fetch" | "XHR" | "Script" => "script",
        "Document" => "other",
        _ => "parser",
    };
    let mut before = base.clone();
    before["initiator"] = json!({ "type": init });
    let mut events = vec![("network.beforeRequestSent", before)];
    let mut ev = base;
    if row.status == 0 && (row.error.is_some() || row.failure.is_some()) {
        ev["errorText"] = json!(row.error.as_deref().unwrap_or("net::ERR_FAILED"));
        events.push(("network.fetchError", ev));
    } else {
        let rh = &row.response_headers;
        ev["response"] = resp_json(url, row.status, "", row.from_cache, rh, Some(row.body_size));
        events.push(("network.responseStarted", ev.clone()));
        events.push(("network.responseCompleted", ev));
    }
    events
}

/// Build a blocked `network.beforeRequestSent` / `network.responseStarted` /
/// `network.authRequired` event frame for an intercepted engine request.
pub(crate) fn blocked_request_event(
    req: &InterceptedRequest,
    request_id: &str,
    context_id: &str,
    phase: &str,
    intercepts: &[String],
    timestamp_ms: u64,
) -> (&'static str, Value) {
    let bsz = req.post_data.as_ref().map_or(0, Vec::len);
    let rdata = build_request_data(request_id, &req.url, &req.method, &req.headers, bsz);
    let mut base = json!({
        "context": context_id, "isBlocked": true, "intercepts": intercepts,
        "navigation": Value::Null, "redirectCount": req.redirect_hops.len(),
        "request": rdata, "timestamp": timestamp_ms,
    });
    let empty = HashMap::new();
    let rh = req.response_headers.as_ref().unwrap_or(&empty);
    match phase {
        "responseStarted" => {
            let sz = Some(req.response_body.as_ref().map_or(0, Vec::len));
            let st = req.response_status.unwrap_or(200);
            base["response"] = resp_json(&req.url, st, "", false, rh, sz);
            ("network.responseStarted", base)
        }
        "authRequired" => {
            let st = req.response_status.unwrap_or(401);
            base["response"] = resp_json(&req.url, st, "Unauthorized", false, rh, None);
            ("network.authRequired", base)
        }
        _ => {
            base["initiator"] = json!({ "type": "other" });
            ("network.beforeRequestSent", base)
        }
    }
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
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
        let internal = name
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("__diting_"));
        if !name.is_ascii()
            || !name.bytes().all(is_http_token_byte)
            || internal
            || val.contains(['\r', '\n', '\0'])
        {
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
            ("domain", "; Domain=", 255, false),
            ("path", "; Path=", 4096, true),
            ("expiry", "; Expires=", 128, true),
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
        if let Some(v) = item.get("maxAge").filter(|v| !v.is_null()) {
            let ma = v.as_i64().ok_or_else(|| inv("invalid cookie 'maxAge'"))?;
            line.push_str(&format!("; Max-Age={ma}"));
        }
        for (k, flag) in [("secure", "; Secure"), ("httpOnly", "; HttpOnly")] {
            if let Some(v) = item.get(k).filter(|v| !v.is_null())
                && v.as_bool()
                    .ok_or_else(|| inv(format!("invalid cookie '{k}'")))?
            {
                line.push_str(flag);
            }
        }
        if let Some(ss) = opt_str(item, "sameSite")? {
            line.push_str(match ss {
                "strict" => "; SameSite=Strict",
                "lax" => "; SameSite=Lax",
                "none" => "; SameSite=None",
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
                .filter(|s| !s.is_empty())
                .ok_or_else(|| inv("invalid context id"))?
                .into(),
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
                if pat.len() > MAX_STANDARD_URL_LEN || has_control_chars(pat) {
                    return Err(inv("invalid URL pattern"));
                }
                let mut ok = url::Url::parse(pat).is_ok();
                if !ok && pat.contains('*') {
                    let s = pat
                        .strip_prefix("*://")
                        .map_or_else(|| pat.to_string(), |r| format!("http://{r}"))
                        .replace(":*/", ":80/");
                    let s = s
                        .strip_suffix(":*")
                        .map_or(s.clone(), |p| format!("{p}:80"));
                    ok = url::Url::parse(&s).is_ok();
                }
                if !ok {
                    return Err(inv("malformed URL pattern"));
                }
                out.push(BidiUrlPattern::String(pat.to_string()));
            }
            "pattern" => {
                let f = |k: &str| -> Result<Option<String>, BidiError> {
                    let Some(s) = opt_str(item, k)? else {
                        return Ok(None);
                    };
                    if s.len() > MAX_STANDARD_URL_LEN || has_control_chars(s) {
                        return Err(inv(format!("invalid '{k}'")));
                    }
                    Ok(Some(s.to_string()))
                };
                let (protocol, hostname, port) = (f("protocol")?, f("hostname")?, f("port")?);
                let (pathname, search) = (f("pathname")?, f("search")?);
                let bad_proto = protocol.as_deref().is_some_and(|p| {
                    let s = p.strip_suffix(':').unwrap_or(p);
                    s.is_empty()
                        || !s.as_bytes()[0].is_ascii_alphabetic()
                        || !s
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                });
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
                if bad_proto || bad_host || bad_port || bad_path || bad_search {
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
    let status = match params.get("statusCode").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|c| (100..=599).contains(c))
                .ok_or_else(|| inv("invalid 'statusCode'"))? as u16,
        ),
    };
    if opt_str(params, "reasonPhrase")?
        .is_some_and(|rp| rp.len() > 1024 || rp.contains(['\r', '\n', '\0']))
    {
        return Err(inv("invalid 'reasonPhrase'"));
    }
    let (mut headers, mut set_cookies) = parse_optional_headers(params)?;
    let extra = parse_optional_set_cookie_headers(params)?;
    if !extra.is_empty() {
        let map = headers.get_or_insert_with(HashMap::new);
        for line in &extra {
            insert_combined_header(map, "Set-Cookie".into(), line.clone());
        }
        set_cookies.extend(extra);
    }
    Ok((status, headers, set_cookies))
}

struct PoppedFetch {
    pending: BidiPendingFetch,
    jar: Option<Arc<diting::diting_net::CookieJar>>,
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
                ic.phases.iter().any(|p| p == "responseStarted")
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
        let sess = guard.sessions.get(sid).ok_or_else(no_sess)?;
        if let Some(ref ctxs) = contexts
            && let Some(bad) = ctxs.iter().find(|c| !sess.contexts.contains_key(*c))
        {
            return Err(BidiError::no_such_frame(format!("unknown context: {bad}")));
        }
        if sess.intercepts.len() >= MAX_INTERCEPTS_PER_SESSION {
            return Err(BidiError::unknown_error("maximum intercepts reached"));
        }
        let id = guard.alloc_intercept_id();
        let ic = BidiNetworkIntercept {
            id: id.clone(),
            phases,
            contexts: contexts.clone(),
            url_patterns,
        };
        guard
            .sessions
            .get_mut(sid)
            .expect("checked")
            .intercepts
            .insert(id.clone(), ic);
        id
    };
    super::push::ensure_fetch_armed(hub, sid, contexts.as_deref()).await;
    Ok(json!({ "intercept": id }))
}

pub(crate) async fn handle_remove_intercept(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let id = req_str(params, "intercept", true)?;
    {
        let mut guard = hub.lock().await;
        let sess = guard.sessions.get_mut(sid).ok_or_else(no_sess)?;
        if sess.intercepts.remove(id).is_none() {
            return Err(BidiError::no_such_intercept(format!(
                "unknown intercept: {id}"
            )));
        }
    }
    super::push::disarm_fetch_if_unused(hub, sid).await;
    Ok(json!({}))
}

pub(crate) async fn handle_continue_request(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let req_id = req_str(params, "request", true)?;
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
    if let Some(pairs) = cookies {
        let orig = &popped.pending.request.headers;
        let map = headers.get_or_insert_with(|| {
            orig.iter()
                .filter(|(k, _)| {
                    !k.get(..9)
                        .is_some_and(|p| p.eq_ignore_ascii_case("__diting_"))
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        if pairs.is_empty() {
            map.retain(|k, _| !k.eq_ignore_ascii_case("cookie"));
        } else {
            let line: Vec<String> = pairs.into_iter().map(|(n, v)| format!("{n}={v}")).collect();
            insert_combined_header(map, "Cookie".into(), line.join("; "));
        }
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
    let req_id = req_str(params, "request", true)?;
    let (status, mut headers, set_cookies) = parse_response_parts(params)?;
    let creds = match params.get("credentials").filter(|v| !v.is_null()) {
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
    if popped.pending.phase == "authRequired"
        && let Some((u, p)) = creds
    {
        return popped.finish(Res::Auth {
            username: Some(u),
            password: Some(p),
            cancel: false,
        });
    }
    popped.apply_cookies(&set_cookies);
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
    let req_id = req_str(params, "request", true)?;
    let (status, headers, set_cookies) = parse_response_parts(params)?;
    let body = opt_body(params)?.unwrap_or_default();
    let popped = pop_pending_fetch(hub, sid, req_id, None, None).await?;
    popped.apply_cookies(&set_cookies);
    let (status, headers) = (status.unwrap_or(200), headers.unwrap_or_default());
    popped.finish(Res::Fulfill {
        status,
        headers,
        body,
    })
}

pub(crate) async fn handle_fail_request(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let popped = pop_pending_fetch(hub, sid, req_str(params, "request", true)?, None, None).await?;
    popped.finish(Res::Fail {
        reason: "BlockedByClient".into(),
    })
}

pub(crate) async fn handle_continue_with_auth(hub: &BidiHub, sid: &str, params: &Value) -> BidiRes {
    let (req_id, action) = (
        req_str(params, "request", true)?,
        req_str(params, "action", true)?,
    );
    let res = match action {
        "continue" => {
            let cv = params
                .get("credentials")
                .ok_or_else(|| inv("missing 'credentials'"))?;
            let (u, p) = parse_password_credentials(cv)?;
            Res::Auth {
                username: Some(u),
                password: Some(p),
                cancel: false,
            }
        }
        "cancel" | "default" => {
            if params.get("credentials").is_some_and(|v| !v.is_null()) {
                return Err(inv("'credentials' only valid for 'continue'"));
            }
            Res::Auth {
                username: None,
                password: None,
                cancel: action == "cancel",
            }
        }
        _ => return Err(inv("invalid continueWithAuth action")),
    };
    pop_pending_fetch(hub, sid, req_id, Some(&["authRequired"]), None)
        .await?
        .finish(res)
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
                let slot = sess
                    .contexts
                    .get(cid)
                    .ok_or_else(|| BidiError::no_such_frame(format!("unknown context: {cid}")))?;
                if seen.insert(cid.as_str()) {
                    out.push(slot.engine_session.clone());
                }
            }
            out
        } else {
            sess.cache_behavior_global = behavior.to_string();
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
        assert_eq!(handle_add_intercept(&hub, "s1", &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "string", "pattern": "not-a-url"}]})).await.unwrap_err().error, "invalid argument");
        assert_eq!(handle_add_intercept(&hub, "s1", &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "port": "abc"}]})).await.unwrap_err().error, "invalid argument");
        assert_eq!(handle_add_intercept(&hub, "s1", &json!({"phases": ["beforeRequestSent"], "urlPatterns": [{"type": "pattern", "hostname": "bad/host"}]})).await.unwrap_err().error, "invalid argument");

        let added = handle_add_intercept(
            &hub,
            "s1",
            &json!({
                "phases": ["beforeRequestSent", "responseStarted"],
                "contexts": ["c1"],
                "urlPatterns": [
                    {"type": "string", "pattern": "https://example.com/*"},
                    {"type": "pattern", "protocol": "https", "hostname": "example.com", "port": "443"}
                ]
            }),
        )
        .await
        .unwrap();
        let ic_id = added["intercept"].as_str().unwrap().to_string();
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
            handle_continue_request(&hub, "s1", &json!({"request": "r1", "headers": [{"name": "X-A", "value": {"type": "string", "value": "bad\r\n"}}]}))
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
                    Some("resp_ck=v1; Path=/")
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
            handle_continue_with_auth(&hub, "s1", &json!({"request": "r5", "action": "continue"}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        handle_continue_with_auth(
            &hub,
            "s1",
            &json!({"request": "r5", "action": "continue", "credentials": {"type": "password", "username": "u", "password": "p"}}),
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
            handle_fail_request(&hub, "s1", &json!({"request": "missing"}))
                .await
                .unwrap_err()
                .error,
            "no such request"
        );
    }

    #[tokio::test]
    async fn set_cache_behavior_validation() {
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
    }
}
