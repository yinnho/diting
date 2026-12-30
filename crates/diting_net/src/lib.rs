pub mod blocklist;
pub mod chrome_headers;
pub mod client;
pub mod cookies;
pub mod encoding;
pub mod failure;
pub mod hedge;
pub mod host_gate;
pub mod neuter;
pub(crate) mod pipeline;
pub mod port;
pub mod progress;
pub mod site;
pub mod wreq_client;

/// The HTTP stack itself, for crates that build their own requests
/// (diting_js's fetch/XHR walk and module loader).
pub use diting_wire as wire;

pub use client::{
    CallbackRegistry, FetchCacheEntry, FetchCacheLookup, FetchCacheStore, HttpCache, HttpClient,
    INTERCEPT_RESOLUTION_TIMEOUT_MS, InFlightScripted, InterceptResolution, InterceptedRequest,
    NetError, RedirectHop, RequestCallback, RequestInfo, ResourceType, Response, ResponseCallback,
    StreamFetchResponse, WireProfile, cache_fetch, cache_policy, env_allows_private_network,
};
pub use cookies::CookieJar;
pub use encoding::{
    StreamTextDecoder, decode_css_stylesheet, decode_devtools_body, decode_iframe_document,
    decode_non_html, decode_response_with_name, decode_with_label, form_urlencode_pairs,
    label_name, url_encode_query,
};
pub use failure::{NetFailure, classify_transport};
pub use pipeline::{
    is_redirect_status, resolve_redirect_url, response_body_byte_limit,
    validate_content_encoding_layers,
};
pub use site::{
    is_known_public_suffix, is_same_site, registrable_domain, sec_fetch_site,
    sec_fetch_site_for_chain, sec_fetch_site_with_chain_flags,
};

/// Fold a response's headers into the JS/CDP-visible map WITHOUT the naive
/// `HashMap::from_iter` collapse, which keeps only the LAST value of a
/// repeated header (obscura #913 — Link/WWW-Authenticate/Cache-Control
/// etc. silently lose every value but one). Combination rules follow the
/// fetch/XHR header-combine convention (", "), with `set-cookie` exempt —
/// RFC 7230 §3.2.2 forbids comma-merging it, and Chrome's DevTools joins
/// it with "\n" instead. CDP consumers see the same string; their "\n for
/// everything" convention is a known, documented divergence (the map type
/// carries one value per name, so both faces share it).
pub fn collect_response_headers(
    headers: &diting_wire::header::HeaderMap,
) -> std::collections::HashMap<String, String> {
    collect_response_headers_inner(headers, None)
}

/// Like [`collect_response_headers`], additionally merging any HTTP/1.1
/// `RawExtraResponseHeaders` (Fetch-valid non-framing headers with CTL bytes).
pub fn collect_response_headers_with_ext(
    headers: &diting_wire::header::HeaderMap,
    extensions: &diting_wire::Extensions,
) -> std::collections::HashMap<String, String> {
    collect_response_headers_inner(
        headers,
        extensions.get::<diting_wire::RawExtraResponseHeaders>(),
    )
}

fn collect_response_headers_inner(
    headers: &diting_wire::header::HeaderMap,
    raw_extra: Option<&diting_wire::RawExtraResponseHeaders>,
) -> std::collections::HashMap<String, String> {
    use std::collections::HashMap;

    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (name, value) in headers.iter() {
        // HeaderName is normalized to lowercase by the http crate, so the
        // key is already the case-insensitive form every consumer expects.
        // Fetch treats header values as ISO-8859-1 ByteStrings (0x00..=0xFF),
        // so preserve high bytes rather than dropping non-UTF-8 values to "".
        let raw_str = match value.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => value.as_bytes().iter().map(|&b| char::from(b)).collect(),
        };
        // Trim HTTP whitespace per individual header value BEFORE joining
        // repeated headers with `", "` (Fetch §2.2.2) so empty repeated values
        // preserve `", "` instead of being re-trimmed into `","`.
        let val_str = raw_str.trim_matches(|c| c == ' ' || c == '\t').to_string();
        grouped
            .entry(name.as_str().to_string())
            .or_default()
            .push(val_str);
    }
    if let Some(extra) = raw_extra {
        let mut inserted_for_name: HashMap<String, usize> = HashMap::new();
        for (prior_count, raw_name, raw_val) in &extra.0 {
            let name = String::from_utf8_lossy(raw_name).to_ascii_lowercase();
            let raw_str: String = raw_val.iter().map(|&b| char::from(b)).collect();
            let val_str = raw_str.trim_matches(|c| c == ' ' || c == '\t').to_string();
            let prior_extra = inserted_for_name.entry(name.clone()).or_insert(0);
            let entry = grouped.entry(name).or_default();
            let pos = (*prior_count + *prior_extra).min(entry.len());
            entry.insert(pos, val_str);
            *prior_extra += 1;
        }
    }
    grouped
        .into_iter()
        .map(|(name, values)| {
            let sep = if name == "set-cookie" { "\n" } else { ", " };
            (name, values.join(sep))
        })
        .collect()
}
pub use wreq_client::{CLAIMED_CHROME_MAJOR, DEFAULT_TLS_FINGERPRINT};
pub use wreq_client::{
    STEALTH_USER_AGENT, StealthHttpClient, chrome_client_builder, emulation_os_for_ua,
    parse_tls_fingerprint, warn_on_ua_tls_mismatch,
};

/// Drop all idle pooled HTTP/TLS clients (`client::pool`) and SSRF DNS verdict
/// caches so idle daemons release BoringSSL `SSL_CTX`s, TLS session caches,
/// HTTP/2 connection pools, and cached hostname verdicts. Subsequent requests
/// transparently rebuild pooled clients and re-vet hostnames on demand.
pub fn flush_idle_pools() {
    client::pool::flush_idle_pools();
    client::ssrf::clear_caches();
}

/// Re-exported Tokio runtime identifier for per-runtime pool teardown (`diting` facade).
pub use tokio::runtime::Id as RuntimeId;

/// Drop pooled HTTP/TLS clients (`client::pool`) owned by `runtime_id`. Call
/// before shutting down a `current_thread` worker or stateless `v8-page`
/// runtime so its Hyper H2 drivers and BoringSSL contexts are released
/// immediately without disturbing sibling runtimes.
pub fn flush_runtime_pools(runtime_id: RuntimeId) {
    client::pool::flush_runtime_pools(runtime_id);
}

/// Per-response wire metadata captured directly from `diting_wire::Response`
/// before body buffering/decompression, used by Fetch/XHR and Resource Timing.
#[derive(Debug, Clone, Default)]
pub struct WireResponseMeta {
    /// Explicit wire status text (`Some("")` on HTTP/2 or empty H1 reason,
    /// `Some("UNICORNSWIN")` on custom H1 reason, `None` when synthesized/cached).
    pub status_text: Option<String>,
    /// ALPN/HTTP protocol label (`"h2"`, `"http/1.1"`, `"http/1.0"`, `"h3"`, or `""`).
    pub next_hop_protocol: String,
    /// Lowercased wire `Content-Encoding` header (before decompression).
    pub content_encoding: String,
    /// Raw wire byte length before decompression, when known.
    pub encoded_body_size: Option<usize>,
    /// Monotonic timestamp when the first HTTP 1xx interim response arrived.
    pub first_interim_response_at: Option<std::time::Instant>,
    /// Monotonic timestamp when the first byte of final response headers arrived.
    pub final_response_headers_at: Option<std::time::Instant>,
}

/// Map an HTTP `Version` to Resource Timing `nextHopProtocol`.
pub fn extract_next_hop_protocol(version: diting_wire::Version) -> &'static str {
    match version {
        diting_wire::Version::HTTP_2 => "h2",
        diting_wire::Version::HTTP_11 => "http/1.1",
        diting_wire::Version::HTTP_10 => "http/1.0",
        diting_wire::Version::HTTP_3 => "h3",
        _ => "",
    }
}

/// Extract the exact Fetch/XHR `statusText` from a wire response:
/// - HTTP/2 and HTTP/3 have no reason phrase -> `""`
/// - HTTP/1.x uses the wire `ReasonPhrase` extension (Latin-1 preserved verbatim,
///   including an explicit empty reason phrase), falling back to the status
///   code's canonical reason when wire matched canonical.
pub fn extract_response_status_text(resp: &diting_wire::Response) -> String {
    if resp.version() == diting_wire::Version::HTTP_2
        || resp.version() == diting_wire::Version::HTTP_3
    {
        return String::new();
    }
    if let Some(rp) = resp
        .extensions()
        .get::<diting_wire_proto::ext::ReasonPhrase>()
    {
        return rp.as_ref().iter().map(|&b| char::from(b)).collect();
    }
    resp.status().canonical_reason().unwrap_or("").to_string()
}

/// Capture `WireResponseMeta` from a live `diting_wire::Response`.
pub fn extract_wire_response_meta(resp: &diting_wire::Response) -> WireResponseMeta {
    let content_encoding = resp
        .headers()
        .get_all(diting_wire::header::CONTENT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    let final_hdr_at = resp
        .extensions()
        .get::<diting_wire::ResponseFirstByte>()
        .map(|fb| fb.0)
        .unwrap_or_else(std::time::Instant::now);
    WireResponseMeta {
        status_text: Some(extract_response_status_text(resp)),
        next_hop_protocol: extract_next_hop_protocol(resp.version()).to_string(),
        content_encoding,
        encoded_body_size: None,
        first_interim_response_at: None,
        final_response_headers_at: Some(final_hdr_at),
    }
}

/// Parse a (possibly comma-combined) `Content-Length` header value where
/// identical duplicate lengths (e.g. `"5, 5"`) are valid per RFC 9110 §8.6.
pub fn parse_content_length_all_str(val: &str) -> Option<usize> {
    let mut parsed: Option<usize> = None;
    for part in val.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = trimmed.parse::<usize>().ok()?;
        match parsed {
            None => parsed = Some(n),
            Some(prev) if prev == n => {}
            Some(_) => return None,
        }
    }
    parsed
}

/// DevTools `Fetch.enable` urlPattern glob: `*` matches zero or more
/// characters anywhere in the pattern (Chrome also supports `?`, which real
/// clients rarely use for routing). Multi-star patterns are matched as
/// prefix / ordered infixes / suffix containment, so Playwright's `**/*`
/// style globs work.
///
/// Shared by the CDP Fetch domain and the engine's hard-block gate
/// (`Network.setBlockedURLs` — matched resources fail outright, Chrome
/// semantics). Lives here, not in the CDP face, because the block decision
/// is a network-layer concern the engine owns regardless of whether any
/// CDP client is attached.
pub fn url_pattern_matches(pattern: &str, url: &str) -> bool {
    if pattern.is_empty() || pattern == "*" {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let last = parts.len() - 1;
    if !url.starts_with(parts[0]) {
        return false;
    }
    let mut rest = &url[parts[0].len()..];
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            continue;
        }
        if i == last {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(pos) => rest = &rest[pos + part.len()..],
            None => return false,
        }
    }
    true
}

/// Serializes all tests in `diting_net` that read or mutate process
/// environment variables (`set_var` / `remove_var`), since process env is
/// shared across parallel test threads.
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Serializes tests that inspect or clear process-global connection pools
/// (`STEALTH_POOLS` / `shared_pool::POOLS`) via [`flush_idle_pools`].
#[cfg(test)]
pub(crate) static POOL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod collect_headers_tests {
    use super::collect_response_headers;
    use diting_wire::header::{HeaderMap, HeaderName, HeaderValue};

    fn map(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (name, value) in pairs {
            h.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        h
    }

    #[test]
    fn repeated_headers_combine_instead_of_collapsing() {
        // obscura #913: HashMap::from_iter kept only the LAST link value.
        let h = map(&[
            ("link", "</a.css>; rel=preload"),
            ("link", "</b.js>; rel=preload"),
            ("www-authenticate", "Basic realm=x"),
            ("www-authenticate", "Bearer realm=y"),
            ("content-type", "text/html"),
        ]);
        let collected = collect_response_headers(&h);
        assert_eq!(
            collected.get("link").map(String::as_str),
            Some("</a.css>; rel=preload, </b.js>; rel=preload"),
            "fetch/XHR combine rule is \", \""
        );
        assert_eq!(
            collected.get("www-authenticate").map(String::as_str),
            Some("Basic realm=x, Bearer realm=y")
        );
        assert_eq!(
            collected.get("content-type").map(String::as_str),
            Some("text/html")
        );
    }

    #[test]
    fn set_cookie_joins_with_newline_not_comma() {
        // RFC 7230 §3.2.2: set-cookie must never be comma-merged (values
        // contain embedded commas); Chrome's DevTools join is "\n".
        let h = map(&[
            ("set-cookie", "a=1; Path=/"),
            ("set-cookie", "b=2; Expires=Thu, 01 Jan 2030 00:00:00 GMT"),
        ]);
        let collected = collect_response_headers(&h);
        assert_eq!(
            collected.get("set-cookie").map(String::as_str),
            Some("a=1; Path=/\nb=2; Expires=Thu, 01 Jan 2030 00:00:00 GMT"),
            "both values survive, newline-separated"
        );
    }

    #[test]
    fn keys_come_out_lowercase() {
        let h = map(&[("X-Custom-Header", "v")]);
        // HeaderName normalizes on construction; the collector must not
        // regress the lowercase contract consumers' `.get()` calls rely on.
        let collected = collect_response_headers(&h);
        assert_eq!(
            collected.get("x-custom-header").map(String::as_str),
            Some("v")
        );
    }

    #[test]
    fn raw_extra_response_headers_preserve_wire_order_on_combine() {
        let h = map(&[
            ("heya", ""),
            ("heya", "1"),
            ("heya", ""),
            ("heya", ""),
            ("heya", "2"),
        ]);
        let mut ext = diting_wire::Extensions::new();
        ext.insert(diting_wire::RawExtraResponseHeaders(vec![(
            1,
            b"heya".as_slice().into(),
            b"\x0b\x0c".as_slice().into(),
        )]));
        let collected = super::collect_response_headers_with_ext(&h, &ext);
        assert_eq!(
            collected.get("heya").map(String::as_str),
            Some(", \x0b\x0c, 1, , , 2")
        );
    }

    #[test]
    fn proxy_bypassed_matches_exact_wildcard_dot_and_local_rules() {
        use crate::client::routing::proxy_bypassed;
        let rules = "web-platform.test,*.web-platform.test,127.0.0.1,localhost";
        assert!(proxy_bypassed("http://web-platform.test:8000/a", rules));
        assert!(proxy_bypassed(
            "https://www.web-platform.test:8443/b",
            rules
        ));
        assert!(proxy_bypassed("http://127.0.0.1:8000/", rules));
        assert!(proxy_bypassed("http://localhost:8000/", rules));
        assert!(!proxy_bypassed("ws://bad-port-9001.wpt:9001/x", rules));
        assert!(!proxy_bypassed("http://example.com/", rules));
        assert!(proxy_bypassed("http://intranet/", "<local>"));
        assert!(!proxy_bypassed("http://example.com/", "<local>"));
    }
}

#[cfg(test)]
mod url_pattern_tests {
    use super::url_pattern_matches;

    #[test]
    fn url_patterns_cover_client_shapes() {
        assert!(url_pattern_matches("*", "https://x.test/a.png"));
        assert!(url_pattern_matches("**/*", "https://x.test/a.png"));
        assert!(url_pattern_matches("**/*.png", "https://x.test/a/b.png"));
        assert!(!url_pattern_matches("**/*.png", "https://x.test/a/b.jpg"));
        assert!(url_pattern_matches(
            "https://x.test/*",
            "https://x.test/api"
        ));
        assert!(!url_pattern_matches(
            "https://x.test/*",
            "https://y.test/api"
        ));
        assert!(url_pattern_matches(
            "https://x.test/api/v1",
            "https://x.test/api/v1"
        ));
        assert!(!url_pattern_matches(
            "https://x.test/api/v1",
            "https://x.test/api/v2"
        ));
    }
}
