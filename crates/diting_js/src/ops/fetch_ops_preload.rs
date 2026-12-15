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
use super::super::fetch_walk::FetchNetworkEvent;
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

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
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
    let mut cur = raw.to_vec();
    for enc in tokens.iter().rev() {
        cur = match enc.as_str() {
            "gzip" | "x-gzip" => {
                let dec = flate2::read::MultiGzDecoder::new(cur.as_slice());
                read_bounded(dec, body_limit)?
            }
            "deflate" => {
                let zlib_res =
                    read_bounded(flate2::read::ZlibDecoder::new(cur.as_slice()), body_limit);
                match zlib_res {
                    Ok(decoded) => decoded,
                    Err(zerr) => {
                        if zerr.contains("exceeded limit") {
                            return Err(zerr);
                        }
                        read_bounded(
                            flate2::read::DeflateDecoder::new(cur.as_slice()),
                            body_limit,
                        )?
                    }
                }
            }
            "br" => {
                let dec = brotli::Decompressor::new(cur.as_slice(), 4096);
                read_bounded(dec, body_limit)?
            }
            "zstd" => {
                let dec = zstd::stream::read::Decoder::new(cur.as_slice())
                    .map_err(|e| format!("Content-Encoding zstd init error: {e}"))?;
                read_bounded(dec, body_limit)?
            }
            _ => cur,
        };
    }
    Ok(cur)
}

pub(crate) struct FetchWalkJsonInput<'a> {
    pub(crate) status: u16,
    pub(crate) status_text: Option<&'a str>,
    pub(crate) body: &'a str,
    pub(crate) body_base64: &'a str,
    pub(crate) url: &'a str,
    pub(crate) final_url: &'a str,
    pub(crate) redirected: bool,
    pub(crate) redirect_chain: &'a [String],
    pub(crate) headers: &'a HashMap<String, String>,
    pub(crate) response_type: Option<&'a str>,
    pub(crate) cors_tainted: bool,
    pub(crate) next_hop_protocol: &'a str,
    pub(crate) from_cache: bool,
    pub(crate) encoded_body_size: usize,
    pub(crate) content_encoding: &'a str,
    pub(crate) redirect_count: usize,
    pub(crate) redirect_start_ms: f64,
    pub(crate) redirect_end_ms: f64,
    pub(crate) tao_passed: bool,
    pub(crate) is_opaque_no_cors: bool,
    pub(crate) server_timing: &'a str,
}

pub(crate) fn build_fetch_walk_json(i: &FetchWalkJsonInput<'_>) -> String {
    let mut map = serde_json::Map::new();
    map.insert("status".into(), serde_json::json!(i.status));
    if let Some(st) = i.status_text {
        map.insert("status_text".into(), serde_json::json!(st));
    }
    map.insert("body".into(), serde_json::json!(i.body));
    map.insert("bodyBase64".into(), serde_json::json!(i.body_base64));
    map.insert("url".into(), serde_json::json!(i.url));
    map.insert("final_url".into(), serde_json::json!(i.final_url));
    map.insert("redirected".into(), serde_json::json!(i.redirected));
    map.insert("redirect_chain".into(), serde_json::json!(i.redirect_chain));
    map.insert("headers".into(), serde_json::json!(i.headers));
    if let Some(rt) = i.response_type {
        map.insert("responseType".into(), serde_json::json!(rt));
    }
    map.insert("corsTainted".into(), serde_json::json!(i.cors_tainted));
    map.insert(
        "nextHopProtocol".into(),
        serde_json::json!(i.next_hop_protocol),
    );
    map.insert("fromCache".into(), serde_json::json!(i.from_cache));
    map.insert(
        "encodedBodySize".into(),
        serde_json::json!(i.encoded_body_size),
    );
    map.insert(
        "contentEncoding".into(),
        serde_json::json!(i.content_encoding),
    );
    map.insert("redirectCount".into(), serde_json::json!(i.redirect_count));
    map.insert(
        "redirectStartMs".into(),
        serde_json::json!(i.redirect_start_ms),
    );
    map.insert("redirectEndMs".into(), serde_json::json!(i.redirect_end_ms));
    map.insert("taoPassed".into(), serde_json::json!(i.tao_passed));
    map.insert(
        "isOpaqueNoCors".into(),
        serde_json::json!(i.is_opaque_no_cors),
    );
    map.insert("serverTiming".into(), serde_json::json!(i.server_timing));
    serde_json::Value::Object(map).to_string()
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

    let stored_text = diting_net::decode_devtools_body(
        &resp.body,
        resp_headers.get("content-type").map(String::as_str),
    );
    let resp_body_base64 = BASE64.encode(&resp.body);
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
        body_base64: &resp_body_base64,
        url,
        final_url: &final_url,
        redirected: !resp.redirected_from.is_empty(),
        redirect_chain: &redirect_chain,
        headers: &resp_headers,
        response_type: None,
        cors_tainted: is_cross_origin,
        next_hop_protocol: "",
        from_cache: resp.from_cache || resp.status == 304,
        encoded_body_size: resp.body.len(),
        content_encoding: &content_encoding,
        redirect_count,
        redirect_start_ms: 0.0,
        redirect_end_ms: 0.0,
        tao_passed,
        is_opaque_no_cors: mode == "no-cors" && is_cross_origin,
        server_timing: &server_timing,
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
