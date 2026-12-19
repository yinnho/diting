//! Document script preload serving, wire body decompression (gzip/x-gzip,
//! RFC 1950 zlib + RFC 1951 raw deflate, br, zstd), and Fetch/Resource Timing
//! TAO/metadata helpers split out of `fetch_ops.rs` to stay under the
//! 1,500-line cap.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use diting_runtime::state::OpState;
use url::Url;

use super::super::cors::{cors_response_allows, request_origin};
use super::super::state::{fetch_body_byte_limit, DocumentPreloadOutcome, DocumentScriptPreload};
use super::{push_fetch_settlement, record_fetch_network_event, FetchCredentials};

const MAX_CONTENT_ENCODING_LAYERS: usize = 4;

/// Drop-remove a pushed in-flight entry across early returns (#116).
pub(crate) struct InFlightEntryGuard {
    pub(crate) list: std::sync::Arc<std::sync::Mutex<Vec<diting_net::InFlightScripted>>>,
    pub(crate) url: String,
    pub(crate) method: String,
}

impl Drop for InFlightEntryGuard {
    fn drop(&mut self) {
        let mut l = self
            .list
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = l
            .iter()
            .position(|f| f.url == self.url && f.method == self.method)
        {
            l.remove(pos);
        }
    }
}

/// Case-insensitive header-name membership.
pub(crate) fn header_present(headers: &HashMap<String, String>, name: &str) -> bool {
    headers.keys().any(|k| k.eq_ignore_ascii_case(name))
}

/// Fetch §4.5 Timing-Allow-Origin header check against `page_origin`.
pub(crate) fn tao_header_allows(tao_val: Option<&str>, page_origin: &str) -> bool {
    let Some(raw) = tao_val else {
        return false;
    };
    for tok in raw.split(',') {
        let t = tok.trim();
        if t == "*" {
            return true;
        }
        if !page_origin.is_empty() && page_origin != "null" && t == page_origin {
            return true;
        }
    }
    false
}

/// Per-hop TAO check: same-origin hops always pass; cross-origin hops must
/// explicitly allow `*` or exact `page_origin` in `Timing-Allow-Origin`.
pub(crate) fn tao_hop_allows(
    hop_url: &str,
    hop_headers: &HashMap<String, String>,
    page_origin: &str,
) -> bool {
    if page_origin.is_empty() {
        return true;
    }
    if page_origin != "null" && request_origin(hop_url).as_deref() == Some(page_origin) {
        return true;
    }
    tao_header_allows(
        hop_headers.get("timing-allow-origin").map(String::as_str),
        page_origin,
    )
}

/// True when a `Content-Encoding` header contains at least one non-identity
/// coding token.
pub(crate) fn has_non_identity_encoding(content_encoding: &str) -> bool {
    content_encoding.split(',').any(|tok| {
        let t = tok.trim();
        !t.is_empty() && !t.eq_ignore_ascii_case("identity")
    })
}

fn read_bounded<R: Read>(mut reader: R, limit: usize, cap_hint: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(cap_hint.min(limit).min(256 * 1024));
    let mut buf = [0u8; 32768];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Content-Encoding decode error: {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > limit {
            return Err(format!(
                "fetch response body exceeded limit of {limit} bytes"
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// Decompress wire bytes according to `Content-Encoding` (applied left-to-right
/// by the server, decoded right-to-left). Supports `gzip`/`x-gzip`, `deflate`
/// (both RFC 1950 zlib and RFC 1951 raw deflate), `br`, and `zstd`, with a
/// bounded output cap and 4-layer nesting guard.
pub(crate) fn decompress_wire_body(
    raw: &[u8],
    content_encoding: &str,
    body_limit: usize,
) -> Result<Vec<u8>, String> {
    let tokens: Vec<String> = content_encoding
        .split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty() && t != "identity")
        .collect();
    if tokens.len() > MAX_CONTENT_ENCODING_LAYERS {
        return Err(format!(
            "Response Content-Encoding exceeded maximum allowed layers ({} > {})",
            tokens.len(),
            MAX_CONTENT_ENCODING_LAYERS
        ));
    }
    if tokens.is_empty() || raw.is_empty() {
        return Ok(raw.to_vec());
    }
    let mut owned: Option<Vec<u8>> = None;
    for enc in tokens.iter().rev() {
        let src: &[u8] = owned.as_deref().unwrap_or(raw);
        let hint = src.len().saturating_mul(3);
        let next = match enc.as_str() {
            "gzip" | "x-gzip" => {
                let dec = flate2::read::MultiGzDecoder::new(src);
                read_bounded(dec, body_limit, hint)?
            }
            "deflate" => {
                let zlib_res = read_bounded(flate2::read::ZlibDecoder::new(src), body_limit, hint);
                match zlib_res {
                    Ok(decoded) => decoded,
                    Err(zerr) => {
                        if zerr.contains("exceeded limit") {
                            return Err(zerr);
                        }
                        read_bounded(flate2::read::DeflateDecoder::new(src), body_limit, hint)?
                    }
                }
            }
            "br" => {
                let dec = brotli::Decompressor::new(src, 32768);
                read_bounded(dec, body_limit, hint)?
            }
            "zstd" => {
                let dec = zstd::stream::read::Decoder::new(src)
                    .map_err(|e| format!("Content-Encoding zstd init error: {e}"))?;
                read_bounded(dec, body_limit, hint)?
            }
            _ => break,
        };
        owned = Some(next);
    }
    Ok(owned.unwrap_or_else(|| raw.to_vec()))
}

/// Decompress a buffered response body when needed. Hard safety rejections
/// (decompression bomb or >4 nested layers) return `Err(reason)`; ordinary
/// Content-Encoding decode errors return `Ok((Vec::new(), Some(reason)))` so
/// `fetch()` still resolves headers & Resource Timing while body consumption
/// surfaces the `TypeError`.
pub(crate) fn decode_buffered_wire_body(
    raw_bytes: Vec<u8>,
    content_encoding: &str,
    body_limit: usize,
    is_compressed: bool,
    is_head: bool,
) -> Result<(Vec<u8>, Option<String>), String> {
    if !is_compressed || raw_bytes.is_empty() || is_head {
        return Ok((raw_bytes, None));
    }
    match decompress_wire_body(&raw_bytes, content_encoding, body_limit) {
        Ok(dec) => Ok((dec, None)),
        Err(reason)
            if reason.contains("exceeded limit")
                || reason.contains("exceeded maximum allowed layers") =>
        {
            Err(reason)
        }
        Err(reason) => Ok((Vec::new(), Some(reason))),
    }
}

/// True when `body` already holds the exact byte-for-byte UTF-8 representation
/// of `raw_bytes` and no consumer requires an eager `bodyBase64` copy.
pub(crate) fn should_omit_body_base64(
    require_b64: bool,
    mode: &str,
    fetch_rt: &str,
    content_type: Option<&str>,
    stored_text: Option<&str>,
    raw_bytes: &[u8],
) -> bool {
    if require_b64 || mode == "navigate" || matches!(fetch_rt, "Image" | "Font" | "Media") {
        return false;
    }
    if let Some(ct) = content_type {
        let essence = ct.split(';').next().unwrap_or(ct).trim();
        if essence
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("image/"))
            || essence
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("font/"))
        {
            return false;
        }
    }
    stored_text.is_some_and(|t| t.as_bytes() == raw_bytes)
}

/// Encode `resp_bytes` as base64 only when `should_omit_body_base64` is false.
/// Returns `(resp_body_base64, omitted_exact_utf8)`.
/// Decode devtools text + optionally base64-encode a response body for
/// `fetch_url_walk` without double-encoding exact UTF-8 payloads.
pub(crate) fn decode_and_encode_walk_body(
    require_b64: bool,
    mode: &str,
    fetch_rt: &str,
    resp_headers: &HashMap<String, String>,
    resp_bytes: &[u8],
) -> (Option<String>, String, bool) {
    let ct = resp_headers.get("content-type").map(String::as_str);
    let stored_text = diting_net::decode_devtools_body(resp_bytes, ct);
    let (resp_body_base64, omit_b64) = encode_optional_body_base64(
        require_b64,
        mode,
        fetch_rt,
        ct,
        stored_text.as_deref(),
        resp_bytes,
    );
    (stored_text, resp_body_base64, omit_b64)
}

pub(crate) fn encode_optional_body_base64(
    require_b64: bool,
    mode: &str,
    fetch_rt: &str,
    content_type: Option<&str>,
    stored_text: Option<&str>,
    resp_bytes: &[u8],
) -> (String, bool) {
    if should_omit_body_base64(
        require_b64,
        mode,
        fetch_rt,
        content_type,
        stored_text,
        resp_bytes,
    ) {
        (String::new(), true)
    } else {
        (BASE64.encode(resp_bytes), false)
    }
}

pub(crate) struct FetchWalkJsonInput<'a> {
    pub(crate) status: u16,
    pub(crate) status_text: Option<&'a str>,
    pub(crate) body: &'a str,
    pub(crate) body_base64: Option<&'a str>,
    pub(crate) body_is_exact_utf8: bool,
    pub(crate) decoded_body_size: usize,
    pub(crate) url: &'a str,
    pub(crate) final_url: &'a str,
    pub(crate) redirected: bool,
    pub(crate) redirect_chain: &'a [String],
    pub(crate) headers: &'a HashMap<String, String>,
    pub(crate) response_type: Option<&'a str>,
    pub(crate) cors_tainted: bool,
    pub(crate) cors_exposed: bool,
    pub(crate) next_hop_protocol: &'a str,
    pub(crate) from_cache: bool,
    pub(crate) revalidated_304: bool,
    pub(crate) encoded_body_size: usize,
    pub(crate) content_encoding: &'a str,
    pub(crate) redirect_count: usize,
    pub(crate) redirect_start_ms: f64,
    pub(crate) redirect_end_ms: f64,
    pub(crate) response_start_ms: f64,
    pub(crate) tao_passed: bool,
    pub(crate) is_opaque_no_cors: bool,
    pub(crate) server_timing: &'a str,
    pub(crate) body_decode_error: Option<&'a str>,
}

/// Wire JSON shape serialized directly without an intermediate `serde_json::Map`.
/// Small metadata fields + `headers` are emitted BEFORE `body`/`bodyBase64` so
/// JS interceptors can inspect headers/redirects in the leading prefix without
/// scanning multi-megabyte script/JSON bodies.
#[derive(serde::Serialize)]
struct FetchWalkJsonEnvelope<'a> {
    status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_text: Option<&'a str>,
    url: &'a str,
    final_url: &'a str,
    redirected: bool,
    redirect_chain: &'a [String],
    headers: &'a HashMap<String, String>,
    #[serde(rename = "responseType", skip_serializing_if = "Option::is_none")]
    response_type: Option<&'a str>,
    #[serde(rename = "corsTainted")]
    cors_tainted: bool,
    #[serde(rename = "corsExposed")]
    cors_exposed: bool,
    #[serde(rename = "nextHopProtocol")]
    next_hop_protocol: &'a str,
    #[serde(rename = "fromCache")]
    from_cache: bool,
    #[serde(rename = "revalidated304", skip_serializing_if = "Option::is_none")]
    revalidated_304: Option<bool>,
    #[serde(rename = "encodedBodySize")]
    encoded_body_size: usize,
    #[serde(rename = "decodedBodySize")]
    decoded_body_size: usize,
    #[serde(rename = "contentEncoding")]
    content_encoding: &'a str,
    #[serde(rename = "redirectCount")]
    redirect_count: usize,
    #[serde(rename = "redirectStartMs")]
    redirect_start_ms: f64,
    #[serde(rename = "redirectEndMs")]
    redirect_end_ms: f64,
    #[serde(rename = "responseStartMs")]
    response_start_ms: f64,
    #[serde(rename = "taoPassed")]
    tao_passed: bool,
    #[serde(rename = "isOpaqueNoCors")]
    is_opaque_no_cors: bool,
    #[serde(rename = "serverTiming")]
    server_timing: &'a str,
    #[serde(rename = "bodyDecodeError", skip_serializing_if = "Option::is_none")]
    body_decode_error: Option<&'a str>,
    #[serde(rename = "bodyIsExactUtf8", skip_serializing_if = "Option::is_none")]
    body_is_exact_utf8: Option<bool>,
    body: &'a str,
    #[serde(rename = "bodyBase64", skip_serializing_if = "Option::is_none")]
    body_base64: Option<&'a str>,
}

pub(crate) fn build_fetch_walk_json(i: &FetchWalkJsonInput<'_>) -> String {
    let env = FetchWalkJsonEnvelope {
        status: i.status,
        status_text: i.status_text,
        url: i.url,
        final_url: i.final_url,
        redirected: i.redirected,
        redirect_chain: i.redirect_chain,
        headers: i.headers,
        response_type: i.response_type,
        cors_tainted: i.cors_tainted,
        cors_exposed: i.cors_exposed,
        next_hop_protocol: i.next_hop_protocol,
        from_cache: i.from_cache,
        revalidated_304: i.revalidated_304.then_some(true),
        encoded_body_size: i.encoded_body_size,
        decoded_body_size: i.decoded_body_size,
        content_encoding: i.content_encoding,
        redirect_count: i.redirect_count,
        redirect_start_ms: i.redirect_start_ms,
        redirect_end_ms: i.redirect_end_ms,
        response_start_ms: i.response_start_ms,
        tao_passed: i.tao_passed,
        is_opaque_no_cors: i.is_opaque_no_cors,
        server_timing: i.server_timing,
        body_decode_error: i.body_decode_error,
        body_is_exact_utf8: i.body_is_exact_utf8.then_some(true),
        body: i.body,
        body_base64: i.body_base64,
    };
    serde_json::to_string(&env).unwrap_or_else(|_| "{}".to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_document_script_preload(
    state: &Rc<RefCell<OpState>>,
    mut preload: DocumentScriptPreload,
    url: &str,
    method: &str,
    page_origin: &str,
    mode: &str,
    credentials: FetchCredentials,
    callbacks: &Option<Arc<diting_net::CallbackRegistry>>,
    started_unix: f64,
    settle_key: &str,
    require_b64: bool,
) -> Option<String> {
    let outcome = {
        let ready = preload.rx.wait_for(|v| v.is_some()).await.ok()?;
        ready.clone()?
    };
    let resp = match outcome {
        DocumentPreloadOutcome::Ok(resp, _dur) if (200..=299).contains(&resp.status) => resp,
        _ => return None,
    };
    if resp.body.len() > fetch_body_byte_limit() {
        return None;
    }
    let final_url = resp.url.to_string();
    let mut resp_headers: HashMap<String, String> = HashMap::with_capacity(resp.headers.len());
    for (k, v) in &resp.headers {
        resp_headers.insert(k.to_ascii_lowercase(), v.clone());
    }
    let initial_cross = request_origin(url)
        .map(|o| !page_origin.is_empty() && o != page_origin)
        .unwrap_or(false);
    let final_cross = request_origin(&final_url)
        .map(|o| !page_origin.is_empty() && o != page_origin)
        .unwrap_or(false);
    let mut hop_cross = false;
    for hop_url in &resp.redirected_from {
        if !page_origin.is_empty() && hop_url.origin().ascii_serialization() != page_origin {
            hop_cross = true;
            break;
        }
    }
    let is_cross_origin = initial_cross || final_cross || hop_cross;
    let tainted_origin = !resp.redirected_from.is_empty() && initial_cross && final_cross && {
        request_origin(url) != request_origin(&final_url)
    };
    let expected_origin = if tainted_origin { "null" } else { page_origin };

    let mut redirect_chain: Vec<String> = resp
        .redirected_from
        .iter()
        .map(ToString::to_string)
        .collect();
    if redirect_chain.is_empty() {
        redirect_chain.push(url.to_string());
    } else if redirect_chain.last().map(String::as_str) != Some(final_url.as_str()) {
        redirect_chain.push(final_url.clone());
    }

    if mode == "cors" && is_cross_origin {
        let allowed = resp_headers
            .get("access-control-allow-origin")
            .map(String::as_str)
            .unwrap_or("");
        let allow_credentials = resp_headers
            .get("access-control-allow-credentials")
            .map(String::as_str)
            .unwrap_or("");
        if !cors_response_allows(credentials, expected_origin, allowed, allow_credentials) {
            let error = format!(
                "CORS error: Origin '{}' not in Access-Control-Allow-Origin '{}'",
                expected_origin, allowed
            );
            let json = serde_json::json!({
                "status": 0,
                "body": "",
                "url": url,
                "headers": {},
                "corsBlocked": true,
                "corsError": error,
            })
            .to_string();
            if !settle_key.is_empty() {
                push_fetch_settlement(state, settle_key, json.clone());
            }
            return Some(json);
        }
    }
    if mode == "no-cors" && is_cross_origin {
        if let Err(corp_err) =
            crate::security::check_corp_headers(&resp_headers, expected_origin, &resp.url)
        {
            let json = serde_json::json!({
                "status": 0,
                "body": "",
                "url": url,
                "headers": {},
                "blocked": true,
                "error": corp_err,
                "redirect_chain": redirect_chain,
            })
            .to_string();
            if !settle_key.is_empty() {
                push_fetch_settlement(state, settle_key, json.clone());
            }
            return Some(json);
        }
    }

    let ct = resp_headers.get("content-type").map(String::as_str);
    let stored_text = diting_net::decode_devtools_body(&resp.body, ct);
    let (resp_body_base64, omit_b64) = encode_optional_body_base64(
        require_b64,
        mode,
        "Script",
        ct,
        stored_text.as_deref(),
        &resp.body,
    );
    let ev = FetchNetworkEvent {
        url: url.to_string(),
        method: method.to_string(),
        status: resp.status,
        response_headers: resp_headers.clone(),
        request_headers: resp.request_headers.clone(),
        body_size: resp.body.len(),
        stored_text: stored_text.clone(),
        resp_body_base64: resp_body_base64.clone(),
        final_url: final_url.clone(),
        redirects: resp.redirect_hops.clone(),
        started: started_unix,
        post_data: None,
    };
    let _ = record_fetch_network_event(&state.borrow(), &ev);
    if let Some(cbs) = callbacks.as_ref() {
        if cbs.has_response_callbacks().await {
            let info = diting_net::RequestInfo {
                url: resp.url.clone(),
                method: method.to_string(),
                headers: resp_headers.clone(),
                resource_type: diting_net::ResourceType::Fetch,
            };
            cbs.fire_response(&info, &resp).await;
        }
    }

    let mut tao_passed = true;
    for (idx, hop) in resp.redirect_hops.iter().enumerate() {
        let hop_origin_url = resp
            .redirected_from
            .get(idx)
            .map(Url::as_str)
            .unwrap_or(url);
        if !tao_hop_allows(hop_origin_url, &hop.headers, page_origin) {
            tao_passed = false;
            break;
        }
    }
    if tao_passed && !tao_hop_allows(&final_url, &resp_headers, page_origin) {
        tao_passed = false;
    }
    let content_encoding = resp_headers
        .get("content-encoding")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let server_timing = resp_headers
        .get("server-timing")
        .cloned()
        .unwrap_or_default();
    let redirect_count = resp.redirect_hops.len().max(resp.redirected_from.len());
    let json = build_fetch_walk_json(&FetchWalkJsonInput {
        status: resp.status,
        status_text: None,
        body: &stored_text.unwrap_or_default(),
        body_base64: (!omit_b64).then_some(resp_body_base64.as_str()),
        body_is_exact_utf8: omit_b64,
        decoded_body_size: resp.body.len(),
        url,
        final_url: &final_url,
        redirected: !resp.redirected_from.is_empty(),
        redirect_chain: &redirect_chain,
        headers: &resp_headers,
        response_type: None,
        cors_tainted: is_cross_origin,
        cors_exposed: !is_cross_origin || mode == "cors",
        next_hop_protocol: "",
        from_cache: resp.from_cache,
        revalidated_304: false,
        encoded_body_size: resp.body.len(),
        content_encoding: &content_encoding,
        redirect_count,
        redirect_start_ms: 0.0,
        redirect_end_ms: 0.0,
        response_start_ms: 0.0,
        tao_passed,
        is_opaque_no_cors: mode == "no-cors" && is_cross_origin,
        server_timing: &server_timing,
        body_decode_error: None,
    });
    if !settle_key.is_empty() {
        push_fetch_settlement(state, settle_key, json.clone());
    }
    Some(json)
}

/// Stream a live wire response into a `Vec<u8>` bounded by `body_limit`.
pub(crate) async fn read_live_response_body(
    live: &mut diting_net::wire::Response,
    body_limit: usize,
) -> Result<Vec<u8>, Result<String, diting_net::wire::Error>> {
    let mut bytes = Vec::new();
    loop {
        let chunk = match live.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return Ok(bytes),
            Err(e) => return Err(Err(e)),
        };
        if bytes.len().saturating_add(chunk.len()) > body_limit {
            return Err(Ok(format!(
                "fetch response body exceeded limit of {} bytes",
                body_limit
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
}

/// Returns `Some((cors_blocked, error_msg))` when a `redirect: "manual"` 3xx
/// response must fail with a network error under Fetch §4.2 / §4.5.
#[allow(clippy::too_many_arguments)] // Fetch §4.4 manual-redirect CORS/no-cors gate
pub(crate) fn check_manual_redirect_gate(
    mode: &str,
    cors_tainted: bool,
    current_is_cross_origin: bool,
    credentials: FetchCredentials,
    effective_origin: &str,
    allowed_origin: &str,
    allow_credentials: &str,
    current_url: &str,
) -> Option<(bool, String)> {
    if !(cors_tainted || current_is_cross_origin) {
        return None;
    }
    if mode == "no-cors" {
        return Some((
            false,
            format!(
                "Manual redirect error: cross-origin no-cors redirect from '{current_url}' blocked"
            ),
        ));
    }
    if mode == "cors"
        && !cors_response_allows(
            credentials,
            effective_origin,
            allowed_origin,
            allow_credentials,
        )
    {
        return Some((
            true,
            format!(
                "CORS error: manual redirect from '{current_url}' blocked: Origin '{effective_origin}' not in Access-Control-Allow-Origin '{allowed_origin}'"
            ),
        ));
    }
    None
}

/// Parse a `Referrer-Policy` HTTP header value per Referrer Policy §8.1,
/// returning the last valid policy token (including `"same-origin"`).
pub(crate) fn parse_referrer_policy_header(hdr: &str) -> Option<String> {
    let mut last: Option<&str> = None;
    for tok in hdr.split(',') {
        let t = tok.trim().to_ascii_lowercase();
        if matches!(
            t.as_str(),
            "no-referrer"
                | "no-referrer-when-downgrade"
                | "same-origin"
                | "origin"
                | "strict-origin"
                | "origin-when-cross-origin"
                | "strict-origin-when-cross-origin"
                | "unsafe-url"
        ) {
            last = Some(match t.as_str() {
                "no-referrer" => "no-referrer",
                "no-referrer-when-downgrade" => "no-referrer-when-downgrade",
                "same-origin" => "same-origin",
                "origin" => "origin",
                "strict-origin" => "strict-origin",
                "origin-when-cross-origin" => "origin-when-cross-origin",
                "strict-origin-when-cross-origin" => "strict-origin-when-cross-origin",
                _ => "unsafe-url",
            });
        }
    }
    last.map(str::to_string)
}

/// Spec-complete Referer derivation for scripted fetch() / redirect hops,
/// including `"same-origin"` (which omits the Referer on cross-origin hops).
pub(crate) fn compute_hop_referer(
    policy: &str,
    referrer_init: &str,
    document: &Url,
    target: &Url,
) -> String {
    let referrer = if referrer_init.is_empty() || referrer_init == "no-referrer" {
        return String::new();
    } else if referrer_init == "about:client" {
        document.clone()
    } else {
        match Url::parse(referrer_init) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => u,
            _ => return String::new(),
        }
    };
    let full = |u: &Url| -> String {
        let mut u = u.clone();
        u.set_fragment(None);
        let _ = u.set_username("");
        let _ = u.set_password(None);
        u.to_string()
    };
    let origin = format!("{}/", referrer.origin().ascii_serialization());
    let same_origin = referrer.origin() == target.origin();
    let downgrade = referrer.scheme() == "https" && target.scheme() != "https";
    let eff = if policy.is_empty() {
        "strict-origin-when-cross-origin"
    } else {
        policy
    };
    match eff {
        "no-referrer" => String::new(),
        "unsafe-url" => full(&referrer),
        "origin" => origin,
        "same-origin" => {
            if same_origin {
                full(&referrer)
            } else {
                String::new()
            }
        }
        "strict-origin" => {
            if downgrade {
                String::new()
            } else {
                origin
            }
        }
        "no-referrer-when-downgrade" => {
            if downgrade {
                String::new()
            } else {
                full(&referrer)
            }
        }
        "origin-when-cross-origin" | "strict-origin-when-cross-origin" => {
            if same_origin {
                full(&referrer)
            } else if downgrade && eff == "strict-origin-when-cross-origin" {
                String::new()
            } else {
                origin
            }
        }
        _ => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn populate_browser_hop_headers(
    hop_headers: &mut HashMap<String, String>,
    http_client: Option<&diting_net::HttpClient>,
    current_url: &str,
    current_method: &diting_net::wire::Method,
    current_body: &[u8],
    fetch_initiator: &Url,
    redirect_hops: &[diting_net::RedirectHop],
    redirects_followed: usize,
    current_is_cross_origin: bool,
    tainted_origin: bool,
    effective_origin: &str,
    mode: &str,
    document_url: &str,
    referrer_policy: &str,
    referrer_init: &str,
) {
    let method_needs_origin = *current_method != diting_net::wire::Method::GET
        && *current_method != diting_net::wire::Method::HEAD;
    if ((method_needs_origin && redirects_followed == 0)
        || current_is_cross_origin
        || tainted_origin)
        && !header_present(hop_headers, "origin")
    {
        hop_headers.insert("origin".into(), effective_origin.to_string());
    }
    const DEFAULT_UA: &str = diting_env::chrome_target::UA_DEFAULT;
    let ua_override = hop_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.clone());
    let client_ua = match http_client {
        Some(hc) => hc.user_agent.read().await.clone(),
        None => DEFAULT_UA.to_string(),
    };
    let effective_ua = ua_override.clone().unwrap_or(client_ua);
    let (sec_ch_ua, sec_ch_ua_platform) = diting_net::client::derive_client_hints(&effective_ua);
    if ua_override.is_none() {
        hop_headers.insert("user-agent".into(), effective_ua);
    }
    let cur_parsed = Url::parse(current_url).unwrap_or_else(|_| fetch_initiator.clone());
    let redirect_crossed_site = redirect_hops.iter().any(|h| {
        Url::parse(&h.url)
            .ok()
            .is_some_and(|u| !diting_net::site::is_same_site(&u, &cur_parsed))
    });
    let sec_fetch_site = if redirect_crossed_site {
        "cross-site"
    } else {
        diting_net::site::sec_fetch_site(Some(fetch_initiator), &cur_parsed)
    };
    let sec_fetch_mode = if mode.is_empty() { "cors" } else { mode };
    let default_accept_lang = match http_client {
        Some(hc) => hc.accept_language.read().await.clone(),
        None => diting_env::locale::default_accept_language(),
    };
    for (name, value) in [
        ("sec-ch-ua", sec_ch_ua),
        ("sec-ch-ua-mobile", "?0".to_string()),
        ("sec-ch-ua-platform", sec_ch_ua_platform),
        ("accept", "*/*".to_string()),
        ("accept-language", default_accept_lang),
        ("sec-fetch-site", sec_fetch_site.to_string()),
        ("sec-fetch-mode", sec_fetch_mode.to_string()),
        ("sec-fetch-dest", "empty".to_string()),
    ] {
        if !header_present(hop_headers, name) {
            hop_headers.insert(name.to_string(), value);
        }
    }
    if !header_present(hop_headers, "referer")
        && (!document_url.is_empty() || referrer_init != "about:client")
    {
        if let Ok(target) = Url::parse(current_url) {
            let doc = Url::parse(document_url).unwrap_or_else(|_| target.clone());
            let ref_val = compute_hop_referer(referrer_policy, referrer_init, &doc, &target);
            if !ref_val.is_empty() {
                hop_headers.insert("referer".into(), ref_val);
            }
        }
    }
    if !header_present(hop_headers, "accept-encoding") {
        hop_headers.insert(
            "accept-encoding".into(),
            diting_net::chrome_headers::ACCEPT_ENCODING.to_string(),
        );
    }
    if !header_present(hop_headers, "content-length") {
        if !current_body.is_empty() {
            hop_headers.insert("content-length".into(), current_body.len().to_string());
        } else if matches!(current_method.as_str(), "POST" | "PUT") {
            hop_headers.insert("content-length".into(), "0".to_string());
        }
    }
}

pub(crate) fn attach_hop_headers_to_req(
    mut req: diting_net::wire::RequestBuilder,
    hop_headers: &HashMap<String, String>,
    has_cookie: bool,
) -> diting_net::wire::RequestBuilder {
    let mut orig_map =
        diting_net::wire::header::OrigHeaderMap::with_capacity(hop_headers.len() + 1);
    if has_cookie {
        orig_map.insert("Cookie");
    }
    for (k, v) in hop_headers {
        let wire_k = match k.as_str() {
            "accept" => "Accept",
            "accept-language" => "Accept-Language",
            "accept-encoding" => "Accept-Encoding",
            "user-agent" => "User-Agent",
            "referer" => "Referer",
            "origin" => "Origin",
            "content-length" => "Content-Length",
            other => other,
        };
        orig_map.insert(wire_k.to_string());
        if let Ok(hname) = diting_net::wire::header::HeaderName::from_bytes(k.as_bytes()) {
            let iso: Vec<u8> = v
                .chars()
                .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
                .collect();
            if let Ok(hval) = diting_net::wire::header::HeaderValue::from_bytes(&iso) {
                req = req.header(hname, hval);
                continue;
            }
        }
        req = req.header(k.as_str(), v.as_str());
    }
    req.orig_headers(orig_map)
}

/// Network-event payload the walk hands back to its driver, which records it
/// into OpState (`fetch-{N}` id space, body store, js_network_events) once
/// the walk returns and OpState is reachable again.
pub(crate) struct FetchNetworkEvent {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) status: u16,
    pub(crate) response_headers: HashMap<String, String>,
    pub(crate) request_headers: HashMap<String, String>,
    pub(crate) body_size: usize,
    pub(crate) stored_text: Option<String>,
    pub(crate) resp_body_base64: String,
    pub(crate) final_url: String,
    pub(crate) redirects: Vec<diting_net::RedirectHop>,
    pub(crate) started: f64,
    pub(crate) post_data: Option<String>,
}

/// A walk failure to replay into the network-event log.
pub(crate) struct FetchFailure {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) reason: String,
    pub(crate) kind: diting_net::NetFailure,
    pub(crate) final_url: String,
    pub(crate) redirects: Vec<diting_net::RedirectHop>,
    pub(crate) started: f64,
}

/// What [`super::super::fetch_walk::fetch_url_walk`] produces: the JSON
/// envelope plus the optional network event to record once OpState is
/// reachable again.
pub(crate) struct FetchWalkOutcome {
    pub(crate) json: String,
    pub(crate) network: Option<FetchNetworkEvent>,
}

pub(crate) fn lookup_shared_http_cache(
    http_client: Option<&diting_net::HttpClient>,
    url: &str,
    hop_headers: &HashMap<String, String>,
) -> Option<(diting_net::Response, diting_net::WireResponseMeta)> {
    let mut cached = http_client?.fetch_cache_lookup(url, Some(hop_headers))?;
    cached.from_cache = true;
    let meta = diting_net::WireResponseMeta {
        status_text: None,
        next_hop_protocol: String::new(),
        content_encoding: cached
            .header("content-encoding")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase(),
        encoded_body_size: Some(cached.body.len()),
    };
    Some((cached, meta))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_shared_http_cache(
    http_client: Option<&diting_net::HttpClient>,
    eff_cache_mode: &str,
    method: &str,
    status: u16,
    content_encoding: &str,
    url: &str,
    req_headers: &HashMap<String, String>,
    resp_headers: &HashMap<String, String>,
    body: &[u8],
) {
    if eff_cache_mode == "no-store"
        || !method.eq_ignore_ascii_case("GET")
        || matches!(status, 301 | 302 | 303 | 307 | 308)
        || !content_encoding.is_empty()
    {
        return;
    }
    let (Some(hc), Ok(parsed_u)) = (http_client, Url::parse(url)) else {
        return;
    };
    let net_resp = diting_net::Response {
        url: parsed_u,
        status,
        headers: resp_headers.clone(),
        body: body.to_vec(),
        redirected_from: Vec::new(),
        redirect_hops: Vec::new(),
        request_headers: req_headers.clone(),
        from_cache: false,
        via_proxy: false,
    };
    hc.fetch_cache_store(url, Some(req_headers), &net_resp);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_terminal_fetch_caches(
    http_cache: &Arc<std::sync::Mutex<super::super::http_cache::HttpCache>>,
    http_client: Option<&diting_net::HttpClient>,
    page_origin: &str,
    current_url: &str,
    method: &str,
    eff_cache_mode: &str,
    status: u16,
    status_text: &str,
    resp_headers: &HashMap<String, String>,
    custom_headers: &HashMap<String, String>,
    req_hdrs: &HashMap<String, String>,
    resp_bytes: &[u8],
    encoded_body_size: usize,
    content_encoding: &str,
    tao_passed: bool,
    next_hop_protocol: &str,
) {
    if let Ok(mut cache) = http_cache.lock() {
        cache.store(
            page_origin,
            current_url,
            method,
            eff_cache_mode,
            status,
            status_text,
            resp_headers,
            custom_headers,
            resp_bytes,
            encoded_body_size,
            content_encoding,
            tao_passed,
            next_hop_protocol,
        );
    }
    store_shared_http_cache(
        http_client,
        eff_cache_mode,
        method,
        status,
        content_encoding,
        current_url,
        req_hdrs,
        resp_headers,
        resp_bytes,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_stream_walk_json(
    status: u16,
    status_text: Option<&str>,
    url: &str,
    current_url: &str,
    redirects_followed: usize,
    redirect_chain: &[String],
    resp_headers: &HashMap<String, String>,
    response_is_cors_tainted: bool,
    cors_exposed: bool,
    next_hop_protocol: &str,
    from_cache: bool,
    revalidated_304: bool,
    enc_sz: usize,
    content_encoding: &str,
    redirect_start_ms: f64,
    redirect_end_ms: f64,
    response_start_ms: f64,
    tao_passed: bool,
    is_opaque_no_cors: bool,
    server_timing: &str,
) -> String {
    build_fetch_walk_json(&FetchWalkJsonInput {
        status,
        status_text,
        body: "",
        body_base64: Some(""),
        body_is_exact_utf8: false,
        decoded_body_size: 0,
        url,
        final_url: current_url,
        redirected: redirects_followed > 0,
        redirect_chain,
        headers: resp_headers,
        response_type: None,
        cors_tainted: response_is_cors_tainted,
        cors_exposed,
        next_hop_protocol,
        from_cache,
        revalidated_304,
        encoded_body_size: enc_sz,
        content_encoding,
        redirect_count: redirects_followed,
        redirect_start_ms,
        redirect_end_ms,
        response_start_ms,
        tao_passed,
        is_opaque_no_cors,
        server_timing,
        body_decode_error: None,
    })
}

/// Build the terminal JSON envelope for a completed `fetch_url_walk` response,
/// applying `redirect: "manual"` `opaqueredirect` filtering when needed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_terminal_walk_json(
    manual_redirect_hit: bool,
    status: u16,
    status_text: Option<&str>,
    body_text: &str,
    resp_body_base64: Option<&str>,
    body_is_exact_utf8: bool,
    decoded_body_size: usize,
    url: &str,
    current_url: &str,
    redirects_followed: usize,
    redirect_chain: &[String],
    resp_headers: &HashMap<String, String>,
    cors_tainted: bool,
    cors_exposed: bool,
    next_hop_protocol: &str,
    from_cache: bool,
    revalidated_304: bool,
    encoded_body_size: usize,
    content_encoding: &str,
    redirect_start_ms: f64,
    redirect_end_ms: f64,
    response_start_ms: f64,
    tao_passed: bool,
    is_opaque_no_cors: bool,
    server_timing: &str,
    body_decode_error: Option<&str>,
) -> String {
    let empty_hdrs = HashMap::new();
    build_fetch_walk_json(&FetchWalkJsonInput {
        status: if manual_redirect_hit { 0 } else { status },
        status_text: if manual_redirect_hit {
            Some("")
        } else {
            status_text
        },
        body: if manual_redirect_hit { "" } else { body_text },
        body_base64: if manual_redirect_hit {
            Some("")
        } else {
            resp_body_base64
        },
        body_is_exact_utf8: !manual_redirect_hit && body_is_exact_utf8,
        decoded_body_size: if manual_redirect_hit {
            0
        } else {
            decoded_body_size
        },
        url: if manual_redirect_hit {
            current_url
        } else {
            url
        },
        final_url: current_url,
        redirected: !manual_redirect_hit && redirects_followed > 0,
        redirect_chain,
        headers: if manual_redirect_hit {
            &empty_hdrs
        } else {
            resp_headers
        },
        response_type: manual_redirect_hit.then_some("opaqueredirect"),
        cors_tainted,
        cors_exposed,
        next_hop_protocol,
        from_cache,
        revalidated_304,
        encoded_body_size,
        content_encoding,
        redirect_count: redirects_followed,
        redirect_start_ms,
        redirect_end_ms,
        response_start_ms,
        tao_passed,
        is_opaque_no_cors,
        server_timing,
        body_decode_error,
    })
}
