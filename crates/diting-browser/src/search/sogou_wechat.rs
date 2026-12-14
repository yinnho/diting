use std::time::Duration;

use async_trait::async_trait;

use super::{RawSearchResult, SearchEngine, SearchEngineError, SearchParams};

/// Sogou WeChat search engine. Searches WeChat public account articles.
///
/// One client for BOTH search and /link redirect resolution (the shared
/// Chrome-emulating search client; real results in the 11-08 live check).
/// The old stealth client sometimes tripped /link's antispider with its
/// auto-injected sec-ch-ua/sec-fetch headers — if that returns,
/// `.default_headers(false)` drops them while keeping the handshake.
pub struct SogouWechatEngine {
    plain_client: diting::diting_net::wire::Client,
}

impl SogouWechatEngine {
    pub fn new() -> Self {
        SogouWechatEngine {
            plain_client: super::build_plain_client(10),
        }
    }
}

#[async_trait]
impl SearchEngine for SogouWechatEngine {
    fn name(&self) -> &str {
        "sogou_wechat"
    }

    fn categories(&self) -> &[&str] {
        &["general", "news"]
    }

    fn base_captcha_suspend(&self) -> Duration {
        Duration::from_secs(3600)
    }

    async fn search(
        &self,
        query: &str,
        params: SearchParams,
    ) -> Result<Vec<RawSearchResult>, SearchEngineError> {
        search_and_resolve(&self.plain_client, query, params.pageno).await
    }
}

/// Strict host+path check for Sogou WeChat `/link` redirect URLs so untrusted
/// HTML cannot trick the resolver into sending Sogou session cookies to an
/// arbitrary or private host containing `weixin.sogou.com/link` in its path/query.
fn is_sogou_wechat_link(raw: &str) -> bool {
    url::Url::parse(raw)
        .map(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case("weixin.sogou.com"))
                && u.path() == "/link"
        })
        .unwrap_or(false)
}

/// Strict HTTP(S) host check for resolved WeChat article URLs (`mp.weixin.qq.com`
/// or `*.weixin.qq.com`), preventing `javascript:` / `file:` / attacker URLs
/// carrying `mp.weixin.qq.com` as a substring from being adopted.
fn is_weixin_article_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .map(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.host_str().is_some_and(|h| {
                    h.eq_ignore_ascii_case("mp.weixin.qq.com")
                        || h.eq_ignore_ascii_case("weixin.qq.com")
                        || h.to_ascii_lowercase().ends_with(".weixin.qq.com")
                })
        })
        .unwrap_or(false)
}

/// Search weixin.sogou.com and resolve /link redirect URLs.
/// Returns Err(Captcha) when CAPTCHA is detected, so the engine gets suspended.
async fn search_and_resolve(
    plain_client: &diting::diting_net::wire::Client,
    query: &str,
    pageno: usize,
) -> Result<Vec<RawSearchResult>, SearchEngineError> {
    let search_url = format!(
        "https://weixin.sogou.com/weixin?type=2&query={}&page={}&ie=utf8",
        urlencoding::encode(query),
        pageno,
    );

    // Step 1: Search, collect cookies.
    let resp = match plain_client
        .get(&search_url)
        .header("User-Agent", diting::chrome_target::UA_DEFAULT)
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("sogou_wechat: search failed: {}", e);
            return Err(SearchEngineError::Transient(format!(
                "search request failed: {}",
                e
            )));
        }
    };

    // Collect cookies from Set-Cookie headers.
    let mut cookies: Vec<String> = Vec::new();
    for val in resp.headers().get_all("set-cookie") {
        if let Ok(s) = val.to_str() {
            if let Some(pair) = s.split(';').next() {
                let trimmed = pair.trim();
                if !trimmed.is_empty() {
                    cookies.push(trimmed.to_string());
                }
            }
        }
    }
    let cookie_header = cookies.join("; ");
    tracing::debug!(
        "sogou_wechat: search cookies: '{}' len={}",
        cookie_header,
        cookie_header.len()
    );

    let html = match super::read_search_text(resp).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("sogou_wechat: search read body failed: {:?}", e);
            return Err(e);
        }
    };

    // Check for CAPTCHA.
    if html.contains("antispider") || html.contains("用户频率限制") {
        tracing::warn!("sogou_wechat: search hit CAPTCHA");
        return Err(SearchEngineError::Captcha {
            url: search_url.clone(),
            captcha_type: Some(crate::captcha::CaptchaType::SliderCaptcha),
        });
    }

    // Step 2: Parse search results.
    let mut results = match parse_sogou_wechat_html(&html) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("sogou_wechat: parse failed: {:?}", e);
            return Err(SearchEngineError::Transient(format!(
                "parse failed: {:?}",
                e
            )));
        }
    };

    if results.is_empty() {
        return Ok(results);
    }

    // Step 3: Resolve /link redirect URLs (bounded at 20 hops per page).
    for result in results.iter_mut().take(20) {
        if !is_sogou_wechat_link(&result.url) {
            continue;
        }

        let mut req = plain_client
            .get(&result.url)
            .header("User-Agent", diting::chrome_target::UA_DEFAULT)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
            .header("Referer", &search_url);

        if !cookie_header.is_empty() {
            req = req.header("Cookie", &cookie_header);
        }

        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_redirection() {
                    if let Some(location) = resp.headers().get("location") {
                        let loc = location.to_str().unwrap_or("");
                        if loc.contains("/antispider") {
                            tracing::debug!("sogou_wechat: /link hit antispider");
                        } else if is_weixin_article_url(loc) {
                            tracing::debug!("sogou_wechat: resolved {} -> {}", result.url, loc);
                            result.url = loc.to_string();
                        } else if let Ok(hop_url) = url::Url::parse(loc) {
                            // Follow one more SSRF-validated HTTP(S) hop.
                            if matches!(hop_url.scheme(), "http" | "https")
                                && diting::diting_net::client::validate_url(&hop_url, false).is_ok()
                            {
                                if let Ok(next) = plain_client
                                    .get(hop_url.as_str())
                                    .header("User-Agent", diting::chrome_target::UA_DEFAULT)
                                    .send()
                                    .await
                                {
                                    if next.status().is_redirection() {
                                        if let Some(loc2) = next.headers().get("location") {
                                            let loc2_str = loc2.to_str().unwrap_or("");
                                            if is_weixin_article_url(loc2_str) {
                                                tracing::debug!(
                                                    "sogou_wechat: resolved {} -> {}",
                                                    result.url,
                                                    loc2_str
                                                );
                                                result.url = loc2_str.to_string();
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if status.is_success() {
                    // 200 with HTML — might contain meta/JS redirect.
                    if let Ok(body) = super::read_search_text(resp).await {
                        if let Some(real_url) = extract_weixin_url_from_html(&body) {
                            tracing::debug!(
                                "sogou_wechat: resolved (200) {} -> {}",
                                result.url,
                                real_url
                            );
                            result.url = real_url;
                        }
                    }
                }
            }
            Err(e) => {
                tracing::debug!("sogou_wechat: /link resolve failed: {}", e);
            }
        }
    }

    Ok(results)
}

/// Extract mp.weixin.qq.com
fn extract_weixin_url_from_html(html: &str) -> Option<String> {
    // Strategy 1: Collect JS string concatenation fragments.
    // Look for patterns like: url += '...';  or url = '...';
    // The variable is named "url" and is built up with += assignments.
    let mut fragments: Vec<String> = Vec::new();
    for line in html.lines() {
        let trimmed = line.trim();
        // Match: url += '...' or url += "..."
        // Also match: url = '...' or url = "..."
        if trimmed.starts_with("url +=") || trimmed.starts_with("url=") {
            let rest = trimmed
                .strip_prefix("url +=")
                .or_else(|| trimmed.strip_prefix("url="))?
                .trim();
            // Extract the string between quotes.
            if let Some(content) = extract_quoted_string(rest) {
                fragments.push(content);
            }
        }
    }
    if !fragments.is_empty() {
        let full_url: String = fragments.join("");
        if is_weixin_article_url(&full_url) {
            tracing::debug!(
                "sogou_wechat: reconstructed URL from {} fragments: {}",
                fragments.len(),
                full_url
            );
            return Some(full_url);
        }
    }

    // Strategy 2: Look for meta refresh.
    if let Some(start) = html.find("url=") {
        let rest = &html[start + 4..];
        let end = rest.find(['"', '\'', ';', ' ']).unwrap_or(rest.len());
        let url = &rest[..end];
        if is_weixin_article_url(url) {
            return Some(url.to_string());
        }
    }

    // Strategy 3: Look for location.href or window.location in JS.
    for pattern in &[
        "location.href=\"",
        "location.href='",
        "location=\"",
        "location='",
        "window.location=\"",
        "window.location='",
    ] {
        if let Some(start) = html.find(pattern) {
            let rest = &html[start + pattern.len()..];
            let end = rest.find(['"', '\'']).unwrap_or(rest.len());
            let url = &rest[..end];
            if is_weixin_article_url(url) {
                return Some(url.to_string());
            }
        }
    }

    // Strategy 4: Look for any mp.weixin.qq.com or weixin.qq in the HTML
    // (handles cases where the URL is partially split but still visible).
    if let Some(pos) = html.find("weixin.qq") {
        // Walk backwards to find "http".
        let before = &html[..pos];
        let proto_start = before.rfind("http").unwrap_or(0);
        let url_start = &html[proto_start..];
        // Find the end of the URL.
        let end = url_start
            .find(['"', '\'', '<', ' ', '\\', '\n'])
            .unwrap_or(url_start.len());
        let url = &url_start[..end];
        if is_weixin_article_url(url) {
            return Some(url.to_string());
        }
    }

    None
}

/// Extract the content of
fn extract_quoted_string(s: &str) -> Option<String> {
    let s = s.trim_start();
    let q = match s.chars().next()? {
        '\'' => '\'',
        '"' => '"',
        _ => return None,
    };
    let rest = s.strip_prefix(q)?;
    let end = rest.find(q)?;
    Some(rest[..end].to_string())
}

/// Parse Sogou WeChat HTML search results.
fn parse_sogou_wechat_html(html: &str) -> Result<Vec<RawSearchResult>, SearchEngineError> {
    let document = crate::htmlq::Html::parse_document(html);

    // Results are <li> elements with id starting with "sogou_vr_".
    let item_selector = crate::htmlq::Selector::parse("li[id^=\"sogou_vr_\"]")
        .map_err(|e| SearchEngineError::Transient(format!("selector parse: {e}")))?;

    let items: Vec<_> = document.select(&item_selector).collect();
    let total = items.len().max(1) as f64;
    let mut results = Vec::new();

    for (i, item) in items.iter().enumerate() {
        let title = extract_title(item);
        let url = extract_url(item);
        let snippet = extract_snippet(item);

        if title.is_empty() || url.is_empty() {
            continue;
        }

        results.push(RawSearchResult {
            title,
            url,
            snippet,
            engine: "sogou_wechat".to_string(),
            score: total - i as f64,
            cookies: vec![], // Intentionally empty: the sogou /link fetch
            // resolves inside search() with its own session; the result URL
            // itself is a mp.weixin.qq.com link that wants no sogou cookies.
            js_extract_result: None,
            image: None,
        });
    }

    Ok(results)
}

fn extract_title(item: &crate::htmlq::ElementRef) -> String {
    let selector = match crate::htmlq::Selector::parse("h3 a") {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    item.select(&selector)
        .next()
        .map(|el| el.text().collect::<String>())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn extract_url(item: &crate::htmlq::ElementRef) -> String {
    let selector = match crate::htmlq::Selector::parse("h3 a") {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    let href = item
        .select(&selector)
        .next()
        .and_then(|el| el.value().attr("href"))
        .unwrap_or("")
        .to_string();

    if href.starts_with("/link?url=") {
        format!("https://weixin.sogou.com{}", href)
    } else {
        href
    }
}

fn extract_snippet(item: &crate::htmlq::ElementRef) -> String {
    // Try p.txt-info first.
    let selectors = ["p.txt-info", "p[class^=\"txt-info\"]", "div.txt-box p"];
    for sel_str in &selectors {
        if let Ok(sel) = crate::htmlq::Selector::parse(sel_str) {
            if let Some(el) = item.select(&sel).next() {
                let text: String = el.text().collect();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round45_sogou_wechat_link_and_article_url_reject_ssrf_substrings() {
        assert!(is_sogou_wechat_link(
            "https://weixin.sogou.com/link?url=abc"
        ));
        assert!(!is_sogou_wechat_link(
            "http://127.0.0.1:8080/internal?q=weixin.sogou.com/link"
        ));
        assert!(!is_sogou_wechat_link(
            "https://evil.example/weixin.sogou.com/link"
        ));
        assert!(!is_sogou_wechat_link("file:///weixin.sogou.com/link"));

        assert!(is_weixin_article_url("https://mp.weixin.qq.com/s/abc"));
        assert!(!is_weixin_article_url(
            "javascript:alert('mp.weixin.qq.com')"
        ));
        assert!(!is_weixin_article_url(
            "https://attacker.example/?x=mp.weixin.qq.com"
        ));
    }
}
