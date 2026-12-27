use async_trait::async_trait;

use super::{RawSearchResult, SearchEngine, SearchEngineError, SearchParams};

/// DuckDuckGo via its server-rendered HTML endpoint (`html.duckduckgo.com/html/`)
/// — the scrape-friendly surface that keeps working while google.com serves
/// JS shells to every user-agent (the GSA trick our google.rs relied on died
/// in Aug 2026). "general" category source.
///
/// Connectivity: html.duckduckgo.com is unreachable from CN networks, and the
/// relay/exit IPs we share with other tenants get anomaly-flagged regardless
/// of UA. Fetches go through the wreq client (emulated Chrome TLS+UA — the
/// old rustls fingerprint was the other half of the anomaly trigger;
/// SearXNG migrated its whole fleet to curl_cffi for the same reason):
/// direct first, then DITING_PROXY.
pub struct DuckDuckGoEngine {
    stealth: std::sync::Arc<diting::diting_net::HttpClient>,
}

impl DuckDuckGoEngine {
    pub fn new() -> Self {
        DuckDuckGoEngine {
            // No UA override: the coherent built-in Chrome TLS+UA identity is
            // the entire point of the stealth client.
            stealth: super::build_stealth_client(false),
        }
    }

    /// Proxied stealth client resolved via the unified top-level proxy
    /// resolver (`super::build_stealth_client(true)`), which reuses the
    /// process-global unified `client::pool` TLS/H2 connection pool.
    fn stealth_proxied(&self) -> Option<std::sync::Arc<diting::diting_net::HttpClient>> {
        crate::config::proxy_from_env().map(|_| super::build_stealth_client(true))
    }

    /// Direct first (stealth Chrome fingerprint); a body without result
    /// anchors falls through to the proxied attempt. A flagged exit IP still
    /// returns a real 200 DDG page — the returned body is unvalidated so the
    /// caller's anomaly check can classify it.
    async fn fetch_results_html(&self, url: &str) -> Result<String, SearchEngineError> {
        let mut rejected: Option<String> = None;
        let mut last_err: Option<SearchEngineError> = None;
        // Skip the 4s direct probe when the unified route table / proxy rules
        // already know `html.duckduckgo.com` routes via proxy.
        let skip_direct = crate::config::proxy_from_env().is_some()
            && matches!(
                diting::routing::decide_route(url),
                diting::routing::RouteDecision::Proxy
            );
        if !skip_direct {
            let direct = tokio::time::timeout(
                std::time::Duration::from_secs(4),
                super::stealth_fetch(self.stealth.as_ref(), url),
            )
            .await;
            match direct {
                Ok(Ok((body, _))) if has_results(&body) => {
                    if let Some(h) = diting::route_table::host_of(url) {
                        diting::route_table::note_direct(&h, true);
                    }
                    return Ok(body);
                }
                Ok(Ok((body, _))) => {
                    super::validate::log_rejected_body(
                        url,
                        "stealth-direct",
                        &body,
                        super::classify_rejected_body(&body),
                    );
                    rejected = Some(body);
                }
                Ok(Err(e)) => {
                    tracing::debug!("duckduckgo: direct stealth attempt failed: {e:?}");
                    if let Some(h) = diting::route_table::host_of(url) {
                        diting::route_table::note_direct(&h, false);
                    }
                    last_err = Some(e);
                }
                Err(_) => {
                    if let Some(h) = diting::route_table::host_of(url) {
                        diting::route_table::note_direct(&h, false);
                    }
                    last_err = Some(SearchEngineError::Transient(
                        "direct attempt timed out (4s)".into(),
                    ));
                }
            }
        }
        if let Some(ref proxied) = self.stealth_proxied() {
            return match super::stealth_fetch(proxied.as_ref(), url).await {
                Ok((body, _)) => {
                    if has_results(&body) {
                        if let Some(h) = diting::route_table::host_of(url) {
                            diting::route_table::note_proxy_win(&h);
                        }
                    } else {
                        super::validate::log_rejected_body(
                            url,
                            "stealth-proxy",
                            &body,
                            super::classify_rejected_body(&body),
                        );
                    }
                    Ok(body)
                }
                Err(e) => Err(SearchEngineError::Transient(format!(
                    "direct ({last_err:?}) + proxy: {e:?}"
                ))),
            };
        }
        // Unproxied deployment: hand back whatever the direct attempt
        // produced so the caller's anomaly check can classify it.
        if let Some(body) = rejected {
            return Ok(body);
        }
        Err(last_err
            .unwrap_or_else(|| SearchEngineError::Transient("no fetch path succeeded".into())))
    }
}

/// Result pages carry `a.result__a` anchors; anomaly challenges are real DDG
/// pages (14KB+) with zero of them.
fn has_results(body: &str) -> bool {
    body.contains("result__a")
}

#[async_trait]
impl SearchEngine for DuckDuckGoEngine {
    fn name(&self) -> &str {
        "duckduckgo"
    }

    fn categories(&self) -> &[&str] {
        &["general"]
    }

    async fn search(
        &self,
        query: &str,
        params: SearchParams,
    ) -> Result<Vec<RawSearchResult>, SearchEngineError> {
        let page = params.pageno.max(1);
        // df: d/w/m/y date filter (time_range was accepted on the wire but
        // silently dropped by every engine except bing_news/hn — a week-
        // scoped query returned year-old hits with no hint why).
        let df = match params.time_range {
            Some(crate::search::SearchTimeRange::Day) => "&df=d",
            Some(crate::search::SearchTimeRange::Week) => "&df=w",
            Some(crate::search::SearchTimeRange::Month) => "&df=m",
            Some(crate::search::SearchTimeRange::Year) => "&df=y",
            None => "",
        };
        let url = format!(
            "https://html.duckduckgo.com/html/?q={}&page={}{}",
            super::encode_query_component(query),
            page,
            df,
        );

        let body = self.fetch_results_html(&url).await?;
        // Anomaly challenge: flagged IPs still get a real 200 DDG page, just
        // with zero results. Report as Captcha so the suspension ladder
        // engages instead of hammering the flag.
        if body.contains("anomaly") && !has_results(&body) {
            return Err(SearchEngineError::Captcha {
                url: url.clone(),
                captcha_type: Some(crate::captcha::CaptchaType::Unknown),
            });
        }
        parse_ddg_html(&body)
    }
}

fn parse_ddg_html(html: &str) -> Result<Vec<RawSearchResult>, SearchEngineError> {
    let document = crate::dom_query::parse_html(html);

    let anchors = document
        .query_selector_all("a.result__a")
        .map_err(|e| SearchEngineError::Transient(format!("selector parse: {e}")))?;
    // Snippets live in a sibling <a class="result__snippet"> within the same
    // result wrapper; pre-collect them once and match by uddg target.
    let snippets = document
        .query_selector_all("a.result__snippet")
        .map_err(|e| SearchEngineError::Transient(format!("selector parse: {e}")))?;

    let mut results: Vec<RawSearchResult> = Vec::new();
    for anchor in anchors {
        let title = document.text_content(anchor);
        let raw_href = crate::dom_query::attr(&document, anchor, "href").unwrap_or_default();

        // Links come as //duckduckgo.com/l/?uddg=<urlencoded real url>&rut=...
        let url = unwrap_ddg_redirect(&raw_href);
        if title.trim().is_empty() || url.is_empty() {
            continue;
        }

        // Snippet: nearest following result__snippet whose uddg target
        // matches ours (DDG repeats the redirect href on the snippet link).
        let want = extract_uddg(&raw_href);
        let mut snippet = String::new();
        if !want.is_empty() {
            for &sib in &snippets {
                let sib_href = crate::dom_query::attr(&document, sib, "href").unwrap_or_default();
                if extract_uddg(&sib_href) == want {
                    snippet = crate::dom_query::text_joined(&document, sib, " ");
                    break;
                }
            }
        }

        results.push(RawSearchResult {
            title: title.trim().to_string(),
            url,
            snippet,
            engine: "duckduckgo".into(),
            score: 0.0,
            cookies: Vec::new(),
            js_extract_result: None,
            image: None,
        });
    }
    let total = results.len().max(1) as f64;
    for (i, r) in results.iter_mut().enumerate() {
        r.score = total - i as f64;
    }
    Ok(results)
}

/// Extract the real target from a DDG redirect href:
/// `//duckduckgo.com/l/?uddg=<percent-encoded>&rut=...` → decoded URL.
/// Returns "" for non-redirect hrefs (ads etc.).
fn extract_uddg(href: &str) -> String {
    let marker = "uddg=";
    let start = match href.find(marker) {
        Some(i) => i + marker.len(),
        None => return String::new(),
    };
    let rest = &href[start..];
    let end = rest.find('&').unwrap_or(rest.len());
    percent_encoding::percent_decode_str(&rest[..end])
        .decode_utf8()
        .unwrap_or_default()
        .into_owned()
}

fn unwrap_ddg_redirect(href: &str) -> String {
    if !href.contains("uddg=") {
        // Not a redirect wrapper — use as-is (normalize protocol-relative).
        if let Some(rest) = href.strip_prefix("//") {
            return format!("https://{}", rest);
        }
        return href.to_string();
    }
    // Redirect wrapper with an empty target is a junk result.
    extract_uddg(href)
}

#[cfg(test)]
mod tests {
    use super::{extract_uddg, parse_ddg_html, unwrap_ddg_redirect};

    const SAMPLE: &str = r#"<html><body>
<div class="result">
  <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=aaa">Rust Programming Language</a>
  <a class="result__snippet" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Frust-lang.org%2F&amp;rut=aaa">A language empowering everyone to build reliable software.</a>
</div>
<div class="result">
  <a class="result__a" href="https://direct.example.com/page">Direct link no redirect</a>
</div>
<div class="result">
  <a class="result__a" href="//duckduckgo.com/l/?uddg=&amp;rut=bbb">empty target skipped</a>
</div>
</body></html>"#;

    #[test]
    fn parses_results_unwrapping_redirects() {
        let results = parse_ddg_html(SAMPLE).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Rust Programming Language");
        assert_eq!(results[0].url, "https://rust-lang.org/");
        assert!(results[0].snippet.contains("empowering everyone"));
        assert_eq!(results[0].score, 2.0);
        // Direct (non-redirect) href passes through.
        assert_eq!(results[1].url, "https://direct.example.com/page");
        assert_eq!(results[1].engine, "duckduckgo");
    }

    #[test]
    fn extract_uddg_decodes_percent_encoding() {
        assert_eq!(
            extract_uddg("//duckduckgo.com/l/?uddg=https%3A%2F%2Fa.b%2Fc&rut=x"),
            "https://a.b/c"
        );
        assert_eq!(extract_uddg("https://plain.example.com/x"), "");
    }

    #[test]
    fn unwrap_passthrough_protocol_relative() {
        assert_eq!(
            unwrap_ddg_redirect("//example.com/x"),
            "https://example.com/x"
        );
    }

    /// Firecrawl #4375 parity: a malformed percent escape in one result URL
    /// must not poison the page. `percent_decode_str` leaves malformed escapes
    /// intact (never throws), so the bad URL survives as-is and siblings still parse.
    #[test]
    fn malformed_percent_escape_does_not_poison_the_page() {
        let body = r#"<html><body>
<div class="result">
  <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fok.example%2F&amp;rut=a">Good</a>
</div>
<div class="result">
  <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fbad.example%2F%ZZ&rut=b">Bad escape</a>
</div>
</body></html>"#;
        let results = parse_ddg_html(body).unwrap();
        assert_eq!(results.len(), 2);
        // The malformed escape decodes lossily instead of aborting the page.
        assert_eq!(results[0].url, "https://ok.example/");
        assert!(results[1].url.contains("bad.example"));
    }
}
