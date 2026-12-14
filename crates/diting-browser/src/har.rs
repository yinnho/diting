//! HAR 1.2 export and media-link sniffing over a Page's recorded network
//! events.
//!
//! The consumer shaping this module is the playback-link workflow: an agent
//! drives a session, the site's player boots and issues its runtime requests
//! (manifest/API/segment fetches), and those requests land in
//! `Page::network_events`. Media links are extracted from that request log —
//! URLs that only appear in page HTML are frequently decoys, so the network
//! log is the source of truth for "what can actually be played".

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use diting::diting_browser::page::{NetworkEvent, StoredResponseBody};

/// ISO 8601 UTC timestamp (HAR `startedDateTime` shape) from unix seconds.
/// Civil-from-days is Howard Hinnant's algorithm; avoids a chrono dependency
/// for one format call per entry.
pub fn iso8601(unix_secs: f64) -> String {
    if !unix_secs.is_finite() {
        return "1970-01-01T00:00:00.000Z".to_string();
    }
    let secs = unix_secs.floor() as i64;
    let millis = (((unix_secs - secs as f64) * 1000.0).round() as i64).clamp(0, 999);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year,
        month,
        day,
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60,
        millis
    )
}

/// Days-since-epoch -> (year, month, day). Hinnant 2013.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// `(path suffix, kind)` table, checked against the lowercased URL with any
/// query/fragment stripped. Order is irrelevant — suffixes are distinct.
const MEDIA_SUFFIXES: &[(&str, &str)] = &[
    (".m3u8", "hls"),
    (".mpd", "dash"),
    (".flv", "flv"),
    (".mp4", "mp4"),
    (".m4v", "mp4"),
    (".ts", "ts"),
    (".m4s", "segment"),
    (".webm", "webm"),
    (".mp3", "mp3"),
    (".m4a", "m4a"),
    (".aac", "aac"),
];

/// `(content-type substring, kind)` fallback for extension-less player URLs.
const MEDIA_MIMES: &[(&str, &str)] = &[
    ("mpegurl", "hls"),
    ("dash+xml", "dash"),
    ("video/mp2t", "ts"),
    ("video/", "video"),
    ("audio/", "audio"),
];

/// Classify a request as a media/streaming resource: URL path suffix first
/// (players request manifests with expiry query strings), then the response
/// Content-Type. Returns the short kind tag, or None for non-media traffic.
pub fn media_kind(url: &str, mime: Option<&str>) -> Option<&'static str> {
    let bare = url.split(['?', '#']).next().unwrap_or(url);
    let bare = bare.to_ascii_lowercase();
    if let Some((_, kind)) = MEDIA_SUFFIXES.iter().find(|(s, _)| bare.ends_with(s)) {
        return Some(kind);
    }
    let mime = mime.unwrap_or("").to_ascii_lowercase();
    MEDIA_MIMES
        .iter()
        .find(|(m, _)| mime.contains(m))
        .map(|(_, kind)| *kind)
}

/// Anti-bot challenge endpoints the engine can recognize by URL shape.
/// These answer 200 with a challenge page, so status alone reads as success
/// — exactly the shape that left an mtop promise pending with no signal
/// (the tmall report: the API redirect into `_____tmd_____/punish` looked
/// like a normal response row). Returns the short challenge tag.
pub fn challenge_kind(url: &str) -> Option<String> {
    // Ali TMD / punish hosts — shared table in risk_markers (query stripped
    // for the path needle; see ali_url_challenge_kind).
    crate::risk_markers::ali_url_challenge_kind(url)
}

/// Risk control that answers 200 with an ordinary-looking JSON body. The
/// taobao x5 wall fronts MTop requests this way: the URL stays the plain
/// API endpoint, only the `ret` array / `x5secdata` field says the
/// response is a challenge. Shared markers: [`crate::risk_markers`].
pub fn body_challenge(body: &str) -> Option<String> {
    crate::risk_markers::ali_body_challenge_kind(body)
}

/// Every anti-bot challenge the session's traffic hit, as structured rows —
/// the one-call answer to "did we get punished". URL-shaped walls come via
/// [`challenge_kind`]; body-shaped ones (200-status MTop JSON) via
/// [`body_challenge`] on retained XHR/fetch bodies. Rows carry `via` so an
/// agent can tell a wall it navigated into from one an API call swallowed.
pub fn challenge_rows(
    events: &[NetworkEvent],
    body_of: &dyn Fn(&str) -> Option<StoredResponseBody>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for e in events {
        if let Some(kind) = challenge_kind(&e.url) {
            out.push(json!({
                "url": strip_url_userinfo(&e.url),
                "method": e.method,
                "status": e.status,
                "kind": kind,
                "via": "url",
            }));
            continue;
        }
        // Body-shaped: only script-initiated responses that actually landed
        // can carry the MTop risk-control JSON.
        if e.resource_type != "XHR" && e.resource_type != "Fetch" {
            continue;
        }
        if e.status == 0 || e.error.is_some() {
            continue;
        }
        let Some(body) = body_of(&e.request_id) else {
            continue;
        };
        if body.base64_encoded {
            continue;
        }
        if let Some(kind) = body_challenge(&body.body) {
            out.push(json!({
                "url": strip_url_userinfo(&e.url),
                "method": e.method,
                "status": e.status,
                "kind": kind,
                "via": "body",
            }));
        }
    }
    out
}

/// Compact one-line-per-request view for agents: method/url/status/type/size.
/// `status: 0` rows carry the reason they never produced a servable response
/// (SSRF block, CORS refusal, transport failure) in `error`. With
/// `include_headers` the row also carries the request's outbound header set
/// (#97) — page-JS customs like `x-s`/`x-s-common` ride here; off by default
/// because headers can hold tokens the caller did not ask to see.
fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie")
        || name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
}

fn redacted_headers_map(headers: &HashMap<String, String>) -> HashMap<String, String> {
    headers
        .iter()
        .filter(|(k, _)| !is_sensitive_header(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn strip_url_userinfo(raw: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw) else {
        return raw.to_string();
    };
    if parsed.username().is_empty() && parsed.password().is_none() {
        return raw.to_string();
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.to_string()
}

pub fn compact_events(events: &[NetworkEvent], include_headers: bool) -> Vec<Value> {
    events
        .iter()
        .map(|e| {
            let safe_url = strip_url_userinfo(&e.url);
            let mut row = json!({
                "method": e.method,
                "url": safe_url,
                "status": e.status,
                "type": e.resource_type,
                "size": e.body_size,
                // Navigation generation (#101): rows whose `nav` is below
                // the payload's top-level `nav` belong to earlier attempts
                // (e.g. a timed-out navigation whose log was not reset yet).
                "nav": e.nav,
            });
            if include_headers {
                row["headers"] = json!(redacted_headers_map(&e.headers));
            }
            if let Some(error) = &e.error {
                row["error"] = json!(error);
            }
            // #203 redirect observability: `url` is the REQUESTED address
            // on every row; a request that wandered says where it landed
            // and which hops (with the 3xx that sent it) it took. Leaned
            // on — straight-through rows keep their old shape untouched.
            if !e.final_url.is_empty() && e.final_url != e.url {
                row["final_url"] = json!(strip_url_userinfo(&e.final_url));
            }
            if !e.redirects.is_empty() {
                row["redirects"] = json!(e
                    .redirects
                    .iter()
                    .map(|h| json!({ "url": strip_url_userinfo(&h.url), "status": h.status }))
                    .collect::<Vec<_>>());
            }
            if let Some(kind) = challenge_kind(&e.url) {
                row["challenge"] = json!(kind);
            }
            row
        })
        .collect()
}

/// XHR/fetch rows with their retained response bodies — the page's own API
/// face (Scrapling's `capture_xhr` insight: the background API a page calls
/// is the clean structured read, an order of magnitude cheaper than chewing
/// the rendered DOM). `url_substrings` filters (`[]` = every XHR/fetch);
/// `body_of` is the page's retained-body lookup. Text-stored bodies only —
/// the DevTools retention policy keeps replacement-free text as strings,
/// and base64 rows are binary assets an agent can't read as JSON anyway.
/// Capped: bodies are big, and 20 is more APIs than any one page has.
/// With `include_headers` each row carries the request's outbound header
/// set (#97) — the surface exists to read what the page's JS put on its
/// API calls, and the signed/custom headers are half of that story.
pub fn xhr_bodies(
    events: &[NetworkEvent],
    url_substrings: &[String],
    body_max_chars: usize,
    include_headers: bool,
    body_of: &dyn Fn(&str) -> Option<StoredResponseBody>,
) -> Vec<Value> {
    const MAX_ENTRIES: usize = 20;
    let mut out = Vec::new();
    for e in events {
        if out.len() >= MAX_ENTRIES {
            tracing::warn!(
                "xhr_bodies: more than {MAX_ENTRIES} matching requests, dropping the tail"
            );
            break;
        }
        if e.resource_type != "XHR" && e.resource_type != "Fetch" {
            continue;
        }
        if e.status == 0 || e.error.is_some() {
            continue;
        }
        // #203: the filter matches the REQUESTED url, where the request
        // landed, and every hop in between — the merchant's `submit.htm`
        // lookup must find a row whose submit bounced to error.example.com.
        if !url_substrings.is_empty()
            && !url_substrings.iter().any(|s| {
                e.url.contains(s.as_str())
                    || e.final_url.contains(s.as_str())
                    || e.redirects.iter().any(|h| h.url.contains(s.as_str()))
            })
        {
            continue;
        }
        let Some(body) = body_of(&e.request_id) else {
            continue;
        };
        if body.base64_encoded {
            continue;
        }
        let mime = e
            .response_headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        const HARD_MAX_XHR_BODY_CHARS: usize = 2 * 1024 * 1024;
        let effective_cap = if body_max_chars == 0 {
            HARD_MAX_XHR_BODY_CHARS
        } else {
            body_max_chars.min(HARD_MAX_XHR_BODY_CHARS)
        };
        let (body_text, body_truncated) = if body.body.chars().count() > effective_cap {
            (
                body.body.chars().take(effective_cap).collect::<String>(),
                true,
            )
        } else {
            (body.body.clone(), false)
        };
        let mut row = json!({
            "url": strip_url_userinfo(&e.url),
            "method": e.method,
            "status": e.status,
            "mime": mime,
            "body": body_text,
            "body_truncated": body_truncated,
            // Navigation generation (#101) — same attribution contract as
            // the compact rows.
            "nav": e.nav,
        });
        if include_headers {
            row["request_headers"] = json!(redacted_headers_map(&e.headers));
        }
        // Risk-control JSON answers 200 like any other API row — the tag is
        // the only thing separating it from a successful response.
        if let Some(kind) = body_challenge(&body.body) {
            row["challenge"] = json!(kind);
        }
        out.push(row);
    }
    out
}

/// Media requests only, with the classification tag and response MIME. This
/// is the playback-link sniffer surface: every entry is a request the page
/// actually issued, not a URL scraped out of markup.
pub fn media_entries(events: &[NetworkEvent]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|e| {
            let mime = e.response_headers.get("content-type").map(|s| s.as_str());
            media_kind(&e.url, mime).map(|kind| {
                json!({
                    "url": strip_url_userinfo(&e.url),
                    "kind": kind,
                    "status": e.status,
                    "mime": mime.unwrap_or(""),
                    "type": e.resource_type,
                    "via": "network",
                })
            })
        })
        .collect()
}

/// Playback URLs hidden inside retained XHR/fetch response bodies. Players
/// receive signed media links from JSON APIs (bilibili `playurl` durl/dash
/// being the canonical case) and the engine has no media pipeline, so those
/// links never appear as network entries — without this pass they would be
/// invisible to the filter=media sniffer even though the page holds them.
pub fn media_from_bodies(
    events: &[NetworkEvent],
    body_of: &dyn Fn(&str) -> Option<StoredResponseBody>,
) -> Vec<Value> {
    const MAX_SCAN: usize = 4 * 1024 * 1024;
    const MAX_BODY_MEDIA_ENTRIES: usize = 512;
    let mut seen: std::collections::HashSet<String> =
        events.iter().map(|e| strip_url_userinfo(&e.url)).collect();
    let mut out = Vec::new();
    for e in events {
        if out.len() >= MAX_BODY_MEDIA_ENTRIES {
            break;
        }
        if e.resource_type != "XHR" && e.resource_type != "Fetch" {
            continue;
        }
        let Some(body) = body_of(&e.request_id) else {
            continue;
        };
        // JSON media manifests are plain text; base64 bodies are binary
        // assets where URL extraction would only produce noise.
        if body.base64_encoded || body.body.len() > MAX_SCAN {
            continue;
        }
        for url in extract_media_urls(&body.body) {
            if out.len() >= MAX_BODY_MEDIA_ENTRIES {
                break;
            }
            let safe_url = strip_url_userinfo(&url);
            if seen.insert(safe_url.clone()) {
                if let Some(kind) = media_kind(&safe_url, None) {
                    out.push(json!({
                        "url": safe_url,
                        "kind": kind,
                        "status": e.status,
                        "mime": "",
                        "type": e.resource_type,
                        "via": "body",
                    }));
                }
            }
        }
    }
    out
}

/// Pull `http(s)://` URLs whose path carries a media suffix out of a text
/// body. JSON escapes must be flattened first (`&` → `&`, `\/` → `/`)
/// or signed query strings get truncated mid-escape.
fn extract_media_urls(text: &str) -> Vec<String> {
    const DELIMS: &[char] = &[
        '"', '\'', ' ', '\\', '<', '>', '(', ')', '[', ']', '{', '}', '\n', '\r', '\t',
    ];
    const MAX_MEDIA_URLS: usize = 256;
    const MAX_MEDIA_URL_BYTES: usize = 8192;
    let flat = text.replace("\\u0026", "&").replace("\\/", "/");
    let mut out = Vec::new();
    let mut rest = flat.as_str();
    while let Some(pos) = rest.find("http") {
        if out.len() >= MAX_MEDIA_URLS {
            break;
        }
        rest = &rest[pos..];
        let advance = if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(DELIMS).unwrap_or(rest.len());
            if end > 12 && end <= MAX_MEDIA_URL_BYTES {
                let mut url = rest[..end].to_string();
                while url.ends_with(['.', ',', ';', ':', '!', '?', '"', '\'']) {
                    url.pop();
                }
                if url.len() > 12 {
                    out.push(url);
                }
            }
            end.max(4)
        } else {
            4
        };
        rest = &rest[advance.min(rest.len())..];
    }
    out
}

/// Canonical status text for the phrases HAR consumers expect. Unknown codes
/// emit the empty string (legal per spec).
fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        412 => "Precondition Failed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

fn header_pairs(headers: &HashMap<String, String>) -> Vec<Value> {
    headers
        .iter()
        .filter(|(name, _)| !is_sensitive_header(name))
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect()
}

/// Full HAR 1.2 log (`application/json` body for `GET /session/:id/har`).
/// `body_of` resolves retained response bodies by request id; requests whose
/// body was not retained (over the entry/byte limits) simply omit `text`.
/// Phases we do not measure are `-1` per the HAR "not available" convention.
pub fn har_log(
    page_title: &str,
    events: &[NetworkEvent],
    body_of: &dyn Fn(&str) -> Option<StoredResponseBody>,
) -> Value {
    const MAX_HAR_ENTRIES: usize = 2_000;
    const MAX_HAR_TOTAL_BODY_BYTES: usize = 16 * 1024 * 1024;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let started = events
        .first()
        .map(|e| iso8601(e.timestamp))
        .unwrap_or_else(|| iso8601(now));

    let mut total_body_bytes: usize = 0;
    let entries: Vec<Value> = events
        .iter()
        .take(MAX_HAR_ENTRIES)
        .map(|e| {
            let safe_url = strip_url_userinfo(&e.url);
            let mime = e
                .response_headers
                .get("content-type")
                .map(|s| s.as_str())
                .unwrap_or("");
            let mut content = Map::new();
            content.insert("size".into(), json!(e.body_size));
            content.insert("mimeType".into(), json!(mime));
            if let Some(body) = body_of(&e.request_id) {
                if total_body_bytes.saturating_add(body.body.len()) <= MAX_HAR_TOTAL_BODY_BYTES {
                    total_body_bytes = total_body_bytes.saturating_add(body.body.len());
                    content.insert("text".into(), json!(body.body));
                    if body.base64_encoded {
                        content.insert("encoding".into(), json!("base64"));
                    }
                }
            }
            let redirect_url = e
                .response_headers
                .get("location")
                .map(|s| strip_url_userinfo(s))
                .unwrap_or_default();
            let mut entry = json!({
                // #229: request start when the row knows it (script rows —
                // `timestamp` is response completion there), else the row's
                // own stamp (nav/subresource rows stamp early in their
                // lifecycle already). Chrome semantics: startedDateTime =
                // request start, time = total duration in ms.
                "startedDateTime": iso8601(e.started.unwrap_or(e.timestamp)),
                "time": e
                    .started
                    .map(|s| (e.timestamp - s).max(0.0) * 1000.0)
                    .unwrap_or(-1.0),
                "_resourceType": e.resource_type,
                "request": {
                    "method": e.method,
                    "url": safe_url,
                    "httpVersion": "unknown",
                    "headers": header_pairs(&e.headers),
                    "queryString": query_pairs(&safe_url),
                    "cookies": [],
                    "headersSize": -1,
                    "bodySize": 0,
                },
                "response": {
                    "status": e.status,
                    "statusText": status_text(e.status),
                    "httpVersion": "unknown",
                    "headers": header_pairs(&e.response_headers),
                    "cookies": [],
                    "content": Value::Object(content),
                    "redirectURL": redirect_url,
                    "headersSize": -1,
                    "bodySize": e.body_size,
                },
                "cache": {},
                "timings": { "send": -1.0, "wait": -1.0, "receive": -1.0 },
            });
            // #203: a followed redirect's entry answers 200 with no Location
            // header (the recorded response is the landing), so the wander is
            // invisible in spec fields alone. Custom `_`-prefixed fields are
            // the HAR-sanctioned extension point.
            if !e.redirects.is_empty() {
                entry["_redirects"] = json!(e
                    .redirects
                    .iter()
                    .map(|h| json!({ "url": strip_url_userinfo(&h.url), "status": h.status }))
                    .collect::<Vec<_>>());
                if !e.final_url.is_empty() && e.final_url != e.url {
                    entry["_finalUrl"] = json!(strip_url_userinfo(&e.final_url));
                }
            }
            entry
        })
        .collect();

    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "diting", "version": env!("CARGO_PKG_VERSION") },
            "pages": [{
                "startedDateTime": started,
                "id": "page_1",
                "title": page_title,
                "pageTimings": { "onContentLoad": -1.0, "onLoad": -1.0 },
            }],
            "entries": entries,
        }
    })
}

/// `?a=b&c=d` from a URL, in order — the HAR `queryString` array.
fn query_pairs(url: &str) -> Vec<Value> {
    let Some(query) = url::Url::parse(url)
        .ok()
        .and_then(|u| u.query().map(String::from))
    else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) => json!({ "name": name, "value": value }),
            None => json!({ "name": pair, "value": "" }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(url: &str, resource_type: &str, status: u16, ts: f64) -> NetworkEvent {
        NetworkEvent {
            seq: 0,
            request_id: format!("p.{}", ts as u32),
            url: url.to_string(),
            method: "GET".to_string(),
            resource_type: resource_type.to_string(),
            nav: 0,
            status,
            headers: HashMap::new(),
            response_headers: std::sync::Arc::new(HashMap::new()),
            body_size: 0,
            timestamp: ts,
            error: None,
            failure: None,
            final_url: String::new(),
            redirects: Vec::new(),
            started: None,
            from_cache: false,
            post_data: None,
        }
    }

    #[test]
    fn compact_rows_keep_requested_url_and_carry_the_wander() {
        // #203: a submit that bounced to error.example.com used to read as
        // "never issued" because the failure row carried only the final
        // target. Now `url` is the requested address everywhere, and the
        // landing + hops follow it.
        let mut bounced = event("https://seller.example.com/publish.htm", "Fetch", 0, 1.0);
        bounced.error = Some("CORS error: cross-origin redirect refused".into());
        bounced.final_url = "https://error.example.com/error.aspx".to_string();
        bounced.redirects = vec![diting::diting_net::RedirectHop {
            url: "https://error.example.com/error.aspx".to_string(),
            status: 302,
            headers: Default::default(),
            ..Default::default()
        }];
        let rows = compact_events(
            &[
                bounced.clone(),
                event("https://api.example/items", "Fetch", 200, 2.0),
            ],
            false,
        );
        assert_eq!(rows[0]["url"], "https://seller.example.com/publish.htm");
        assert_eq!(rows[0]["final_url"], "https://error.example.com/error.aspx");
        assert_eq!(rows[0]["redirects"][0]["status"], 302);
        assert_eq!(
            rows[0]["redirects"][0]["url"],
            "https://error.example.com/error.aspx"
        );
        // Straight-through rows keep their old shape: no empty redirect
        // fields leaking into every row.
        assert!(rows[1].get("final_url").is_none());
        assert!(rows[1].get("redirects").is_none());

        // A landed-but-wandered XHR body is findable by the landing URL, and
        // a direct one by the requested URL — whichever substring the agent
        // thought to grep for (#203's `url_contains=submit.htm` case).
        let mut api = event("https://api.example/items", "Fetch", 200, 3.0);
        api.final_url = "https://cdn.example/items".to_string();
        let api_rid = api.request_id.clone();
        let body_of = move |rid: &str| {
            (rid == api_rid).then(|| StoredResponseBody {
                body: "{}".into(),
                base64_encoded: false,
            })
        };
        let landed = xhr_bodies(
            &[api.clone()],
            &["cdn.example".to_string()],
            0,
            false,
            &body_of,
        );
        assert_eq!(landed.len(), 1, "landing URL matches: {landed:?}");
        let asked = xhr_bodies(
            &[api.clone()],
            &["api.example/items".to_string()],
            0,
            false,
            &body_of,
        );
        assert_eq!(asked.len(), 1, "requested URL still matches: {asked:?}");
        let missed = xhr_bodies(&[api], &["nowhere.example".to_string()], 0, false, &body_of);
        assert!(missed.is_empty(), "unrelated needles still filter out");
    }

    #[test]
    fn har_entries_expose_redirect_trail_as_custom_fields() {
        let mut walked = event("https://shop.example/submit.htm", "Fetch", 200, 1.0);
        walked.final_url = "https://error.example.com/error.aspx".to_string();
        walked.redirects = vec![diting::diting_net::RedirectHop {
            url: "https://error.example.com/error.aspx".to_string(),
            status: 302,
            headers: Default::default(),
            ..Default::default()
        }];
        let log = har_log(
            "t",
            &[walked, event("https://e.example/x", "Fetch", 200, 2.0)],
            &|_| None,
        );
        let entries = &log["log"]["entries"];
        // The landing entry answers 200 with no Location — the trail rides
        // the _-prefixed fields instead.
        assert_eq!(entries[0]["response"]["redirectURL"], "");
        assert_eq!(
            entries[0]["_finalUrl"],
            "https://error.example.com/error.aspx"
        );
        assert_eq!(entries[0]["_redirects"][0]["status"], 302);
        assert!(entries[1].get("_redirects").is_none());
    }

    #[test]
    fn iso8601_formats_epoch_and_2026() {
        assert_eq!(iso8601(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_788_307_200.0), "2026-09-02T00:00:00.000Z");
        assert_eq!(iso8601(1_788_307_200.5), "2026-09-02T00:00:00.500Z");
        assert_eq!(iso8601(-1.0), "1969-12-31T23:59:59.000Z");
    }

    #[test]
    fn media_kind_reads_suffix_then_mime() {
        assert_eq!(
            media_kind(
                "https://cdn.example/live/index.m3u8?expires=99",
                Some("application/octet-stream")
            ),
            Some("hls")
        );
        assert_eq!(media_kind("https://cdn.example/v/f.mp4", None), Some("mp4"));
        // Extension-less player URL classified by Content-Type.
        assert_eq!(
            media_kind(
                "https://cdn.example/manifest",
                Some("application/vnd.apple.mpegurl")
            ),
            Some("hls")
        );
        assert_eq!(
            media_kind("https://cdn.example/api/resolve", Some("application/json")),
            None
        );
        assert_eq!(media_kind("https://cdn.example/app.js", None), None);
        // A .ts page route is only media when the path really ends in .ts.
        assert_eq!(media_kind("https://cdn.example/ts", None), None);
    }

    #[test]
    fn compact_events_carries_failure_reason_on_status_zero_rows() {
        let mut failed = event("https://h5api.example.com/rest", "Fetch", 0, 1.0);
        failed.error = Some(
            "CORS error: Origin 'https://shop.example' not in Access-Control-Allow-Origin ''"
                .into(),
        );
        let ok = event("https://shop.example/", "Document", 200, 2.0);
        let rows = compact_events(&[failed, ok], false);
        assert!(
            rows[0].get("error").is_some(),
            "status-0 row must carry its reason"
        );
        assert!(
            rows[1].get("error").is_none(),
            "successful rows stay lean — no null error field"
        );
        assert!(
            rows.iter().all(|r| r.get("headers").is_none()),
            "default rows carry no header set — shape unchanged (#97 opt-in)"
        );
    }

    #[test]
    fn compact_events_optin_carries_request_headers() {
        // #97: include_headers=true puts the request's outbound set on the
        // row — the surface that reads what the page's JS actually sent.
        let mut ev = event(
            "https://edith.example.com/api/sns/web/v1/feed",
            "Fetch",
            200,
            1.0,
        );
        ev.headers.insert("x-s".to_string(), "0a1b2c".to_string());
        ev.headers
            .insert("x-s-common".to_string(), "si=abc".to_string());
        let rows = compact_events(&[ev], true);
        let hdrs = rows[0]
            .get("headers")
            .and_then(|h| h.as_object())
            .expect("row carries the request header set");
        assert_eq!(hdrs.get("x-s").and_then(|v| v.as_str()), Some("0a1b2c"));
        assert_eq!(
            hdrs.get("x-s-common").and_then(|v| v.as_str()),
            Some("si=abc")
        );
    }

    #[test]
    fn compact_events_marks_challenge_rows() {
        // Demo table drives the wall shapes (the shipped table is empty —
        // asset separation); the wall URL answers 200, so status alone
        // reads as success and the row needs the explicit challenge tag.
        crate::risk_markers::set_for_tests(crate::risk_markers::demo_table());
        let mut punished = event(
            "https://api.example.net/x/1.0/item.fetch/1.0//demo/punish",
            "Fetch",
            200,
            1.0,
        );
        punished.error = None;
        let api = event(
            "https://api.example.net/x/1.0/item.fetch/1.0/",
            "Fetch",
            200,
            2.0,
        );
        let rows = compact_events(&[punished, api], false);
        assert_eq!(rows[0].get("challenge"), Some(&json!("demo-wall")));
        assert!(
            rows[1].get("challenge").is_none(),
            "ordinary rows carry no challenge field"
        );
        // Path-shaped, not substring-anywhere: a query param mentioning the
        // marker must not trip it.
        assert_eq!(
            challenge_kind("https://shop.example/search?q=/demo/punish"),
            None
        );
        // The dedicated wall host is the slider's home — a redirect landing
        // there is the wall regardless of path.
        assert_eq!(
            challenge_kind("https://wall.example.net/auth?secmark=abc"),
            Some("demo-wall".to_string())
        );
        assert_eq!(
            challenge_kind("https://WALL.EXAMPLE.NET/captcha/index.html"),
            Some("demo-wall".to_string())
        );
    }

    #[test]
    fn body_challenge_reads_risk_control_json() {
        // The swallowed-wall shape: the endpoint answers 200, the URL stays
        // the plain API path, only the body markers say walled.
        crate::risk_markers::set_for_tests(crate::risk_markers::demo_table());
        let mtop = r#"{"api":"item.fetch","ret":["DEMO_WALL_HIT","walledata::validate failed"],"data":{"url":"https://api.example.net/x/1.0/?/demo/punish%3Faction%3Dcaptcha"}}"#;
        assert_eq!(body_challenge(mtop), Some("demo-wall".to_string()));
        assert_eq!(
            body_challenge(r#"{"data":{"walledata":"zzz"}}"#),
            Some("demo-wall".to_string())
        );
        // Ordinary success JSON never trips.
        assert_eq!(body_challenge(r#"{"api":"item.get","data":{}}"#), None);
        assert_eq!(body_challenge(""), None);
    }

    #[test]
    fn challenge_rows_see_url_and_body_walls() {
        crate::risk_markers::set_for_tests(crate::risk_markers::demo_table());
        // URL-shaped: the redirect that landed on the wall path.
        let landed = event(
            "https://api.example.net/x/1.0/item.fetch/1.0//demo/punish",
            "Fetch",
            200,
            1.0,
        );
        // Body-shaped: plain API URL, 200, risk-control JSON retained.
        let swallowed = event(
            "https://api.example.net/x/1.0/item.fetch/1.0/",
            "Fetch",
            200,
            2.0,
        );
        let clean = event(
            "https://api.example.net/x/1.0/recommend.feed/1.0/",
            "XHR",
            200,
            3.0,
        );
        let mut failed = event("https://api.example.net/x/1.0/y/", "Fetch", 0, 4.0);
        failed.error = Some("net::ERR_FAILED".into());
        let bodies = HashMap::from([
            (
                swallowed.request_id.clone(),
                StoredResponseBody {
                    body: r#"{"ret":["DEMO_WALL_HIT"]}"#.into(),
                    base64_encoded: false,
                },
            ),
            (
                clean.request_id.clone(),
                StoredResponseBody {
                    body: r#"{"data":{"items":[]}}"#.into(),
                    base64_encoded: false,
                },
            ),
        ]);

        let rows = challenge_rows(
            &[landed, swallowed.clone(), clean.clone(), failed],
            &|rid| bodies.get(rid).cloned(),
        );
        assert_eq!(rows.len(), 2, "punished URL + swallowed body: {rows:?}");
        assert_eq!(rows[0]["via"], "url");
        assert_eq!(rows[0]["kind"], "demo-wall");
        assert_eq!(rows[1]["via"], "body");
        assert_eq!(
            rows[1]["url"],
            "https://api.example.net/x/1.0/item.fetch/1.0/"
        );

        // The same body-level tag rides the xhr_bodies rows.
        let xhr = xhr_bodies(&[swallowed, clean], &[], 0, false, &|rid| {
            bodies.get(rid).cloned()
        });
        assert_eq!(xhr[0].get("challenge"), Some(&json!("demo-wall")));
        assert!(
            xhr[1].get("challenge").is_none(),
            "clean API row stays lean"
        );
    }

    #[test]
    fn xhr_bodies_keeps_script_initiated_text_responses_only() {
        let mut api = event("https://api.example/items?all=1", "Fetch", 200, 1.0);
        api.response_headers = std::sync::Arc::new(HashMap::from([(
            "content-type".to_string(),
            "application/json; charset=utf-8".to_string(),
        )]));
        let doc = event("https://shop.example/", "Document", 200, 2.0);
        let mut failed = event("https://api.example/broken", "XHR", 0, 3.0);
        failed.error = Some("net::ERR_FAILED".into());
        let bodies = HashMap::from([(
            api.request_id.clone(),
            StoredResponseBody {
                body: "{\"items\":[1,2,3]}".into(),
                base64_encoded: false,
            },
        )]);

        // Empty filter list = every script-initiated response; document rows,
        // failed requests and unretained bodies are dropped.
        let out = xhr_bodies(&[doc, api.clone(), failed], &[], 0, false, &|rid| {
            bodies.get(rid).cloned()
        });
        assert_eq!(out.len(), 1, "only the retained XHR body: {out:?}");
        assert_eq!(out[0]["url"], "https://api.example/items?all=1");
        assert_eq!(out[0]["status"], 200);
        assert_eq!(out[0]["mime"], "application/json; charset=utf-8");
        assert_eq!(out[0]["body"], "{\"items\":[1,2,3]}");
        assert_eq!(out[0]["body_truncated"], false);

        // Substring filter narrows; char cap truncates and flags. ("miss"
        // carries a longer body but is filtered out by URL.)
        let miss = event("https://api.example/other", "XHR", 200, 4.0);
        let long = StoredResponseBody {
            body: "abcdefghij".into(),
            base64_encoded: false,
        };
        let bodies2 = HashMap::from([
            (
                api.request_id.clone(),
                bodies.get(&api.request_id).unwrap().clone(),
            ),
            (miss.request_id.clone(), long),
        ]);
        let out = xhr_bodies(&[api, miss], &["/items".to_string()], 4, false, &|rid| {
            bodies2.get(rid).cloned()
        });
        assert_eq!(out.len(), 1, "filter keeps only /items: {out:?}");
        assert_eq!(out[0]["body"], "{\"it");
        assert_eq!(out[0]["body_truncated"], true);

        // Binary (base64-retained) bodies never join the agent-facing array.
        let mut bin = event("https://cdn.example/pic.png", "XHR", 200, 5.0);
        bin.request_id = "bin".into();
        let out = xhr_bodies(&[bin], &[], 0, false, &|rid| {
            (rid == "bin").then(|| StoredResponseBody {
                body: "iVBORw0KGgo=".into(),
                base64_encoded: true,
            })
        });
        assert!(out.is_empty(), "base64 bodies are skipped: {out:?}");
    }

    #[test]
    fn xhr_bodies_optin_carries_request_headers() {
        // #97: the capture_xhr face (server/mod.rs) always passes true — the
        // signed outbound headers are half the API-call story.
        let mut api = event(
            "https://edith.example.com/api/sns/web/v1/feed",
            "Fetch",
            200,
            1.0,
        );
        api.response_headers = std::sync::Arc::new(HashMap::from([(
            "content-type".to_string(),
            "application/json".to_string(),
        )]));
        api.headers.insert("x-s".to_string(), "0a1b2c".to_string());
        let bodies = HashMap::from([(
            api.request_id.clone(),
            StoredResponseBody {
                body: "{\"items\":[]}".into(),
                base64_encoded: false,
            },
        )]);
        let out = xhr_bodies(&[api], &[], 0, true, &|rid| bodies.get(rid).cloned());
        let hdrs = out[0]
            .get("request_headers")
            .and_then(|h| h.as_object())
            .expect("row carries the outbound header set");
        assert_eq!(hdrs.get("x-s").and_then(|v| v.as_str()), Some("0a1b2c"));
    }

    #[test]
    fn media_from_bodies_extracts_playback_links_from_playurl_json() {
        // bilibili-style playurl payload: signed durl URLs, & escapes,
        // a page event plus an unrelated XHR that must contribute nothing.
        let events = vec![
            event(
                "https://e.example/video/BV1GJ411x7h7/",
                "Document",
                200,
                1.0,
            ),
            event(
                "https://api.example/x/player/wbi/playurl?avid=1",
                "Fetch",
                200,
                2.0,
            ),
            event("https://api.example/x/web-interface/nav", "Fetch", 200, 3.0),
        ];
        let bodies: HashMap<String, StoredResponseBody> = HashMap::from([
            (
                events[1].request_id.clone(),
                StoredResponseBody {
                    body: "{\"code\":0,\"data\":{\"durl\":[{\"url\":\"https://cdn.example/upgcxcode/99/91/137649199/137649199_da2-1-16.mp4?e=abc\\u0026oi=9\",\"backup_url\":[\"https://upos.example/backup/137649199.mp4?e=z\\u0026oi=1\"]}],\"dash\":{\"video\":[{\"baseUrl\":\"https://v.example/dash/137649199.m4s\"}]}}}".into(),
                    base64_encoded: false,
                },
            ),
            (
                events[2].request_id.clone(),
                StoredResponseBody {
                    body: "{\"code\":0,\"data\":{\"isLogin\":false}}".into(),
                    base64_encoded: false,
                },
            ),
        ]);
        let body_of = |rid: &str| bodies.get(rid).cloned();
        let media = media_from_bodies(&events, &body_of);
        let urls: Vec<&str> = media.iter().map(|m| m["url"].as_str().unwrap()).collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example/upgcxcode/99/91/137649199/137649199_da2-1-16.mp4?e=abc&oi=9",
                "https://upos.example/backup/137649199.mp4?e=z&oi=1",
                "https://v.example/dash/137649199.m4s",
            ]
        );
        assert_eq!(media[0]["via"], "body");
        assert_eq!(media[0]["kind"], "mp4");
        // No bodies retained -> nothing extracted, no panic.
        let empty = media_from_bodies(&events, &|_| None);
        assert!(empty.is_empty());
    }

    #[test]
    fn media_entries_carry_kind_status_and_mime() {
        let mut events = vec![
            event("https://e.example/page", "Document", 200, 1.0),
            event(
                "https://e.example/video/master.m3u8?tk=1",
                "Fetch",
                200,
                2.0,
            ),
        ];
        let headers = HashMap::from([(
            "content-type".to_string(),
            "application/vnd.apple.mpegurl".to_string(),
        )]);
        events[1].response_headers = std::sync::Arc::new(headers);
        let media = media_entries(&events);
        assert_eq!(media.len(), 1);
        assert_eq!(media[0]["kind"], "hls");
        assert_eq!(media[0]["status"], 200);
        assert_eq!(media[0]["via"], "network");
        assert_eq!(media[0]["url"], "https://e.example/video/master.m3u8?tk=1");
    }

    #[test]
    fn har_log_is_valid_1_2_with_bodies_and_query_strings() {
        let mut doc = event("https://e.example/p?a=1&b", "Document", 200, 100.0);
        doc.body_size = 5;
        doc.response_headers = std::sync::Arc::new(HashMap::from([(
            "content-type".to_string(),
            "text/html; charset=utf-8".to_string(),
        )]));
        let mut seg = event("https://e.example/seg-0.ts", "Fetch", 200, 101.0);
        seg.response_headers = std::sync::Arc::new(HashMap::from([(
            "content-type".to_string(),
            "video/mp2t".to_string(),
        )]));
        let bodies: HashMap<String, StoredResponseBody> = HashMap::from([
            (
                doc.request_id.clone(),
                StoredResponseBody {
                    body: "hello".into(),
                    base64_encoded: false,
                },
            ),
            (
                seg.request_id.clone(),
                StoredResponseBody {
                    body: "AAEC".into(),
                    base64_encoded: true,
                },
            ),
        ]);
        let log = har_log("Example", &[doc, seg], &|rid: &str| {
            bodies.get(rid).cloned()
        });
        let log = log["log"].as_object().unwrap();
        assert_eq!(log["version"], "1.2");
        assert_eq!(log["pages"][0]["title"], "Example");
        let entries = log["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        let doc_entry = &entries[0];
        assert_eq!(doc_entry["startedDateTime"], "1970-01-01T00:01:40.000Z");
        assert_eq!(doc_entry["_resourceType"], "Document");
        assert_eq!(doc_entry["request"]["queryString"][0]["name"], "a");
        assert_eq!(doc_entry["request"]["queryString"][1]["name"], "b");
        assert_eq!(doc_entry["response"]["content"]["text"], "hello");
        assert!(doc_entry["response"]["content"].get("encoding").is_none());
        let seg_entry = &entries[1];
        assert_eq!(seg_entry["response"]["content"]["encoding"], "base64");
        assert_eq!(seg_entry["response"]["statusText"], "OK");
        assert_eq!(seg_entry["timings"]["wait"], -1.0);
        // Not-retained bodies omit text but keep size.
        let bare = har_log(
            "t",
            &[event("https://e.example/x", "Script", 404, 5.0)],
            &|_| None,
        );
        let e = &bare["log"]["entries"][0];
        assert!(e["response"]["content"].get("text").is_none());
        assert_eq!(e["response"]["statusText"], "Not Found");
    }

    #[test]
    fn compact_events_are_token_shaped() {
        let events = vec![event("https://e.example/a.js", "Script", 200, 1.0)];
        let rows = compact_events(&events, false);
        assert_eq!(rows[0]["url"], "https://e.example/a.js");
        assert_eq!(rows[0]["type"], "Script");
        assert!(rows[0].get("mime").is_none());
        // #101: the generation rides unconditionally — it's one small int,
        // and without it a timed-out attempt's rows are indistinguishable
        // from the current document's.
        assert_eq!(rows[0]["nav"], 0);
    }

    /// (#229) Script rows know their dispatch time; the pair
    /// (startedDateTime = request start, time = duration in ms) is what
    /// reconstructs wire causality — a request that left first but
    /// answered second must read as started earlier, which completion-
    /// order stamping could not express. Nav rows (started: None) keep
    /// their own stamp and `time: -1` ("not available").
    #[test]
    fn script_rows_stamp_request_start_and_duration() {
        // Left first (t=100), answered last (t=105.5).
        let mut slow = event("https://e.example/slow.json", "Fetch", 200, 105.5);
        slow.started = Some(100.0);
        // Left second (t=101), answered first (t=102).
        let mut fast = event("https://e.example/fast.json", "Fetch", 200, 102.0);
        fast.started = Some(101.0);
        let log = har_log("t", &[slow, fast], &|_| None);
        let entries = log["log"]["entries"].as_array().unwrap();
        assert_eq!(entries[0]["startedDateTime"], iso8601(100.0));
        assert_eq!(entries[0]["time"], serde_json::json!(5500.0));
        assert_eq!(entries[1]["startedDateTime"], iso8601(101.0));
        assert_eq!(entries[1]["time"], serde_json::json!(1000.0));
        assert!(
            entries[0]["startedDateTime"].as_str().unwrap()
                < entries[1]["startedDateTime"].as_str().unwrap(),
            "completion order (fast answered first) must not reorder starts"
        );

        let nav = har_log(
            "t",
            &[event("https://e.example/", "Document", 200, 50.0)],
            &|_| None,
        );
        let e = &nav["log"]["entries"][0];
        assert_eq!(e["startedDateTime"], iso8601(50.0));
        assert_eq!(e["time"], serde_json::json!(-1.0));
    }

    #[test]
    fn round61_har_and_xhr_redact_credentials_strip_userinfo_and_bound_caps() {
        let mut ev = event(
            "https://alice:secret@api.example.com/v1/me",
            "Fetch",
            200,
            1.0,
        );
        ev.headers.insert("x-s".into(), "sig123".into());
        ev.headers.insert("cookie".into(), "sid=TOPSECRET".into());
        ev.headers
            .insert("authorization".into(), "Bearer SECRET_JWT".into());
        ev.response_headers = std::sync::Arc::new(HashMap::from([
            ("content-type".into(), "application/json".into()),
            ("set-cookie".into(), "sid=NEWSECRET; HttpOnly".into()),
        ]));
        let body = StoredResponseBody {
            body: "{\"ok\":true}".into(),
            base64_encoded: false,
        };
        let body_of = |_: &str| Some(body.clone());

        let compact = compact_events(std::slice::from_ref(&ev), true);
        let compact_s = compact[0].to_string();
        assert!(!compact_s.contains("TOPSECRET"), "{compact_s}");
        assert!(!compact_s.contains("SECRET_JWT"), "{compact_s}");
        assert!(!compact_s.contains("alice:secret"), "{compact_s}");
        assert!(compact_s.contains("sig123"), "{compact_s}");

        let xhr = xhr_bodies(std::slice::from_ref(&ev), &[], 0, true, &body_of);
        let xhr_s = xhr[0].to_string();
        assert!(!xhr_s.contains("TOPSECRET"), "{xhr_s}");
        assert!(!xhr_s.contains("SECRET_JWT"), "{xhr_s}");
        assert!(!xhr_s.contains("alice:secret"), "{xhr_s}");
        assert!(xhr_s.contains("sig123"), "{xhr_s}");

        let log = har_log("t", std::slice::from_ref(&ev), &body_of);
        let log_s = log.to_string();
        assert!(!log_s.contains("TOPSECRET"), "{log_s}");
        assert!(!log_s.contains("NEWSECRET"), "{log_s}");
        assert!(!log_s.contains("SECRET_JWT"), "{log_s}");
        assert!(!log_s.contains("alice:secret"), "{log_s}");
        assert!(log_s.contains("sig123"), "{log_s}");
    }

    #[test]
    fn round64_har_extract_media_urls_avoids_amplification_and_strips_userinfo() {
        // Repeated "https://" prefixes without delimiters must advance past the
        // matched span rather than sliding 4 bytes per match (256x OOM bomb).
        let payload = format!("{}video.mp4", "https://".repeat(300));
        let urls = extract_media_urls(&payload);
        assert_eq!(
            urls.len(),
            1,
            "must advance past full span, got {}",
            urls.len()
        );

        // Oversized URL (>8 KiB) must be skipped without allocation amplification.
        let huge_url = format!("https://cdn.example/{}.mp4", "a".repeat(10_000));
        assert!(extract_media_urls(&huge_url).is_empty());

        // challenge_rows, media_entries, and media_from_bodies must strip userinfo.
        let mut ev = event("https://bob:pw@cdn.example/clip.mp4", "Fetch", 200, 1.0);
        ev.response_headers =
            std::sync::Arc::new(HashMap::from([("content-type".into(), "video/mp4".into())]));
        let me = media_entries(std::slice::from_ref(&ev));
        assert!(!me[0].to_string().contains("bob:pw"), "{me:?}");

        let body = StoredResponseBody {
            body: r#"{"play":"https://carol:pw2@cdn.example/stream.m3u8"}"#.into(),
            base64_encoded: false,
        };
        let mb = media_from_bodies(std::slice::from_ref(&ev), &|_| Some(body.clone()));
        assert_eq!(mb.len(), 1);
        assert!(!mb[0].to_string().contains("carol:pw2"), "{mb:?}");
    }
}
