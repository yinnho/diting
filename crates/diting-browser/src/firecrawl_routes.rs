//! Drop-in Firecrawl v1/v2 `/search` and `/map` endpoints backed by Diting's
//! local 21-engine meta-search, sitemap parser, and V8 renderer.
//!
//! 100% local / self-hosted single-binary: lets existing Firecrawl SDK clients
//! switch base URLs to Diting for `/v1/scrape`, `/v1/search`, `/v1/map` (and
//! `/v2/*` aliases) without Chromium or any external API key.

use std::collections::HashSet;

use axum::{http::StatusCode, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::render::smart_fetch;
use crate::server::{do_search, is_http_or_https, SearchError};
use crate::{AppError, FetchRequest, OutputFormat, SearchRequest};

const MAX_SEARCH_LIMIT: usize = 20;
const MAX_HYDRATE_RESULTS: usize = 5;
const DEFAULT_MAP_LIMIT: usize = 500;
const MAX_MAP_LIMIT: usize = 5_000;
const MAX_SITEMAP_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHILD_SITEMAPS: usize = 5;

/// Optional per-result scrape settings accepted by Firecrawl `/v1/search`.
#[derive(Debug, Default, Deserialize, Clone)]
pub struct SearchScrapeOptions {
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(
        default = "default_true",
        rename = "onlyMainContent",
        alias = "only_main_content"
    )]
    pub only_main_content: bool,
    #[serde(default, rename = "waitFor", alias = "wait_for")]
    pub wait_for: Option<u64>,
    #[serde(default)]
    pub timeout: Option<u32>,
}

fn default_true() -> bool {
    true
}

fn default_search_limit() -> usize {
    5
}

fn default_map_limit() -> usize {
    DEFAULT_MAP_LIMIT
}

/// Firecrawl `/v1/search` and `/v2/search` request body.
#[derive(Debug, Deserialize)]
pub struct FirecrawlSearchRequest {
    #[serde(alias = "q")]
    pub query: String,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    #[serde(default)]
    pub lang: Option<String>,
    /// Google-style recency filter (`qdr:d`, `qdr:w`, `qdr:m`, `qdr:y`) or
    /// plain (`day`, `week`, `month`, `year`).
    #[serde(default)]
    pub tbs: Option<String>,
    /// Optional explicit Diting engine subset (extension over Firecrawl).
    #[serde(default)]
    pub engines: Vec<String>,
    #[serde(default, rename = "scrapeOptions", alias = "scrape_options")]
    pub scrape_options: Option<SearchScrapeOptions>,
}

/// One search hit in Firecrawl's `data` array.
#[derive(Debug, Serialize)]
pub struct FirecrawlSearchItem {
    pub url: String,
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<crate::html_md::FetchReference>>,
}

#[derive(Debug, Serialize)]
pub struct FirecrawlSearchResponse {
    pub success: bool,
    pub data: Vec<FirecrawlSearchItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Map Firecrawl's `tbs` (`qdr:d`, `qdr:w`, `qdr:m`, `qdr:y`) or plain period
/// to Diting's `SearchRequest::time_range`.
fn map_tbs_to_time_range(tbs: Option<&str>) -> Option<String> {
    let raw = tbs?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "qdr:d" | "qdr:h" | "day" => Some("day".to_string()),
        "qdr:w" | "week" => Some("week".to_string()),
        "qdr:m" | "month" => Some("month".to_string()),
        "qdr:y" | "year" => Some("year".to_string()),
        _ => None,
    }
}

/// Handle `POST /v1/search` and `POST /v2/search`.
pub async fn search_compat_handler(
    Json(req): Json<FirecrawlSearchRequest>,
) -> Result<impl IntoResponse, AppError> {
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(FirecrawlSearchResponse {
                success: false,
                data: Vec::new(),
                error: Some("missing required field 'query'".to_string()),
            }),
        ));
    }
    let limit = req.limit.clamp(1, MAX_SEARCH_LIMIT);
    let search_req = SearchRequest {
        q: query,
        fetch_top: 0,
        categories: "general".to_string(),
        language: req.lang.unwrap_or_else(|| "auto".to_string()),
        max_results: limit,
        max_chars_per: 0,
        wait_secs: 0,
        use_proxy: false,
        engines: req.engines,
        time_range: map_tbs_to_time_range(req.tbs.as_deref()),
    };

    let resp = match do_search(search_req).await {
        Ok(r) => r,
        Err(SearchError::BadRequest(msg)) => {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(FirecrawlSearchResponse {
                    success: false,
                    data: Vec::new(),
                    error: Some(msg),
                }),
            ));
        }
        Err(SearchError::Other(msg)) => {
            return Ok((
                StatusCode::OK,
                Json(FirecrawlSearchResponse {
                    success: false,
                    data: Vec::new(),
                    error: Some(msg),
                }),
            ));
        }
    };

    let opts = req.scrape_options.as_ref();
    let wants_citations = opts.is_some_and(|o| o.formats.iter().any(|f| f == "citations"));
    let wants_markdown =
        wants_citations || opts.is_some_and(|o| o.formats.iter().any(|f| f == "markdown"));
    let wants_html = opts.is_some_and(|o| o.formats.iter().any(|f| f == "html" || f == "rawHtml"));
    let wants_links = opts.is_some_and(|o| o.formats.iter().any(|f| f == "links"));
    let should_hydrate = wants_markdown || wants_html || wants_links;

    let mut items: Vec<FirecrawlSearchItem> = resp
        .results
        .into_iter()
        .take(limit)
        .map(|r| FirecrawlSearchItem {
            url: r.url,
            title: r.title,
            description: r.snippet,
            markdown: None,
            html: None,
            links: None,
            references: None,
        })
        .collect();

    if should_hydrate {
        let hydrate_n = items.len().min(MAX_HYDRATE_RESULTS);
        let only_main = opts.is_none_or(|o| o.only_main_content);
        let wait_secs = opts
            .and_then(|o| o.wait_for)
            .filter(|&w| w > 0)
            .map(|w| w.min(30_000).div_ceil(1000));
        let timeout_ms = opts
            .and_then(|o| o.timeout)
            .filter(|&t| t > 0)
            .map(|t| u64::from(t).min(30_000))
            .or(Some(15_000));
        let need_html = wants_html || wants_links || !only_main;

        let mut handles = Vec::with_capacity(hydrate_n);
        for (idx, item) in items.iter().take(hydrate_n).enumerate() {
            let url = item.url.clone();
            handles.push(tokio::spawn(async move {
                if !is_http_or_https(&url) {
                    return (idx, None);
                }
                if crate::robots::assert_allowed(&url).await.is_err() {
                    return (idx, None);
                }
                let fmt = if need_html {
                    OutputFormat::Html
                } else if wants_citations {
                    OutputFormat::Citations
                } else {
                    OutputFormat::Markdown
                };
                let fetch_req = FetchRequest {
                    url,
                    format: fmt,
                    wait_secs,
                    timeout_ms,
                    max_chars: 0,
                    sanitize: false,
                    reference_links: wants_citations,
                    ..Default::default()
                };
                (idx, smart_fetch(fetch_req).await.ok())
            }));
        }

        for h in handles {
            if let Ok((idx, Some(fresp))) = h.await {
                let item = &mut items[idx];
                if need_html {
                    let base = Url::parse(&fresp.url).ok();
                    if wants_markdown {
                        let stripped = crate::render::strip_non_content(&fresp.content);
                        let raw_md = if only_main {
                            crate::html_md::parse_main_html_filtered(
                                &stripped,
                                base.as_ref(),
                                &[],
                                false,
                            )
                        } else {
                            crate::html_md::parse_html_filtered(
                                &stripped,
                                base.as_ref(),
                                &[],
                                false,
                            )
                        };
                        if wants_citations {
                            let cited = diting_html2md::fold_reference_links(&raw_md);
                            let refs: Vec<crate::html_md::FetchReference> =
                                cited.references.into_iter().map(Into::into).collect();
                            item.markdown = Some(cited.markdown);
                            if !refs.is_empty() {
                                item.references = Some(refs);
                            }
                        } else {
                            item.markdown = Some(raw_md);
                        }
                    }
                    if wants_links {
                        item.links =
                            Some(crate::html_md::extract_links(&fresp.content, base.as_ref()));
                    }
                    if wants_html {
                        item.html = Some(fresp.content);
                    }
                } else {
                    if wants_markdown {
                        item.markdown = Some(fresp.content);
                    }
                    if wants_citations && !fresp.references.is_empty() {
                        item.references = Some(fresp.references);
                    }
                }
            }
        }
    }

    Ok((
        StatusCode::OK,
        Json(FirecrawlSearchResponse {
            success: true,
            data: items,
            error: None,
        }),
    ))
}

/// Firecrawl `/v1/map` and `/v2/map` request body.
#[derive(Debug, Deserialize)]
pub struct FirecrawlMapRequest {
    pub url: String,
    /// Optional case-insensitive substring filter applied to discovered URLs.
    #[serde(default)]
    pub search: Option<String>,
    /// Skip `robots.txt` / `/sitemap.xml` discovery when true.
    #[serde(default, rename = "ignoreSitemap", alias = "ignore_sitemap")]
    pub ignore_sitemap: bool,
    /// Discover URLs from sitemaps only without scraping the seed page.
    #[serde(default, rename = "sitemapOnly", alias = "sitemap_only")]
    pub sitemap_only: bool,
    /// Include subdomains of the seed host (default false = exact host).
    #[serde(default, rename = "includeSubdomains", alias = "include_subdomains")]
    pub include_subdomains: bool,
    /// Maximum URLs to return (default 500, capped at 5000).
    #[serde(default = "default_map_limit")]
    pub limit: usize,
    /// Overall budget in milliseconds (default 15000, max 60000).
    #[serde(default)]
    pub timeout: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct FirecrawlMapResponse {
    pub success: bool,
    pub links: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Handle `POST /v1/map` and `POST /v2/map`.
pub async fn map_compat_handler(
    Json(req): Json<FirecrawlMapRequest>,
) -> Result<impl IntoResponse, AppError> {
    if !is_http_or_https(&req.url) {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(FirecrawlMapResponse {
                success: false,
                links: Vec::new(),
                error: Some("unsupported url scheme: only http and https are allowed".to_string()),
            }),
        ));
    }
    let Ok(seed) = Url::parse(req.url.trim()) else {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(FirecrawlMapResponse {
                success: false,
                links: Vec::new(),
                error: Some("invalid url".to_string()),
            }),
        ));
    };
    let Some(seed_host) = seed.host_str().map(str::to_ascii_lowercase) else {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(FirecrawlMapResponse {
                success: false,
                links: Vec::new(),
                error: Some("url has no host".to_string()),
            }),
        ));
    };
    crate::robots::assert_allowed(seed.as_str())
        .await
        .map_err(AppError::Forbidden)?;
    crate::rate::check_domain(seed.as_str()).map_err(AppError::TooManyRequests)?;

    let limit = req.limit.clamp(1, MAX_MAP_LIMIT);
    let budget_ms = req
        .timeout
        .filter(|&t| t > 0)
        .map(|t| u64::from(t).min(60_000))
        .unwrap_or(15_000);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(budget_ms);

    let mut discovered: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. Sitemap discovery (`robots.txt` Sitemap: directives + `/sitemap.xml`).
    if !req.ignore_sitemap && tokio::time::Instant::now() < deadline {
        let mut sitemap_urls = discover_sitemaps_from_robots(&seed, deadline).await;
        if let Ok(default_sm) = seed.join("/sitemap.xml") {
            let s = default_sm.to_string();
            if !sitemap_urls.contains(&s) {
                sitemap_urls.push(s);
            }
        }
        let mut visited_sitemaps: HashSet<String> = HashSet::new();
        let mut child_queue: Vec<String> = Vec::new();
        for sm_url in sitemap_urls.into_iter().take(MAX_CHILD_SITEMAPS) {
            if tokio::time::Instant::now() >= deadline || discovered.len() >= limit {
                break;
            }
            if !visited_sitemaps.insert(sm_url.clone()) {
                continue;
            }
            if !url_in_scope(&sm_url, &seed_host, req.include_subdomains)
                || crate::robots::assert_allowed(&sm_url).await.is_err()
                || crate::rate::check_domain(&sm_url).is_err()
            {
                continue;
            }
            if let Some(xml) = fetch_small_text(&sm_url, deadline).await {
                let (locs, children) = parse_sitemap_locs(&xml);
                for loc in locs {
                    push_in_scope(
                        &loc,
                        &seed_host,
                        req.include_subdomains,
                        &mut seen,
                        &mut discovered,
                    );
                }
                for child in children {
                    if child_queue.len() < MAX_CHILD_SITEMAPS {
                        child_queue.push(child);
                    }
                }
            }
        }
        for child_sm in child_queue {
            if tokio::time::Instant::now() >= deadline || discovered.len() >= limit {
                break;
            }
            if !visited_sitemaps.insert(child_sm.clone()) {
                continue;
            }
            if !url_in_scope(&child_sm, &seed_host, req.include_subdomains)
                || crate::robots::assert_allowed(&child_sm).await.is_err()
                || crate::rate::check_domain(&child_sm).is_err()
            {
                continue;
            }
            if let Some(xml) = fetch_small_text(&child_sm, deadline).await {
                let (locs, _) = parse_sitemap_locs(&xml);
                for loc in locs {
                    push_in_scope(
                        &loc,
                        &seed_host,
                        req.include_subdomains,
                        &mut seen,
                        &mut discovered,
                    );
                }
            }
        }
    }

    // 2. Seed page HTML link extraction (runs V8 automatically on SPA shells).
    if !req.sitemap_only && tokio::time::Instant::now() < deadline {
        let rem_ms = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis() as u64;
        let fetch_req = FetchRequest {
            url: seed.to_string(),
            format: OutputFormat::Html,
            timeout_ms: Some(rem_ms.max(1_000)),
            max_chars: 0,
            sanitize: false,
            ..Default::default()
        };
        if let Ok(resp) = smart_fetch(fetch_req).await {
            let base = Url::parse(&resp.url).ok().unwrap_or_else(|| seed.clone());
            push_in_scope(
                base.as_str(),
                &seed_host,
                req.include_subdomains,
                &mut seen,
                &mut discovered,
            );
            for link in crate::html_md::extract_links(&resp.content, Some(&base)) {
                push_in_scope(
                    &link,
                    &seed_host,
                    req.include_subdomains,
                    &mut seen,
                    &mut discovered,
                );
            }
        }
    }

    // 3. Optional substring search filter + relevance sort.
    if let Some(needle) = req
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let q = needle.to_ascii_lowercase();
        discovered.retain(|u| u.to_ascii_lowercase().contains(&q));
        discovered.sort_by_key(|u| {
            let path_hit = Url::parse(u)
                .ok()
                .is_some_and(|p| p.path().to_ascii_lowercase().contains(&q));
            (!path_hit, u.len())
        });
    }
    discovered.truncate(limit);

    Ok((
        StatusCode::OK,
        Json(FirecrawlMapResponse {
            success: true,
            links: discovered,
            error: None,
        }),
    ))
}

fn push_in_scope(
    raw: &str,
    seed_host: &str,
    include_subdomains: bool,
    seen: &mut HashSet<String>,
    discovered: &mut Vec<String>,
) {
    if discovered.len() >= MAX_MAP_LIMIT {
        return;
    }
    let Ok(mut u) = Url::parse(raw.trim()) else {
        return;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return;
    }
    let Some(host) = u.host_str().map(str::to_ascii_lowercase) else {
        return;
    };
    if !host_matches(&host, seed_host, include_subdomains) {
        return;
    }
    u.set_fragment(None);
    let s = u.to_string();
    if seen.insert(s.clone()) {
        discovered.push(s);
    }
}

fn host_matches(host: &str, seed_host: &str, include_subdomains: bool) -> bool {
    if host == seed_host {
        return true;
    }
    if !include_subdomains {
        return false;
    }
    host.strip_suffix(seed_host)
        .is_some_and(|prefix| prefix.ends_with('.'))
}

fn url_in_scope(raw: &str, seed_host: &str, include_subdomains: bool) -> bool {
    let Ok(u) = Url::parse(raw.trim()) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    u.host_str()
        .map(str::to_ascii_lowercase)
        .is_some_and(|h| host_matches(&h, seed_host, include_subdomains))
}

async fn discover_sitemaps_from_robots(seed: &Url, deadline: tokio::time::Instant) -> Vec<String> {
    let Ok(robots_url) = seed.join("/robots.txt") else {
        return Vec::new();
    };
    let Some(body) = fetch_small_text(robots_url.as_str(), deadline).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Sitemap:")
            .or_else(|| trimmed.strip_prefix("sitemap:"))
        {
            let candidate = rest.trim();
            if is_http_or_https(candidate) && !out.iter().any(|x| x == candidate) {
                out.push(candidate.to_string());
            }
        }
    }
    out
}

async fn fetch_small_text(url: &str, deadline: tokio::time::Instant) -> Option<String> {
    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
    if rem.is_zero() {
        return None;
    }
    let timeout = rem.min(std::time::Duration::from_secs(4));
    let parsed = Url::parse(url).ok()?;
    let client = diting::diting_net::HttpClient::new();
    let mut stream = tokio::time::timeout(
        timeout,
        client.fetch_stream_with_redirects(&parsed, None, 5, true, false),
    )
    .await
    .ok()?
    .ok()?;
    if stream.response.status().as_u16() >= 400 {
        return None;
    }
    let mut body = Vec::new();
    loop {
        let rem_chunk = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem_chunk.is_zero() {
            return None;
        }
        let chunk_opt = tokio::time::timeout(
            rem_chunk.min(std::time::Duration::from_secs(4)),
            stream.response.chunk(),
        )
        .await
        .ok()?
        .ok()?;
        let Some(chunk) = chunk_opt else {
            break;
        };
        if body.len().saturating_add(chunk.len()) > MAX_SITEMAP_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(String::from_utf8_lossy(&body).into_owned())
}

/// Parse `<loc>...</loc>` entries from a standard XML sitemap or sitemap index.
/// Returns `(page_urls, child_sitemap_urls)`.
pub(crate) fn parse_sitemap_locs(xml: &str) -> (Vec<String>, Vec<String>) {
    let lower = xml.to_ascii_lowercase();
    let is_index = lower.contains("<sitemapindex");
    let mut locs = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel_open) = lower[cursor..].find("<loc") {
        let open_pos = cursor + rel_open;
        let Some(gt_rel) = lower[open_pos..].find('>') else {
            break;
        };
        let content_start = open_pos + gt_rel + 1;
        let Some(close_rel) = lower[content_start..].find("</loc>") else {
            break;
        };
        let raw = xml[content_start..content_start + close_rel]
            .trim()
            .trim_start_matches("<![CDATA[")
            .trim_end_matches("]]>")
            .trim()
            .replace("&amp;", "&");
        if is_http_or_https(&raw) {
            locs.push(raw);
        }
        cursor = content_start + close_rel + "</loc>".len();
    }
    if is_index {
        (Vec::new(), locs)
    } else {
        (locs, Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tbs_maps_to_search_time_range() {
        assert_eq!(map_tbs_to_time_range(Some("qdr:d")).as_deref(), Some("day"));
        assert_eq!(
            map_tbs_to_time_range(Some("qdr:w")).as_deref(),
            Some("week")
        );
        assert_eq!(
            map_tbs_to_time_range(Some("qdr:m")).as_deref(),
            Some("month")
        );
        assert_eq!(
            map_tbs_to_time_range(Some("qdr:y")).as_deref(),
            Some("year")
        );
        assert_eq!(
            map_tbs_to_time_range(Some("month")).as_deref(),
            Some("month")
        );
        assert_eq!(map_tbs_to_time_range(Some("bogus")), None);
    }

    #[test]
    fn host_scope_exact_vs_subdomains() {
        assert!(host_matches("example.com", "example.com", false));
        assert!(!host_matches("docs.example.com", "example.com", false));
        assert!(host_matches("docs.example.com", "example.com", true));
        assert!(!host_matches("notexample.com", "example.com", true));
    }

    #[test]
    fn sitemap_parser_handles_urlset_and_sitemapindex() {
        let urlset = r#"<?xml version="1.0"?>
            <urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
              <url><loc>https://example.com/a?x=1&amp;y=2</loc></url>
              <url><loc><![CDATA[https://example.com/b]]></loc></url>
              <url><loc>file:///etc/passwd</loc></url>
            </urlset>"#;
        let (pages, children) = parse_sitemap_locs(urlset);
        assert_eq!(
            pages,
            vec!["https://example.com/a?x=1&y=2", "https://example.com/b"]
        );
        assert!(children.is_empty());

        let index = r#"<sitemapindex><sitemap><loc>https://example.com/s1.xml</loc></sitemap></sitemapindex>"#;
        let (pages2, children2) = parse_sitemap_locs(index);
        assert!(pages2.is_empty());
        assert_eq!(children2, vec!["https://example.com/s1.xml"]);
    }
}
