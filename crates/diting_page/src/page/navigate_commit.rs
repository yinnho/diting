//! Single-hop document fetch, commit, stylesheet expansion, and parser-park
//! handoff split out of `page/navigate.rs`.

use diting_dom::{parse_html, parse_xml_with_error_doc, DomTree};
use url::Url;

use super::load::{decode_data_uri, subresource_allowed};
use super::navigate::{plain_text_document, renders_as_text_document};
use super::{Page, PageError};
use crate::lifecycle::LifecycleState;

/// Document base for a commit-time stylesheet. The first `<base href>` in
/// the parse tree, resolved against the document URL; otherwise the
/// document URL. These sheets are fetched before the JS realm owns the
/// DOM, so this reads the parse tree directly — the same rule as
/// [`Page::resolve_base_url`].
fn stylesheet_base(doc_url: &Url, dom: &DomTree) -> Url {
    // Tag walk, not `base[href]`: the attribute form does not match on this
    // parse tree, so a present <base href="/"> was ignored and the sheet
    // was joined against the document path.
    let href = dom
        .query_selector_all("base")
        .ok()
        .into_iter()
        .flatten()
        .find_map(|nid| {
            dom.get_node(nid).and_then(|n| {
                n.get_attribute("href")
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
            })
        });
    match href {
        Some(href) => doc_url.join(&href).unwrap_or_else(|_| doc_url.clone()),
        None => doc_url.clone(),
    }
}

type CssHandleItem = (
    String,
    Option<diting_net::Response>,
    f64,
    f64,
    bool,
    bool,
    Option<(String, String)>,
    bool,
);

struct CommitPrefetchHandles {
    sheet_base: Url,
    css_handles: Vec<tokio::task::JoinHandle<Option<CssHandleItem>>>,
    inline_import_handles: Vec<tokio::task::JoinHandle<Option<(String, String)>>>,
    pre_rejected_css_urls: Vec<String>,
    imported_css_log: super::load::ImportedCssLog,
}

impl Page {
    /// Phase 1 of [`Self::navigate_single`]: fetch the document response over
    /// `data:`, `POST`, prefetched cache, or `GET`, recording failure events
    /// and enforcing the CN geo-redirect guard.
    async fn fetch_navigation_response(
        &mut self,
        url: &Url,
        url_str: &str,
        method: &str,
        body: &str,
    ) -> Result<diting_net::Response, PageError> {
        let response = if url.scheme() == "data" {
            let content_type = url
                .as_str()
                .strip_prefix("data:")
                .and_then(|s| s.split(',').next())
                .unwrap_or("text/html")
                .split(';')
                .next()
                .unwrap_or("text/html")
                .to_string();
            let body_bytes = decode_data_uri(url_str).unwrap_or_default();
            let mut headers = std::collections::HashMap::new();
            headers.insert("content-type".to_string(), content_type);
            Ok(diting_net::Response {
                url: url.clone(),
                status: 200,
                headers,
                body: body_bytes,
                redirected_from: Vec::new(),
                redirect_hops: Vec::new(),
                request_headers: std::collections::HashMap::new(),
                from_cache: false,
                via_proxy: false,
            })
        } else if url.scheme() == "blob" {
            let entry = self
                .context
                .origin_ctx
                .blobs
                .get(url.as_str())
                .ok_or_else(|| diting_net::NetError::Transport {
                    kind: diting_net::NetFailure::Aborted,
                    message: "net::ERR_FILE_NOT_FOUND".to_string(),
                })?;
            let ct = if entry.mime.trim().is_empty() {
                "text/html".to_string()
            } else {
                entry.mime.clone()
            };
            let mut headers = std::collections::HashMap::new();
            headers.insert("content-type".to_string(), ct);
            Ok(diting_net::Response {
                url: url.clone(),
                status: 200,
                headers,
                body: entry.bytes.to_vec(),
                redirected_from: Vec::new(),
                redirect_hops: Vec::new(),
                request_headers: std::collections::HashMap::new(),
                from_cache: false,
                via_proxy: false,
            })
        } else if let Some(boundary) = method.strip_prefix("POST_MULTIPART:") {
            if boundary.is_empty()
                || boundary
                    .bytes()
                    .any(|b| b <= 0x20 || b == 0x7f || b == b'"' || b == b';')
            {
                return Err(PageError::InvalidUrl(
                    "invalid multipart boundary".to_string(),
                ));
            }
            let raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body)
                .unwrap_or_else(|_| body.as_bytes().to_vec());
            let content_type = format!("multipart/form-data; boundary={boundary}");
            if self.intercept_tx.is_some() {
                self.fetch_document_with_method(
                    url,
                    diting_net::wire::Method::POST,
                    Some(raw),
                    Some(&content_type),
                )
                .await
            } else {
                let staged_referrer = self.facts().referrer();
                let doc_referrer = if !staged_referrer.is_empty() {
                    Some(staged_referrer)
                } else {
                    self.url
                        .as_ref()
                        .filter(|u| matches!(u.scheme(), "http" | "https"))
                        .map(|u| u.to_string())
                        .or_else(|| Some(url.to_string()))
                };
                self.http_client
                    .post_body_with_content_type_and_callbacks(
                        url,
                        raw,
                        &content_type,
                        Some(&self.callbacks),
                        diting_net::ResourceType::Document,
                        doc_referrer.as_deref(),
                    )
                    .await
            }
        } else if method == "POST" || method == "POST_TEXT_PLAIN" {
            let ct = if method == "POST_TEXT_PLAIN" {
                "text/plain"
            } else {
                "application/x-www-form-urlencoded"
            };
            if self.intercept_tx.is_some() {
                self.fetch_document_with_method(
                    url,
                    diting_net::wire::Method::POST,
                    Some(body.as_bytes().to_vec()),
                    Some(ct),
                )
                .await
            } else {
                let staged_referrer = self.facts().referrer();
                let doc_referrer = if !staged_referrer.is_empty() {
                    Some(staged_referrer)
                } else {
                    self.url
                        .as_ref()
                        .filter(|u| matches!(u.scheme(), "http" | "https"))
                        .map(|u| u.to_string())
                        .or_else(|| Some(url.to_string()))
                };
                self.http_client
                    .post_body_with_content_type_and_callbacks(
                        url,
                        body.as_bytes().to_vec(),
                        ct,
                        Some(&self.callbacks),
                        diting_net::ResourceType::Document,
                        doc_referrer.as_deref(),
                    )
                    .await
            }
        } else if matches!(method, "GET" | "GET_PUSH" | "GET_REPLACE" | "GET_TRAVERSE")
            && self
                .prefetched_document
                .as_ref()
                .is_some_and(|(u, _)| u == url.as_str() || Url::parse(u).ok().as_ref() == Some(url))
        {
            let (_, prefetched) = self.prefetched_document.take().unwrap();
            self.subresource_transport()
                .notify_observers(url, diting_net::ResourceType::Document, &prefetched)
                .await;
            Ok(prefetched)
        } else {
            self.fetch_document(url).await
        }
        .map_err(|e| {
            self.lifecycle = LifecycleState::Failed;
            let log_method = if method.starts_with("POST_MULTIPART:") || method == "POST_TEXT_PLAIN"
            {
                "POST"
            } else if matches!(method, "GET_REPLACE" | "GET_TRAVERSE") {
                "GET"
            } else {
                method
            };
            self.record_failed_network_event(
                url.as_str(),
                log_method,
                "Document",
                e.to_string(),
                e.failure(),
            );
            if (method == "POST" || method == "POST_TEXT_PLAIN") && !body.is_empty() {
                if let Some(row) = self.network_events.last_mut() {
                    row.post_data = Some(body.to_string());
                }
            }
            let failed_hops = self.http_client.take_last_failed_redirects();
            if let Some(last_url) = failed_hops.last().map(|h| h.url.clone()) {
                self.fill_redirect_trail(last_url, failed_hops);
            }
            PageError::from(e)
        })?;
        self.nav_progress.note_doc_received(response.via_proxy);
        if self.abort_on_cn_geo_redirect
            && !response.via_proxy
            && diting_env::routing::is_cn_geo_redirect(url.as_str(), response.url.as_str())
        {
            let mut redirect_chain: Vec<String> = response
                .redirected_from
                .iter()
                .map(ToString::to_string)
                .collect();
            redirect_chain.push(response.url.to_string());
            self.lifecycle = LifecycleState::Failed;
            return Err(PageError::CnGeoRedirect {
                requested: url.to_string(),
                landed: response.url.to_string(),
                redirect_chain,
            });
        }
        Ok(response)
    }

    /// Phase 3 of [`Self::navigate_single`]: scan `<link rel=stylesheet>`,
    /// inline `<style>@import</style>`, and preloadable scripts, then spawn
    /// bounded parallel subresource tasks while the JS realm initializes.
    fn spawn_commit_stylesheet_and_script_prefetches(
        &mut self,
        dom: &DomTree,
        response: &diting_net::Response,
        doc_csp: &diting_js::security::CspPolicyList,
        encoding_name: &'static str,
        nav_deadline: tokio::time::Instant,
    ) -> CommitPrefetchHandles {
        type StylesheetLinkSpec = (String, Option<String>, Option<String>, Option<String>, bool);
        let (media_vp, media_type, media_overrides) = self.media_eval_environment();
        let stylesheet_links: Vec<StylesheetLinkSpec> = if self.disable_css {
            Vec::new()
        } else {
            dom.query_selector_all("link")
                .unwrap_or_default()
                .iter()
                .filter_map(|&nid| {
                    let node = dom.get_node(nid)?;
                    let rel = node.get_attribute("rel")?;
                    let mut has_stylesheet = false;
                    let mut has_alternate = false;
                    for tok in rel.split_ascii_whitespace() {
                        if tok.eq_ignore_ascii_case("stylesheet") {
                            has_stylesheet = true;
                        } else if tok.eq_ignore_ascii_case("alternate") {
                            has_alternate = true;
                        }
                    }
                    if !has_stylesheet || has_alternate || node.get_attribute("disabled").is_some()
                    {
                        return None;
                    }
                    let media_matches = match node.get_attribute("media") {
                        Some(media) => {
                            let trimmed = media.trim();
                            trimmed.is_empty()
                                || diting_js::media_query_applies_with(
                                    trimmed,
                                    media_vp,
                                    media_type,
                                    &media_overrides,
                                )
                        }
                        None => true,
                    };
                    if !media_matches {
                        return None;
                    }
                    let mut in_head = false;
                    let mut cur = node.parent;
                    while let Some(pid) = cur {
                        if let Some(p) = dom.get_node(pid) {
                            if p.as_element()
                                .is_some_and(|n| str::eq_ignore_ascii_case(&n.local, "head"))
                            {
                                in_head = true;
                                break;
                            }
                            cur = p.parent;
                        } else {
                            break;
                        }
                    }
                    // HTML §4.11.6: a document only allows adding render-blocking
                    // elements while it has no `<body>` element, so `<link>` inside
                    // `<body>` (even with `blocking="render"`) is `"non-blocking"`.
                    Some((
                        node.get_attribute("href")?.to_string(),
                        dom.effective_nonce(nid),
                        node.get_attribute("integrity").map(str::to_string),
                        node.get_attribute("crossorigin").map(str::to_string),
                        in_head,
                    ))
                })
                .collect()
        };

        let sheet_base = stylesheet_base(&response.url, dom);
        let mut css_fetch_urls: Vec<(String, diting_net::ResourceType)> = Vec::new();
        let mut seen_css_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut css_sec_meta: std::collections::HashMap<
            String,
            (Option<String>, Option<String>, bool),
        > = std::collections::HashMap::new();
        let mut pre_rejected_css_urls: Vec<String> = Vec::new();
        const MAX_STYLESHEET_LINKS: usize = 256;
        for (href, nonce, integrity, crossorigin, is_render_blocking) in &stylesheet_links {
            if css_fetch_urls.len() >= MAX_STYLESHEET_LINKS {
                break;
            }
            let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                href.clone()
            } else {
                sheet_base
                    .join(href)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| href.clone())
            };
            if !subresource_allowed(Some(&response.url), &full_url) {
                tracing::warn!(
                    "blocking cross-scheme <link rel=stylesheet href>: page={} href={}",
                    response.url,
                    full_url,
                );
                continue;
            }
            if self.url_blocked(&full_url) {
                tracing::info!("Blocked stylesheet by Network.setBlockedURLs: {}", full_url);
                continue;
            }
            if !doc_csp.is_empty() {
                let allowed = Url::parse(&full_url).ok().is_some_and(|u| {
                    doc_csp.allows_external_style(Some(&response.url), &u, nonce.as_deref())
                });
                if !allowed {
                    tracing::info!("Blocked stylesheet by CSP: {}", full_url);
                    pre_rejected_css_urls.push(full_url);
                    continue;
                }
            }
            css_sec_meta
                .entry(full_url.clone())
                .and_modify(|e| {
                    if *is_render_blocking {
                        e.2 = true;
                    }
                })
                .or_insert_with(|| (integrity.clone(), crossorigin.clone(), *is_render_blocking));
            if seen_css_urls.insert(full_url.clone()) {
                let css_rt = diting_net::ResourceType::for_stylesheet(crossorigin.as_deref());
                css_fetch_urls.push((full_url, css_rt));
            }
        }

        let header_ref_policy = response
            .header("referrer-policy")
            .and_then(diting_js::ops::last_valid_referrer_token);
        let mut meta_ref_policy: Option<String> = None;
        let mut seen_script_or_link = false;
        let mut late_meta_referrer = false;
        for nid in dom
            .query_selector_all("meta[name],script,link[href]")
            .unwrap_or_default()
        {
            let info = dom.with_node(nid, |n| {
                let el = n.as_element()?;
                let is_html = el.ns.as_str() == "http://www.w3.org/1999/xhtml";
                let local = el.local.as_str();
                if local == "meta" {
                    if is_html
                        && n.get_attribute("name")
                            .is_some_and(|v| v.eq_ignore_ascii_case("referrer"))
                    {
                        return Some((
                            true,
                            n.get_attribute("content")
                                .and_then(diting_js::ops::last_valid_referrer_token),
                        ));
                    }
                    return None;
                }
                Some((false, None))
            });
            match info {
                Some(Some((true, Some(tok)))) => {
                    if seen_script_or_link {
                        late_meta_referrer = true;
                    }
                    meta_ref_policy = Some(tok);
                }
                Some(Some((false, _))) => {
                    seen_script_or_link = true;
                }
                _ => {}
            }
        }
        let doc_referrer_policy = meta_ref_policy.or(header_ref_policy).unwrap_or_default();
        let has_custom_per_el_referrer_or_base = late_meta_referrer
            || sheet_base != response.url
            || dom
                .query_selector_all("script[referrerpolicy],link[referrerpolicy]")
                .unwrap_or_default()
                .into_iter()
                .any(|nid| {
                    dom.with_node(nid, |n| {
                        n.get_attribute("referrerpolicy")
                            .is_some_and(|v| !v.trim().is_empty())
                    })
                    .unwrap_or(false)
                });
        let preload_script_urls = if has_custom_per_el_referrer_or_base {
            Vec::new()
        } else {
            super::preload::collect_preload_script_urls(
                dom,
                Some(&response.url),
                Some(&sheet_base),
                |u| self.url_blocked(u),
            )
        };

        let transport = self.subresource_transport();
        let doc_referrer = Some(response.url.to_string());
        let sheet_budget_ms = std::env::var("DITING_STYLESHEET_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .unwrap_or_else(|| {
                let rem_ms = nav_deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64;
                (rem_ms / 2).clamp(1_000, 4_000)
            });
        const SUBRESOURCE_FETCH_CONCURRENCY: usize = 16;
        const MAX_CSS_PRECLAIM: usize = 6;
        let subresource_sem =
            std::sync::Arc::new(tokio::sync::Semaphore::new(SUBRESOURCE_FETCH_CONCURRENCY));
        let is_quirks_doc = dom.is_quirks();
        let inline_style_imports: Vec<(u32, String, bool)> = if self.disable_css {
            Vec::new()
        } else {
            dom.query_selector_all("style")
                .unwrap_or_default()
                .into_iter()
                .filter_map(|nid| {
                    let nonce = dom.effective_nonce(nid);
                    let raw = dom.text_content(nid);
                    if !doc_csp.is_empty() && !doc_csp.allows_inline_style(&raw, nonce.as_deref()) {
                        return None;
                    }
                    if !raw
                        .as_bytes()
                        .windows(7)
                        .any(|w| w.eq_ignore_ascii_case(b"@import"))
                    {
                        return None;
                    }
                    let node = dom.get_node(nid)?;
                    let media_matches = match node.get_attribute("media") {
                        Some(media) => {
                            let trimmed = media.trim();
                            trimmed.is_empty()
                                || diting_js::media_query_applies_with(
                                    trimmed,
                                    media_vp,
                                    media_type,
                                    &media_overrides,
                                )
                        }
                        None => true,
                    };
                    let mut in_head = false;
                    let mut cur = node.parent;
                    while let Some(pid) = cur {
                        if let Some(p) = dom.get_node(pid) {
                            if p.as_element()
                                .is_some_and(|n| str::eq_ignore_ascii_case(&n.local, "head"))
                            {
                                in_head = true;
                                break;
                            }
                            cur = p.parent;
                        } else {
                            break;
                        }
                    }
                    Some((nid.raw(), raw, in_head && media_matches))
                })
                .collect()
        };

        let imported_css_log: super::load::ImportedCssLog =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let blocked_arc: std::sync::Arc<[String]> = self.blocked_urls.clone().into();
        let doc_csp_arc = (!doc_csp.is_empty()).then(|| std::sync::Arc::new(doc_csp.clone()));
        let css_import_ctx = std::sync::Arc::new(
            super::load::CssImportContext::new(
                response.url.clone(),
                is_quirks_doc,
                transport.clone(),
                sheet_budget_ms,
                blocked_arc,
                doc_csp_arc,
                Some(imported_css_log.clone()),
            )
            .with_media_env(media_vp, media_type, media_overrides),
        );

        let mut css_handles = Vec::with_capacity(css_fetch_urls.len());
        for (idx, (full_url, css_rt)) in css_fetch_urls.iter().enumerate() {
            let transport = transport.clone();
            let url_str = full_url.clone();
            let css_rt = *css_rt;
            let doc_referrer = doc_referrer.clone();
            let (integ_opt, co_opt, is_render_blocking) = css_sec_meta
                .get(&url_str)
                .cloned()
                .unwrap_or((None, None, true));
            let import_ctx = css_import_ctx.clone();
            let pre_permit = if idx < MAX_CSS_PRECLAIM {
                subresource_sem.clone().try_acquire_owned().ok()
            } else {
                None
            };
            let sem = subresource_sem.clone();
            css_handles.push(tokio::spawn(async move {
                let permit = match pre_permit {
                    Some(p) => Some(p),
                    None => sem.acquire_owned().await.ok(),
                };
                let parsed =
                    Url::parse(&url_str).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
                if parsed.scheme().eq_ignore_ascii_case("data") {
                    drop(permit);
                    if let Some(bytes) = super::load::decode_data_uri(&url_str) {
                        let (raw_css, _) = diting_net::decode_css_stylesheet(
                            &bytes,
                            Some("text/css"),
                            Some("utf-8"),
                        );
                        let dummy_resp = diting_net::Response {
                            url: parsed,
                            status: 200,
                            headers: std::collections::HashMap::from([(
                                "content-type".to_string(),
                                "text/css".to_string(),
                            )]),
                            body: bytes,
                            redirected_from: Vec::new(),
                            redirect_hops: Vec::new(),
                            request_headers: std::collections::HashMap::new(),
                            from_cache: false,
                            via_proxy: false,
                        };
                        return Some((
                            url_str,
                            Some(dummy_resp),
                            0.0,
                            0.0,
                            co_opt.is_some(),
                            is_render_blocking,
                            Some((raw_css.clone(), raw_css)),
                            true,
                        ));
                    }
                    return None;
                }
                let rt_start_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let rt_t0 = std::time::Instant::now();
                let fetched = tokio::time::timeout(
                    tokio::time::Duration::from_millis(sheet_budget_ms),
                    transport.fetch(&parsed, css_rt, doc_referrer.as_deref(), true),
                )
                .await;
                drop(permit);
                let resp = match fetched {
                    Ok(Ok(resp)) => resp,
                    Ok(Err(e)) => {
                        tracing::debug!("Failed to fetch stylesheet {}: {}", url_str, e);
                        return Some((
                            url_str,
                            None,
                            rt_start_ms,
                            rt_t0.elapsed().as_secs_f64() * 1000.0,
                            co_opt.is_some(),
                            is_render_blocking,
                            None,
                            false,
                        ));
                    }
                    Err(_) => {
                        tracing::warn!(
                            "stylesheet {} exceeded {}ms budget — continuing without it",
                            url_str,
                            sheet_budget_ms
                        );
                        return Some((
                            url_str,
                            None,
                            rt_start_ms,
                            rt_t0.elapsed().as_secs_f64() * 1000.0,
                            co_opt.is_some(),
                            is_render_blocking,
                            None,
                            false,
                        ));
                    }
                };
                let dur_ms = rt_t0.elapsed().as_secs_f64() * 1000.0;
                let same_origin_chain = super::load::response_is_same_origin_chain(
                    &resp,
                    Some(&parsed),
                    &import_ctx.doc_url,
                );
                let origin_clean = same_origin_chain || co_opt.is_some();
                let accepted = super::scripts_security::subresource_passes_corp_and_sri(
                    &resp,
                    Some(&import_ctx.doc_url),
                    co_opt.as_deref(),
                    integ_opt.as_deref(),
                )
                .is_ok()
                    && super::load::should_accept_stylesheet_response(
                        &resp,
                        &import_ctx.doc_url,
                        import_ctx.is_quirks && same_origin_chain,
                    );
                let css_pair = if accepted {
                    let (raw_css, sheet_enc) = diting_net::decode_css_stylesheet(
                        &resp.body,
                        resp.content_type(),
                        Some(encoding_name),
                    );
                    let mut visited = std::collections::HashSet::new();
                    visited.insert(url_str.clone());
                    visited.insert(resp.url.to_string());
                    let expanded = super::load::expand_css_imports(
                        &raw_css,
                        &resp.url,
                        sheet_enc,
                        &import_ctx,
                        0,
                        &visited,
                        is_render_blocking,
                        origin_clean,
                    )
                    .await;
                    Some((raw_css, expanded))
                } else {
                    None
                };
                Some((
                    url_str,
                    Some(resp),
                    rt_start_ms,
                    dur_ms,
                    co_opt.is_some(),
                    is_render_blocking,
                    css_pair,
                    origin_clean,
                ))
            }));
        }

        let mut inline_import_handles = Vec::with_capacity(inline_style_imports.len());
        for (style_nid, raw_inline_css, style_rb) in inline_style_imports {
            let import_ctx = css_import_ctx.clone();
            let base = sheet_base.clone();
            inline_import_handles.push(tokio::spawn(async move {
                let visited = std::collections::HashSet::new();
                let expanded = super::load::expand_css_imports(
                    &raw_inline_css,
                    &base,
                    encoding_name,
                    &import_ctx,
                    0,
                    &visited,
                    style_rb,
                    true,
                )
                .await;
                (expanded != raw_inline_css)
                    .then(|| (format!("\u{0}style_imp:{style_nid}"), expanded))
            }));
        }

        let has_module_preloads = preload_script_urls
            .iter()
            .any(|(_, rt)| *rt == diting_net::ResourceType::ModuleScript);
        let module_graph = if has_module_preloads && transport.callbacks.intercept_tx().is_none() {
            let import_map = super::preload::extract_document_import_map(dom, Some(&sheet_base));
            Some(super::preload::PreloadedModuleGraph::new(
                Some(response.url.clone()),
                import_map,
                std::sync::Arc::new(doc_csp.clone()),
                self.blocked_urls.clone(),
                transport.clone(),
                30_000,
                subresource_sem.clone(),
                preload_script_urls.iter().map(|(u, _)| u.clone()),
            ))
        } else {
            None
        };
        self.preloaded_scripts = super::preload::spawn_script_prefetches(
            preload_script_urls,
            transport,
            Some(response.url.clone()),
            doc_referrer_policy,
            30_000,
            subresource_sem,
            module_graph.as_ref(),
        );
        self.preloaded_module_graph = module_graph;

        CommitPrefetchHandles {
            sheet_base,
            css_handles,
            inline_import_handles,
            pre_rejected_css_urls,
            imported_css_log,
        }
    }

    /// Phase 4 tail of [`Self::navigate_single`]: await stylesheet and
    /// `@import` handles, record network/timing events, and install sheets on
    /// the freshly booted JS realm.
    async fn collect_commit_stylesheets(
        &mut self,
        doc_url_for_css: &Url,
        handles: CommitPrefetchHandles,
    ) -> Url {
        let CommitPrefetchHandles {
            sheet_base,
            css_handles,
            inline_import_handles,
            pre_rejected_css_urls,
            imported_css_log,
        } = handles;
        let mut css_sources: Vec<(String, String)> = Vec::with_capacity(css_handles.len() * 2);
        let mut dirty_css_urls: Vec<String> = Vec::new();
        let mut rejected_css_urls: Vec<String> = pre_rejected_css_urls;
        let mut css_timings: Vec<diting_js::ops::ResourceTimingRecord> = Vec::new();
        for handle in css_handles {
            let Some((
                url_str,
                resp_opt,
                rt_start_ms,
                dur_ms,
                has_co,
                is_render_blocking,
                css_pair,
                origin_clean,
            )) = handle.await.ok().flatten()
            else {
                continue;
            };
            let Some(resp) = resp_opt else {
                rejected_css_urls.push(url_str);
                continue;
            };
            self.record_network_event_with_body(
                &url_str,
                "GET",
                "Stylesheet",
                resp.status,
                &resp.headers,
                &resp.request_headers,
                &resp.body,
            );
            css_timings.push(super::load::build_rt_record(
                &url_str,
                "link",
                &resp,
                rt_start_ms,
                dur_ms,
                is_render_blocking,
                Some(doc_url_for_css),
                has_co,
            ));
            match css_pair {
                Some((raw_css, expanded)) => {
                    if expanded != raw_css {
                        css_sources.push((format!("\u{0}expanded:{url_str}"), expanded));
                    }
                    if !origin_clean {
                        dirty_css_urls.push(url_str.clone());
                    }
                    css_sources.push((url_str, raw_css));
                }
                None => {
                    tracing::debug!(
                        "Ignoring rejected stylesheet {} (status={}, content-type={:?})",
                        url_str,
                        resp.status,
                        resp.content_type()
                    );
                    rejected_css_urls.push(url_str);
                }
            }
        }
        let mut inline_expanded_sheets: Vec<(String, String)> =
            Vec::with_capacity(inline_import_handles.len());
        for handle in inline_import_handles {
            if let Ok(Some(entry)) = handle.await {
                inline_expanded_sheets.push(entry);
            }
        }
        let mut imported_raw_sheets: Vec<(String, String)> = Vec::new();
        if let Ok(mut imported) = imported_css_log.lock() {
            let mut deduped: Vec<super::load::ImportedCssEntry> = Vec::new();
            let mut url_idx: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for entry in imported.drain(..) {
                if let Some(&i) = url_idx.get(&entry.url) {
                    deduped[i].render_blocking |= entry.render_blocking;
                    deduped[i].parent_origin_clean |= entry.parent_origin_clean;
                } else {
                    url_idx.insert(entry.url.clone(), deduped.len());
                    deduped.push(entry);
                }
            }
            for entry in deduped {
                let imp_url = entry.url;
                let imp_resp = entry.response;
                self.record_network_event_with_body(
                    &imp_url,
                    "GET",
                    "Stylesheet",
                    imp_resp.status,
                    &imp_resp.headers,
                    &imp_resp.request_headers,
                    &imp_resp.body,
                );
                if (200..300).contains(&imp_resp.status) {
                    let (decoded, _) = diting_net::decode_css_stylesheet(
                        &imp_resp.body,
                        imp_resp.content_type(),
                        Some("utf-8"),
                    );
                    imported_raw_sheets.push((imp_url.clone(), decoded));
                }
                if entry.parent_origin_clean {
                    css_timings.push(super::load::build_rt_record(
                        &imp_url,
                        "css",
                        &imp_resp,
                        entry.start_ms,
                        entry.dur_ms,
                        entry.render_blocking,
                        Some(doc_url_for_css),
                        false,
                    ));
                }
            }
        }
        if let Some(js) = &mut self.js {
            let mut sheets: std::collections::HashMap<String, String> =
                css_sources.into_iter().collect();
            for (imp_url, imp_raw) in imported_raw_sheets {
                sheets.entry(imp_url).or_insert(imp_raw);
            }
            for (k, v) in inline_expanded_sheets {
                sheets.insert(k, v);
            }
            for u in dirty_css_urls {
                sheets.insert(format!("\u{0}dirty_sheet:{u}"), "1".to_string());
            }
            for u in rejected_css_urls {
                sheets.insert(format!("\u{0}rejected_sheet:{u}"), "1".to_string());
            }
            js.set_ext_sheets(sheets);
            js.push_resource_timings(css_timings);
        }
        sheet_base
    }

    pub(super) async fn navigate_single(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
        nav_deadline: tokio::time::Instant,
    ) -> Result<(), PageError> {
        let url = Url::parse(url_str).map_err(|e| PageError::InvalidUrl(e.to_string()))?;
        // Navigation phase clocks (DITING_NAV_TIMING): permanent forensics
        // for the navigation-lifecycle campaign — which phase the fixed
        // per-navigation cost actually lives in.
        let t_nav = std::time::Instant::now();

        // The outgoing document's events must outlive this navigation: the
        // CDP drain that emits Network events only runs after the new
        // document settles, `network_events` is reset below, and `init_js`
        // swaps the runtime whose queue still holds script-initiated
        // fetch/XHR events. Sync those into the page-side list now and
        // carry the whole thing across (obscura #920 shape — and broader
        // than the history-jump case there: every navigation dropped them).
        self.sync_js_network_events();
        self.carried_network_url = self.url_string();
        let mut outgoing = std::mem::take(&mut self.network_events);
        self.carried_network_events.append(&mut outgoing);
        const MAX_CARRIED_NETWORK_EVENTS: usize = 2000;
        if self.carried_network_events.len() > MAX_CARRIED_NETWORK_EVENTS {
            let excess = self.carried_network_events.len() - MAX_CARRIED_NETWORK_EVENTS;
            self.carried_network_events.drain(..excess);
        }

        // A new navigation attempt begins: bump the generation so every
        // row recorded below attributes to it (#101). After the sync above,
        // which stamps the outgoing document's drained rows with the old
        // epoch.
        self.navigation_epoch += 1;
        self.lifecycle = LifecycleState::Loading;
        self.pending_parser_media.clear();
        self.deferred_parser_media = None;
        self.parked_nav = None;

        if url.scheme() == "about" {
            self.redirect_chain.clear();
            self.navigate_blank();
            self.commit_navigation_history(method);
            self.deferred_blank_realm = true;
            return Ok(());
        }

        // Pre-fetch deny short-circuit for forced `<a download>` clicks: when
        // CDP download policy is `"deny"`, avoid transferring or buffering the
        // body at all while still emitting a zero-byte `PageDownload` so CDP
        // announces `downloadWillBegin` + `downloadProgress(state: "canceled")`.
        if self.download_denied {
            if let Some(forced_download) = method.strip_prefix("DOWNLOAD:") {
                let suggested_filename = (!forced_download.is_empty())
                    .then(|| forced_download.to_string())
                    .or_else(|| {
                        url.path_segments()
                            .and_then(|mut segs| segs.next_back())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "download".to_string());
                self.pending_downloads.push(super::PageDownload {
                    url: url.to_string(),
                    suggested_filename,
                    bytes: Vec::new(),
                });
                if let Some(js) = self.js.as_mut() {
                    js.set_global_null("__virtualUrl");
                }
                self.lifecycle = LifecycleState::Loaded;
                return Ok(());
            }
        }

        let nav_start_epoch_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let t_fetch = std::time::Instant::now();
        let response = self
            .fetch_navigation_response(&url, url_str, method, body)
            .await?;
        let fetch_ms = t_fetch.elapsed().as_micros();
        let t_parse = std::time::Instant::now();

        let log_method = if method.starts_with("POST_MULTIPART:") || method == "POST_TEXT_PLAIN" {
            "POST"
        } else if method.starts_with("DOWNLOAD:")
            || matches!(method, "GET_REPLACE" | "GET_TRAVERSE")
        {
            "GET"
        } else {
            method
        };
        let prev_origin = Url::parse(&self.carried_network_url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization());
        let next_origin = matches!(response.url.scheme(), "http" | "https")
            .then(|| response.url.origin().ascii_serialization());
        let is_attachment = response
            .header("content-disposition")
            .is_some_and(|cd| cd.to_ascii_lowercase().contains("attachment"));
        if !is_attachment && prev_origin.is_some() && prev_origin != next_origin {
            self.response_bodies.clear();
            self.response_body_order.clear();
            self.response_body_bytes = 0;
        }
        self.last_document_binary_body = None;
        self.record_network_event_with_body(
            url.as_str(),
            log_method,
            "Document",
            response.status,
            &response.headers,
            &response.request_headers,
            &response.body,
        );
        if (method == "POST" || method == "POST_TEXT_PLAIN") && !body.is_empty() {
            if let Some(row) = self.network_events.last_mut() {
                row.post_data = Some(body.to_string());
            }
        }
        if response.from_cache {
            self.mark_last_network_event_from_cache();
        }
        if !response.redirect_hops.is_empty() {
            self.fill_redirect_trail(response.url.to_string(), response.redirect_hops.clone());
        }

        let forced_download = method.strip_prefix("DOWNLOAD:");
        let disposition = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
            .map(|(_, v)| v.as_str());
        let is_attachment = disposition
            .map(|d| {
                d.trim_start()
                    .to_ascii_lowercase()
                    .starts_with("attachment")
            })
            .unwrap_or(false);
        if forced_download.is_some() || is_attachment {
            let suggested_filename = forced_download
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| disposition.and_then(extract_disposition_filename))
                .or_else(|| {
                    response
                        .url
                        .path_segments()
                        .and_then(|mut segs| segs.next_back())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "download".to_string());
            const MAX_PENDING_DOWNLOADS: usize = 32;
            const MAX_PENDING_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
            let dl = super::PageDownload {
                url: response.url.to_string(),
                suggested_filename,
                bytes: if self.download_denied {
                    Vec::new()
                } else {
                    response.body
                },
            };
            while self.pending_downloads.len() >= MAX_PENDING_DOWNLOADS {
                self.pending_downloads.remove(0);
            }
            let mut total_bytes: usize = self
                .pending_downloads
                .iter()
                .map(|d| d.bytes.len())
                .sum::<usize>()
                .saturating_add(dl.bytes.len());
            while total_bytes > MAX_PENDING_DOWNLOAD_BYTES && !self.pending_downloads.is_empty() {
                let dropped = self.pending_downloads.remove(0);
                total_bytes = total_bytes.saturating_sub(dropped.bytes.len());
            }
            self.pending_downloads.push(dl);
            // Keep the live document intact; undo any `__virtualUrl` preview
            // set by `location.assign` before the attachment response arrived.
            if let Some(js) = self.js.as_mut() {
                js.set_global_null("__virtualUrl");
            }
            self.lifecycle = LifecycleState::Loaded;
            return Ok(());
        }

        if matches!(response.status, 204 | 205) {
            if let Some(row) = self.network_events.last_mut() {
                row.failure = Some(diting_net::NetFailure::Aborted);
            }
            if let Some(js) = self.js.as_mut() {
                js.set_global_null("__virtualUrl");
            }
            self.lifecycle = LifecycleState::Loaded;
            return Err(PageError::from(diting_net::NetError::Transport {
                kind: diting_net::NetFailure::Aborted,
                message: "net::ERR_ABORTED".to_string(),
            }));
        }

        // Main-response MIME (lowercased, parameters stripped) backs
        // `document.contentType`. An absent Content-Type stays empty so the
        // JS layer keeps its URL-sniffing fallback. The local is what the
        // svg / plain-text branch below reads — the draft is not committed
        // yet, and the live document must not move.
        let content_type = response
            .content_type()
            .map(|ct| ct.split(';').next().unwrap_or("").trim().to_lowercase())
            .filter(|ct| !ct.is_empty());

        // Retain raw PDF/DOCX bytes up to 32 MiB so `/fetch` extracts text
        // directly without a duplicate HTTP GET, and skip decoding/HTML5-
        // parsing multi-megabyte binary payloads into garbage DOM nodes.
        const MAX_RETAINED_BINARY_DOC_BYTES: usize = 32 * 1024 * 1024;
        let is_binary_doc_payload = response.status == 200
            && !response.body.is_empty()
            && response.body.len() <= MAX_RETAINED_BINARY_DOC_BYTES
            && (response.body.starts_with(b"%PDF") || response.body.starts_with(b"PK\x03\x04"))
            && content_type.as_deref().is_some_and(|ct| {
                ct.contains("pdf")
                    || ct.contains("wordprocessingml")
                    || ct == "application/octet-stream"
            });
        if is_binary_doc_payload {
            self.last_document_binary_body = Some(response.body.clone());
        }

        // Honor the response charset: HTTP Content-Type → <meta charset> sniff
        // in the first 1KB → UTF-8 fallback. Without this, every non-UTF-8
        // page (GBK, Big5, Shift-JIS, Windows-125x, EUC-KR, ISO-8859-x)
        // came through as replacement characters.
        let (body_text, encoding_name) = if is_binary_doc_payload {
            (String::new(), "UTF-8")
        } else {
            diting_net::decode_response_with_name(&response.body, response.content_type())
        };
        let draft = self.draft();
        draft.set_encoding(encoding_name);
        draft.set_content_type(content_type.as_deref().unwrap_or(""));
        // Referrer Policy §"Determine request's Referrer Policy": a policy
        // delivered via the response header wins outright over <meta>. Keep
        // only the last valid comma token (invalid ones are skipped).
        draft.set_referrer_policy(
            &response
                .header("referrer-policy")
                .and_then(diting_js::ops::last_valid_referrer_token)
                .unwrap_or_default(),
        );
        // A bare SVG document navigated as a document (content-type
        // image/svg+xml; the html5 parser wraps it in html>body>svg):
        // Chrome sizes the root svg at 100%x100% of the initial containing
        // block with no body UA margin. Reproduce that by injecting the
        // effective viewport as width/height attributes on the root svg
        // (author attributes win — only absent ones are filled in) plus a
        // head style resetting the body margin. The replaced-leaf intrinsic
        // arm and the viewBox meet scaling (svg.rs) do the rest. Layout
        // only runs in the screenshot pipeline, so the whole branch gates
        // with it.
        #[cfg(feature = "screenshot")]
        let dom = {
            let is_svg_doc = response
                .content_type()
                .is_some_and(|ct| ct.starts_with("image/svg"));
            let is_xhtml_doc = content_type.as_deref() == Some("application/xhtml+xml");
            if is_svg_doc {
                let dom = parse_xml_with_error_doc(&body_text);
                if let Some(svg_id) = dom.query_selector("svg").ok().flatten() {
                    let (vw, vh) = self.effective_viewport();
                    dom.with_node_mut(svg_id, |n| {
                        if n.get_attribute("width").is_none() {
                            n.set_attribute("width", vw.to_string());
                        }
                        if n.get_attribute("height").is_none() {
                            n.set_attribute("height", vh.to_string());
                        }
                    });
                }
                dom
            } else if is_xhtml_doc {
                parse_xml_with_error_doc(&body_text)
            } else if content_type
                .as_deref()
                .is_some_and(renders_as_text_document)
            {
                plain_text_document(&body_text)
            } else {
                parse_html(&body_text)
            }
        };
        #[cfg(not(feature = "screenshot"))]
        let dom = if response
            .content_type()
            .is_some_and(|ct| ct.starts_with("image/svg"))
            || content_type.as_deref() == Some("application/xhtml+xml")
        {
            parse_xml_with_error_doc(&body_text)
        } else if content_type
            .as_deref()
            .is_some_and(renders_as_text_document)
        {
            plain_text_document(&body_text)
        } else {
            parse_html(&body_text)
        };

        let parse_ms = t_parse.elapsed().as_micros();
        let t_css = std::time::Instant::now();

        let title = dom
            .query_selector("title")
            .ok()
            .flatten()
            .map(|title_id| dom.text_content(title_id))
            .unwrap_or_default();
        draft.set_title(&title);

        let mut doc_csp = if self.bypass_csp {
            diting_js::security::CspPolicyList::default()
        } else {
            super::scripts_security::extract_document_csp(&response.headers, &dom)
        };
        let join_hdr = |want: &str| -> String {
            response
                .headers
                .iter()
                .filter(|(k, v)| k.eq_ignore_ascii_case(want) && !v.trim().is_empty())
                .map(|(_, v)| v.trim())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut doc_csp_ro = join_hdr("content-security-policy-report-only");
        let mut doc_rep_ep = join_hdr("reporting-endpoints");
        let mut doc_rep_to = join_hdr("report-to");
        if !self.bypass_csp && response.url.scheme() == "blob" {
            if let Some(snap) = diting_js::lookup_blob_csp_snapshot(response.url.as_str()) {
                if !snap.csp.trim().is_empty() {
                    doc_csp.add_header_value(&snap.csp);
                }
                if !snap.csp_ro.trim().is_empty() {
                    doc_csp.add_report_only_header_value(&snap.csp_ro);
                    if !doc_csp_ro.is_empty() {
                        doc_csp_ro.push_str(", ");
                    }
                    doc_csp_ro.push_str(snap.csp_ro.trim());
                }
                for mp in snap
                    .inherited_meta_policies
                    .iter()
                    .chain(snap.meta_policies.iter())
                {
                    if !mp.trim().is_empty() {
                        doc_csp.add_meta_content(mp);
                    }
                }
                if doc_rep_ep.is_empty() && !snap.ep.is_empty() {
                    doc_rep_ep = snap.ep;
                }
                if doc_rep_to.is_empty() && !snap.rt.is_empty() {
                    doc_rep_to = snap.rt;
                }
            }
        }
        let sandboxed_origin = super::scripts_security::header_sandboxes_origin(&response.headers);
        let cross_origin_isolated =
            super::scripts_security::header_cross_origin_isolated(&response.headers, &response.url);

        let prefetch_handles = self.spawn_commit_stylesheet_and_script_prefetches(
            &dom,
            &response,
            &doc_csp,
            encoding_name,
            nav_deadline,
        );

        let t_realm = std::time::Instant::now();
        self.redirect_chain = response
            .redirected_from
            .iter()
            .map(|u| u.to_string())
            .collect();
        let doc_url_for_css = response.url.clone();
        let js_prev_url = self
            .js
            .as_mut()
            .and_then(|js| js.current_history_url().and_then(|s| Url::parse(&s).ok()));
        let prev_url_opt = js_prev_url
            .filter(|u| {
                method == "GET_RELOAD"
                    || *u != response.url
                    || self.url.as_ref().is_none_or(|su| *su == response.url)
            })
            .or_else(|| {
                self.url
                    .as_ref()
                    .filter(|u| u.as_str() != "about:blank")
                    .cloned()
            });
        let nav_type = match method {
            "GET_REPLACE" => "replace",
            "GET_RELOAD" => "reload",
            "GET_TRAVERSE" => "traverse",
            _ => "push",
        };
        let from_url_str = prev_url_opt
            .as_ref()
            .filter(|prev| prev.origin() == response.url.origin())
            .map(|u| u.to_string());
        self.pending_nav_activation = Some(diting_js::NavActivation {
            navigation_type: nav_type.to_string(),
            from_url: from_url_str,
            from_key: None,
            from_index: None,
        });
        self.url = Some(response.url.clone());
        self.dom = Some(dom);
        self.commit_navigation_history(method);
        self.init_js();
        if let Some(js) = self.js.as_mut() {
            let decoded_len = response.body.len() as u64;
            let encoded_len = response
                .header("content-length")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(decoded_len);
            js.set_navigation_timing(diting_js::NavigationNetworkTiming {
                nav_start_epoch_ms,
                fetch_elapsed_ms: fetch_ms as f64 / 1000.0,
                is_https: response.url.scheme() == "https",
                from_cache: response.from_cache,
                redirect_count: response.redirect_hops.len() as u32,
                encoded_body_size: encoded_len,
                decoded_body_size: decoded_len,
            });
        }
        if !doc_csp.is_empty() {
            if let Some(js) = &self.js {
                js.set_csp(doc_csp);
            }
        }
        if !doc_csp_ro.is_empty() || !doc_rep_ep.is_empty() || !doc_rep_to.is_empty() {
            if let Some(js) = &self.js {
                js.set_csp_report_only_headers(doc_csp_ro, doc_rep_ep, doc_rep_to);
            }
        }
        if cross_origin_isolated {
            if let Some(js) = self.js.as_mut() {
                js.enable_cross_origin_isolated();
            }
        }
        if sandboxed_origin {
            if let Some(js) = self.js.as_mut() {
                // The sandboxed-origin flag makes `self.origin` the opaque
                // origin ("null"); the realm reads it back as `window.origin`.
                let _ = js.execute_script(
                    "<sandbox>",
                    "Object.defineProperty(globalThis,'origin',{get:Object.getOwnPropertyDescriptor({get origin(){return 'null'}},'origin').get,set:undefined,enumerable:true,configurable:true});",
                );
            }
        }
        let realm_ms = t_realm.elapsed().as_micros();
        let sheet_base = self
            .collect_commit_stylesheets(&doc_url_for_css, prefetch_handles)
            .await;
        let css_ms = t_css.elapsed().as_micros();
        let tail = Box::new(super::parser_park::NavTail {
            url_str: url_str.to_string(),
            wait_until,
            nav_deadline,
            t_nav,
            fetch_ms,
            parse_ms,
            css_ms,
            realm_ms,
            sheet_base,
            doc_url: doc_url_for_css,
        });
        match self.park_if_parser_blocked(tail) {
            Ok(()) => Ok(()),
            Err(tail) => self.finish_navigation(tail).await,
        }
    }
}

fn extract_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename=") {
            let offset = trimmed.len() - rest.len();
            let raw = trimmed[offset..]
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !raw.is_empty() {
                return Some(raw.to_string());
            }
        }
    }
    None
}
