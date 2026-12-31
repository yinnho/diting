//! Document script preload serving, wire body decompression (gzip/x-gzip,
//! RFC 1950 zlib + RFC 1951 raw deflate, br, zstd), and Fetch/Resource Timing
//! TAO/metadata helpers split out of `fetch_ops.rs` to stay under the
//! 1,500-line cap.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::rc::Rc;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use diting_runtime::state::OpState;
use url::Url;

use super::super::cors::{cors_response_allows, request_origin};
use super::super::fetch_types::{FetchOpResponse, FetchSettlement};
use super::super::state::{DocumentPreloadOutcome, DocumentScriptPreload, fetch_body_byte_limit};
use super::{FetchCredentials, push_fetch_settlement, record_fetch_network_event};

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
    tao_val.is_some_and(|raw| diting_webidl::tao_header_allows(raw, page_origin))
}

/// Per-hop TAO check per Fetch §4.9.1:
/// - When `tainted_origin` is set (cross-origin redirect chain), ONLY `*` matches.
/// - Otherwise, untainted non-opaque same-origin hops always pass, and cross-origin
///   or opaque-origin (`"null"`) hops must explicitly allow `*` or exact `page_origin`.
pub(crate) fn tao_hop_allows_ex(
    hop_url: &str,
    hop_headers: &HashMap<String, String>,
    page_origin: &str,
    tainted_origin: bool,
) -> bool {
    if page_origin.is_empty() {
        return true;
    }
    if tainted_origin {
        return hop_headers
            .get("timing-allow-origin")
            .is_some_and(|raw| raw.split(',').any(|tok| tok.trim() == "*"));
    }
    if page_origin != "null" && request_origin(hop_url).as_deref() == Some(page_origin) {
        return true;
    }
    tao_header_allows(
        hop_headers.get("timing-allow-origin").map(String::as_str),
        page_origin,
    )
}

pub(crate) fn tao_hop_allows(
    hop_url: &str,
    hop_headers: &HashMap<String, String>,
    page_origin: &str,
) -> bool {
    tao_hop_allows_ex(hop_url, hop_headers, page_origin, false)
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

#[cfg(target_arch = "aarch64")]
pub(crate) fn fast_base64_encode(input: &[u8]) -> String {
    use std::arch::aarch64::*;
    if input.is_empty() {
        return String::new();
    }
    if input.len() < 48 {
        return BASE64.encode(input);
    }
    const B64_LUT: [u8; 64] = *b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = Vec::<u8>::with_capacity(out_len);
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    let src_ptr = input.as_ptr();
    let dst_ptr = out.as_mut_ptr();
    // SAFETY: `in_pos + 48 <= input.len()` and `out_pos + 64 <= out_len == out.capacity()`.
    // Every output byte is initialized from `B64_LUT` or `BASE64.encode_slice` (pure ASCII).
    unsafe {
        let lut = uint8x16x4_t(
            vld1q_u8(B64_LUT.as_ptr()),
            vld1q_u8(B64_LUT.as_ptr().add(16)),
            vld1q_u8(B64_LUT.as_ptr().add(32)),
            vld1q_u8(B64_LUT.as_ptr().add(48)),
        );
        let mask3f = vdupq_n_u8(0x3F);
        let chunks = input.len() / 48;
        for _ in 0..chunks {
            let t = vld3q_u8(src_ptr.add(in_pos));
            let i0 = vshrq_n_u8::<2>(t.0);
            let i1 = vandq_u8(vorrq_u8(vshlq_n_u8::<4>(t.0), vshrq_n_u8::<4>(t.1)), mask3f);
            let i2 = vandq_u8(vorrq_u8(vshlq_n_u8::<2>(t.1), vshrq_n_u8::<6>(t.2)), mask3f);
            let i3 = vandq_u8(t.2, mask3f);
            let o0 = vqtbl4q_u8(lut, i0);
            let o1 = vqtbl4q_u8(lut, i1);
            let o2 = vqtbl4q_u8(lut, i2);
            let o3 = vqtbl4q_u8(lut, i3);
            vst4q_u8(dst_ptr.add(out_pos), uint8x16x4_t(o0, o1, o2, o3));
            in_pos += 48;
            out_pos += 64;
        }
        if in_pos < input.len() {
            let mut tail = [0u8; 64];
            let n = BASE64
                .encode_slice(&input[in_pos..], &mut tail)
                .expect("tail fits in 64 bytes");
            debug_assert_eq!(out_pos + n, out_len);
            std::ptr::copy_nonoverlapping(tail.as_ptr(), dst_ptr.add(out_pos), n);
        }
        out.set_len(out_len);
        String::from_utf8_unchecked(out)
    }
}

#[cfg(not(target_arch = "aarch64"))]
pub(crate) fn fast_base64_encode(input: &[u8]) -> String {
    BASE64.encode(input)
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
        (fast_base64_encode(resp_bytes), false)
    }
}

pub(crate) struct FetchWalkJsonInput<'a> {
    pub(crate) status: u16,
    pub(crate) status_text: Option<&'a str>,
    pub(crate) body: String,
    pub(crate) body_base64: Option<String>,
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
    pub(crate) first_interim_response_start_ms: Option<f64>,
    pub(crate) final_response_headers_start_ms: Option<f64>,
    pub(crate) tao_passed: bool,
    pub(crate) is_opaque_no_cors: bool,
    pub(crate) server_timing: &'a str,
    pub(crate) body_decode_error: Option<&'a str>,
}

pub(crate) fn build_fetch_walk_resp(i: FetchWalkJsonInput<'_>) -> FetchOpResponse {
    FetchOpResponse {
        status: i.status,
        status_text: i.status_text.map(str::to_string),
        url: i.url.to_string(),
        final_url: Some(i.final_url.to_string()),
        redirected: Some(i.redirected),
        redirect_chain: Some(i.redirect_chain.to_vec()),
        headers: i.headers.clone(),
        response_type: i.response_type.map(str::to_string),
        cors_tainted: Some(i.cors_tainted),
        cors_exposed: Some(i.cors_exposed),
        next_hop_protocol: Some(i.next_hop_protocol.to_string()),
        from_cache: Some(i.from_cache),
        revalidated_304: i.revalidated_304,
        encoded_body_size: Some(i.encoded_body_size),
        decoded_body_size: Some(i.decoded_body_size),
        content_encoding: Some(i.content_encoding.to_string()),
        redirect_count: Some(i.redirect_count),
        redirect_start_ms: Some(i.redirect_start_ms),
        redirect_end_ms: Some(i.redirect_end_ms),
        response_start_ms: Some(i.response_start_ms),
        first_interim_response_start_ms: i.first_interim_response_start_ms,
        final_response_headers_start_ms: i.final_response_headers_start_ms,
        tao_passed: Some(i.tao_passed),
        is_opaque_no_cors: Some(i.is_opaque_no_cors),
        server_timing: Some(i.server_timing.to_string()),
        body_decode_error: i.body_decode_error.map(str::to_string),
        body_is_exact_utf8: i.body_is_exact_utf8,
        body: Some(i.body),
        body_base64: i.body_base64,
        blocked: false,
        error: None,
        cors_blocked: false,
        cors_error: None,
        stream_id: None,
    }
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
) -> Option<FetchOpResponse> {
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
            let out = FetchOpResponse::cors_blocked(url, error, None);
            if !settle_key.is_empty() {
                push_fetch_settlement(state, settle_key, FetchSettlement::ok(out.clone()));
            }
            return Some(out);
        }
    }
    if mode == "no-cors"
        && is_cross_origin
        && let Err(corp_err) =
            crate::security::check_corp_headers(&resp_headers, expected_origin, &resp.url)
    {
        let out = FetchOpResponse::blocked_with_chain(url, corp_err, redirect_chain);
        if !settle_key.is_empty() {
            push_fetch_settlement(state, settle_key, FetchSettlement::ok(out.clone()));
        }
        return Some(out);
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
    let mut ev = FetchNetworkEvent {
        url: url.to_string(),
        method: method.to_string(),
        status: resp.status,
        response_headers: resp_headers.clone(),
        request_headers: resp.request_headers.clone(),
        body_size: resp.body.len(),
        stored_text: stored_text.clone(),
        raw_bytes: if stored_text.is_none() {
            resp.body.clone()
        } else {
            Vec::new()
        },
        final_url: final_url.clone(),
        redirects: resp.redirect_hops.clone(),
        started: started_unix,
        post_data: None,
    };
    let _ = record_fetch_network_event(&state.borrow(), &mut ev, false);
    if let Some(cbs) = callbacks.as_ref()
        && cbs.has_response_callbacks().await
    {
        let info = diting_net::RequestInfo {
            url: resp.url.clone(),
            method: method.to_string(),
            headers: resp_headers.clone(),
            resource_type: diting_net::ResourceType::Fetch,
        };
        cbs.fire_response(&info, &resp).await;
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
    let out = build_fetch_walk_resp(FetchWalkJsonInput {
        status: resp.status,
        status_text: None,
        body: stored_text.unwrap_or_default(),
        body_base64: (!omit_b64).then_some(resp_body_base64),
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
        first_interim_response_start_ms: None,
        final_response_headers_start_ms: None,
        tao_passed,
        is_opaque_no_cors: mode == "no-cors" && is_cross_origin,
        server_timing: &server_timing,
        body_decode_error: None,
    });
    if !settle_key.is_empty() {
        push_fetch_settlement(state, settle_key, FetchSettlement::ok(out.clone()));
    }
    Some(out)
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn populate_browser_hop_headers(
    hop_headers: &mut HashMap<String, String>,
    http_client: Option<&diting_net::HttpClient>,
    current_url: &str,
    current_method: &diting_net::wire::Method,
    current_body: &[u8],
    fetch_initiator: &Url,
    ever_crossed_site: bool,
    ever_crossed_origin: bool,
    redirects_followed: usize,
    current_is_cross_origin: bool,
    tainted_origin: bool,
    effective_origin: &str,
    mode: &str,
    resource_type: &str,
    document_url: &str,
    referrer_policy: &str,
    referrer_init: &str,
) {
    let is_navigate_mode = mode == "navigate";
    let is_no_cors_mode = mode.eq_ignore_ascii_case("no-cors");
    let method_needs_origin = *current_method != diting_net::wire::Method::GET
        && *current_method != diting_net::wire::Method::HEAD;
    // Fetch §4.5 ("HTTP-network-or-cache fetch"): GET/HEAD navigations and
    // `no-cors` subresources (e.g. `<img src="//qr.m.jd.com/show">` without
    // `crossorigin`, CSS `url(...)`, `fetch(u, { mode: 'no-cors' })`) never
    // carry an `Origin` header — neither the page origin nor `Origin: null`.
    // Sending `Origin` on cross-origin `no-cors` GET breaks CORS-branching
    // endpoints (such as JD QR login omitting `QRCodeKey`/`wlfstk_smdl`) and
    // SSO redirect chains. Non-GET/HEAD requests still carry `Origin`.
    let should_send_origin = if is_navigate_mode || is_no_cors_mode {
        method_needs_origin
    } else {
        (method_needs_origin && redirects_followed == 0)
            || current_is_cross_origin
            || tainted_origin
    };
    if should_send_origin && !header_present(hop_headers, "origin") {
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
    let sec_ch_ua_mobile = diting_net::chrome_headers::derive_sec_ch_ua_mobile(&effective_ua);
    if ua_override.is_none() {
        hop_headers.insert("user-agent".into(), effective_ua);
    }
    let cur_parsed = Url::parse(current_url).unwrap_or_else(|_| fetch_initiator.clone());
    let sec_fetch_site = diting_net::site::sec_fetch_site_with_chain_flags(
        Some(fetch_initiator),
        &cur_parsed,
        ever_crossed_site,
        ever_crossed_origin,
    );
    let sec_fetch_mode = if mode.is_empty() { "cors" } else { mode };
    let default_dest = if is_navigate_mode {
        "iframe"
    } else {
        crate::ops::fetch_stream::resource_type_sec_fetch_dest(resource_type).unwrap_or("empty")
    };
    let effective_dest = hop_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("sec-fetch-dest"))
        .map(|(_, v)| v.trim().to_ascii_lowercase())
        .unwrap_or_else(|| default_dest.to_string());
    let default_accept = if is_navigate_mode {
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"
    } else if effective_dest == "image" {
        "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8"
    } else if effective_dest == "style" {
        "text/css,*/*;q=0.1"
    } else {
        "*/*"
    };
    let default_priority =
        if is_navigate_mode || matches!(effective_dest.as_str(), "iframe" | "document") {
            "u=0, i"
        } else if effective_dest == "style" {
            "u=0"
        } else if effective_dest == "image" {
            "u=2, i"
        } else {
            "u=1, i"
        };
    let default_accept_lang = match http_client {
        Some(hc) => hc.accept_language.read().await.clone(),
        None => diting_env::locale::default_accept_language(),
    };
    for (name, value) in [
        ("sec-ch-ua", sec_ch_ua),
        ("sec-ch-ua-mobile", sec_ch_ua_mobile.to_string()),
        ("sec-ch-ua-platform", sec_ch_ua_platform),
        ("accept", default_accept.to_string()),
        ("accept-language", default_accept_lang),
        ("sec-fetch-site", sec_fetch_site.to_string()),
        ("sec-fetch-mode", sec_fetch_mode.to_string()),
        ("sec-fetch-dest", default_dest.to_string()),
        ("priority", default_priority.to_string()),
    ] {
        if !header_present(hop_headers, name) {
            hop_headers.insert(name.to_string(), value);
        }
    }
    if is_navigate_mode
        && matches!(cur_parsed.scheme(), "http" | "https")
        && !header_present(hop_headers, "upgrade-insecure-requests")
    {
        hop_headers.insert("upgrade-insecure-requests".into(), "1".to_string());
    }
    if !header_present(hop_headers, "referer")
        && (!document_url.is_empty() || referrer_init != "about:client")
        && let Ok(target) = Url::parse(current_url)
    {
        let doc = Url::parse(document_url).unwrap_or_else(|_| target.clone());
        let ref_val =
            super::super::referrer::fetch_referer(referrer_policy, referrer_init, &doc, &target);
        if !ref_val.is_empty() {
            hop_headers.insert("referer".into(), ref_val);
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
    let is_navigation = hop_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("sec-fetch-mode") && v.eq_ignore_ascii_case("navigate")
    });
    let authored =
        diting_net::chrome_headers::has_author_headers(hop_headers.keys().map(String::as_str));
    let authored_accept = hop_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("accept"))
        .map(|(_, v)| v.trim() != "*/*")
        .unwrap_or(false);
    let canonical =
        diting_net::chrome_headers::header_order(is_navigation, authored, authored_accept);

    let wire_case = |k: &str| -> String {
        match k {
            "accept" => "Accept".to_string(),
            "accept-language" => "Accept-Language".to_string(),
            "accept-encoding" => "Accept-Encoding".to_string(),
            "user-agent" => "User-Agent".to_string(),
            "referer" => "Referer".to_string(),
            "origin" => "Origin".to_string(),
            "content-length" => "Content-Length".to_string(),
            other => other.to_string(),
        }
    };

    // Preserve Chrome's measured wire header order (JA4H) instead of emitting
    // `Cookie` first followed by randomized HashMap order.
    let mut orig_map =
        diting_net::wire::header::OrigHeaderMap::with_capacity(hop_headers.len() + 1);
    let mut present: HashMap<String, String> = HashMap::with_capacity(hop_headers.len());
    for k in hop_headers.keys() {
        present.insert(k.to_ascii_lowercase(), wire_case(k));
    }
    let mut extra_names: Vec<String> = Vec::new();
    for (lk, wk) in &present {
        if !canonical.iter().any(|(cn, _)| cn.as_str() == lk.as_str()) {
            extra_names.push(wk.clone());
        }
    }
    extra_names.sort();
    for (cname, _) in canonical.iter() {
        let low = cname.as_str();
        if low == "cookie" {
            if has_cookie {
                orig_map.insert("Cookie");
            }
            for ex in &extra_names {
                orig_map.insert(ex.clone());
            }
            extra_names.clear();
        } else if let Some(wk) = present.get(low) {
            orig_map.insert(wk.clone());
        }
    }
    for ex in extra_names {
        orig_map.insert(ex);
    }

    let mut raw_extra = Vec::new();
    for (k, v) in hop_headers {
        let wire_k = wire_case(k);
        if let Ok(hname) = diting_net::wire::header::HeaderName::from_bytes(k.as_bytes()) {
            if let Some(hval) = diting_net::client::header_value_from_latin1(v) {
                req = req.header(hname, hval);
            } else {
                let iso: Vec<u8> = v
                    .chars()
                    .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
                    .collect();
                if !iso.iter().any(|&b| matches!(b, 0x00 | b'\r' | b'\n')) {
                    raw_extra.push((
                        bytes::Bytes::copy_from_slice(wire_k.as_bytes()),
                        bytes::Bytes::from(iso),
                    ));
                }
            }
            continue;
        }
        req = req.header(k.as_str(), v.as_str());
    }
    if !raw_extra.is_empty() {
        req = req.raw_extra_headers(diting_net::wire::RawExtraRequestHeaders(raw_extra));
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
    pub(crate) raw_bytes: Vec<u8>,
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
    pub(crate) resp: FetchOpResponse,
    pub(crate) network: Option<FetchNetworkEvent>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_stream_walk_resp(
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
    first_interim_response_start_ms: Option<f64>,
    final_response_headers_start_ms: Option<f64>,
    tao_passed: bool,
    is_opaque_no_cors: bool,
    server_timing: &str,
) -> FetchOpResponse {
    build_fetch_walk_resp(FetchWalkJsonInput {
        status,
        status_text,
        body: String::new(),
        body_base64: Some(String::new()),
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
        first_interim_response_start_ms,
        final_response_headers_start_ms,
        tao_passed,
        is_opaque_no_cors,
        server_timing,
        body_decode_error: None,
    })
}

/// Build the terminal typed envelope for a completed `fetch_url_walk` response,
/// applying `redirect: "manual"` `opaqueredirect` filtering when needed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_terminal_walk_resp(
    manual_redirect_hit: bool,
    status: u16,
    status_text: Option<&str>,
    body_text: String,
    resp_body_base64: Option<String>,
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
    first_interim_response_start_ms: Option<f64>,
    final_response_headers_start_ms: Option<f64>,
    tao_passed: bool,
    is_opaque_no_cors: bool,
    server_timing: &str,
    body_decode_error: Option<&str>,
) -> FetchOpResponse {
    let empty_hdrs = HashMap::new();
    build_fetch_walk_resp(FetchWalkJsonInput {
        status: if manual_redirect_hit { 0 } else { status },
        status_text: if manual_redirect_hit {
            Some("")
        } else {
            status_text
        },
        body: if manual_redirect_hit {
            String::new()
        } else {
            body_text
        },
        body_base64: if manual_redirect_hit {
            Some(String::new())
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
        first_interim_response_start_ms,
        final_response_headers_start_ms,
        tao_passed,
        is_opaque_no_cors,
        server_timing,
        body_decode_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_base64_encode_matches_reference_all_lengths_and_bytes() {
        for len in 0..=256usize {
            let data: Vec<u8> = (0..len).map(|i| ((i * 73 + 17) & 0xFF) as u8).collect();
            assert_eq!(
                fast_base64_encode(&data),
                BASE64.encode(&data),
                "mismatch at len={len}"
            );
        }
        let all_bytes: Vec<u8> = (0..=255u8).cycle().take(16 * 1024 + 13).collect();
        assert_eq!(fast_base64_encode(&all_bytes), BASE64.encode(&all_bytes));
    }
}
