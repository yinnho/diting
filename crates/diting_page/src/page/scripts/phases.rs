//! Post-parse script phases extracted from `scripts.rs`: ES module graph
//! collection/fetch/preload, Wave 2 classic fetch/decode, deferred/async
//! execution ordering, and `DOMContentLoaded`/`load` lifecycle transitions.

use std::collections::{HashMap, HashSet};

use url::Url;

use super::super::Page;
use super::super::load::{SubresourceTransport, decode_data_uri, subresource_allowed};
use super::super::preload::ClassicFetchTask;
use super::super::scripts_security::{
    ModuleFetchTask, PrefetchedModule, fetch_module_sources_wave, module_eval_budget_ms,
    resolve_module_specifier,
};
use super::{
    ASYNC_ONLY_GRACE, PostParseItem, ScriptInfo, helpers, rem_before_deadline,
    script_meta_for_decode,
};

pub(super) enum PlannedMod {
    Ext(String, u32, Option<String>),
    Inl(u32, String, Option<String>),
    Fail(u32),
}

type ModuleSourceMap = HashMap<String, Result<PrefetchedModule, String>>;
type ModuleNetworkUrl = (
    String,
    diting_net::ResourceType,
    bool,
    Option<String>,
    String,
);

pub(super) struct PreparedModuleGraphs {
    pub(super) module_sources: ModuleSourceMap,
    pub(super) planned_by_mod: Vec<Option<(Option<usize>, PlannedMod)>>,
    pub(super) loaded_graphs: Vec<Result<diting_js::ModuleId, String>>,
}

pub(super) struct PostParseParams {
    pub(super) all_to_execute: Vec<ScriptInfo>,
    pub(super) post_parse_classic_tasks: Vec<ClassicFetchTask>,
    pub(super) deferred_queue: Vec<PostParseItem>,
    pub(super) async_classic_indices: Vec<usize>,
    pub(super) async_module_specs: Vec<helpers::AsyncModuleSpec>,
    pub(super) prepared_mods: PreparedModuleGraphs,
    pub(super) fetched: HashMap<usize, (String, String, diting_net::Response)>,
    pub(super) intercept_ids: HashMap<usize, String>,
    pub(super) sweep_ctx: helpers::ParserClassicSweepCtx,
    pub(super) transport: SubresourceTransport,
    pub(super) doc_referrer: Option<String>,
    pub(super) doc_charset: Option<String>,
    pub(super) page_url_snap: Option<Url>,
    pub(super) external_total: usize,
    pub(super) script_deadline_ms: u64,
    pub(super) script_deadline: tokio::time::Instant,
    pub(super) fetch_backstop: tokio::time::Instant,
    pub(super) nav_deadline: tokio::time::Instant,
    pub(super) wait_until: crate::lifecycle::WaitUntil,
}

impl Page {
    fn collect_module_network_urls(
        &self,
        module_scripts: &[ScriptInfo],
        doc_ref_policy: &str,
    ) -> (ModuleSourceMap, Vec<ModuleNetworkUrl>) {
        let mut module_sources: HashMap<String, Result<PrefetchedModule, String>> = HashMap::new();
        // (url, resource_type, blocking) — `blocking` marks entry modules
        // (deferred `<script type="module" src>`, same-site async modules, and
        // direct static imports of inline modules) so live streams outlive
        // `script_deadline` up to `mod_fetch_backstop`, while speculative
        // `<link rel="modulepreload">` hints and cross-site async modules use
        // `ASYNC_ONLY_GRACE` once entry modules settle.
        let mut network_urls: Vec<ModuleNetworkUrl> = Vec::new();
        let mut seen_urls: HashMap<String, usize> = HashMap::new();
        let mut push_mod_url = |full_url: String,
                                rt: diting_net::ResourceType,
                                is_blocking: bool,
                                nonce: Option<String>,
                                ref_pol: String| {
            if let Some(&idx) = seen_urls.get(&full_url) {
                network_urls[idx].2 |= is_blocking;
                if network_urls[idx].3.is_none() && nonce.is_some() {
                    network_urls[idx].3 = nonce;
                }
            } else {
                let idx = network_urls.len();
                seen_urls.insert(full_url.clone(), idx);
                network_urls.push((full_url, rt, is_blocking, nonce, ref_pol));
            }
        };
        for script in module_scripts {
            let Some(src) = script.src.as_deref() else {
                continue;
            };
            let full_url = resolve_module_specifier(src, &script.base_url);
            if !subresource_allowed(self.url.as_ref(), &full_url) {
                module_sources.insert(
                    full_url.clone(),
                    Err(format!("blocked cross-scheme module src {full_url}")),
                );
                continue;
            }
            if self.url_blocked(&full_url) {
                module_sources.insert(
                    full_url.clone(),
                    Err(format!("blocked by Network.setBlockedURLs: {full_url}")),
                );
                continue;
            }
            if let Some(js) = &self.js {
                let allowed = Url::parse(&full_url)
                    .ok()
                    .is_some_and(|u| js.csp_allows_external_script(&u, script.nonce.as_deref()));
                if !allowed {
                    module_sources.insert(
                        full_url.clone(),
                        Err(format!("blocked by Content-Security-Policy: {full_url}")),
                    );
                    continue;
                }
            }
            if full_url.starts_with("data:")
                && let Some(body) = decode_data_uri(&full_url)
            {
                let content_type = full_url
                    .strip_prefix("data:")
                    .and_then(|s| s.split(',').next())
                    .and_then(|m| m.split(';').next())
                    .unwrap_or("")
                    .to_string();
                module_sources.insert(
                    full_url.clone(),
                    Ok(PrefetchedModule {
                        code: String::new(),
                        raw_bytes: body,
                        final_url: full_url,
                        content_type,
                        resp_referrer_policy: None,
                    }),
                );
                continue;
            }
            let allow_file_mod =
                full_url.starts_with("file://") && self.http_client.file_jail_root().is_some();
            if full_url.starts_with("http://") || full_url.starts_with("https://") || allow_file_mod
            {
                let mod_rt =
                    diting_net::ResourceType::for_script(true, script.crossorigin.as_deref());
                let is_blocking = if !script.is_async {
                    true
                } else {
                    self.url.as_ref().is_some_and(|doc_url| {
                        Url::parse(&full_url)
                            .ok()
                            .is_some_and(|u| diting_net::is_same_site(doc_url, &u))
                    })
                };
                let eff_rp = script
                    .referrer_policy
                    .as_deref()
                    .unwrap_or(doc_ref_policy)
                    .to_string();
                push_mod_url(full_url, mod_rt, is_blocking, script.nonce.clone(), eff_rp);
            } else {
                module_sources.insert(
                    full_url.clone(),
                    Err(format!("unsupported module url {full_url}")),
                );
            }
        }
        if let Some(first_mod) = module_scripts.first() {
            const MAX_MODULEPRELOAD_HINTS: usize = 128;
            let doc_base = first_mod.base_url.clone();
            let preload_hrefs: Vec<(
                String,
                diting_net::ResourceType,
                Option<String>,
                Option<String>,
            )> = self
                .js
                .as_ref()
                .and_then(|js| {
                    js.with_dom(|dom| {
                        dom.query_selector_all("link[href]")
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|nid| {
                                let node = dom.get_node(nid)?;
                                let rel = node.get_attribute("rel")?;
                                if !rel
                                    .split_ascii_whitespace()
                                    .any(|t| t.eq_ignore_ascii_case("modulepreload"))
                                {
                                    return None;
                                }
                                let href = node.get_attribute("href")?.trim();
                                let rt = diting_net::ResourceType::for_script(
                                    true,
                                    node.get_attribute("crossorigin"),
                                );
                                let nonce = dom.effective_nonce(nid);
                                let rp = node
                                    .get_attribute("referrerpolicy")
                                    .and_then(diting_js::ops::last_valid_referrer_token);
                                (!href.is_empty()).then(|| (href.to_string(), rt, nonce, rp))
                            })
                            .take(MAX_MODULEPRELOAD_HINTS)
                            .collect()
                    })
                })
                .unwrap_or_default();
            for (href, rt, nonce, link_rp) in preload_hrefs {
                let full_url = resolve_module_specifier(&href, &doc_base);
                let csp_ok = self.js.as_ref().is_none_or(|js| {
                    Url::parse(&full_url)
                        .ok()
                        .is_some_and(|u| js.csp_allows_external_script(&u, nonce.as_deref()))
                });
                let allow_file_preload =
                    full_url.starts_with("file://") && self.http_client.file_jail_root().is_some();
                if (full_url.starts_with("http://")
                    || full_url.starts_with("https://")
                    || allow_file_preload)
                    && subresource_allowed(self.url.as_ref(), &full_url)
                    && !self.url_blocked(&full_url)
                    && csp_ok
                {
                    let eff_rp = link_rp.as_deref().unwrap_or(doc_ref_policy).to_string();
                    push_mod_url(full_url, rt, false, nonce, eff_rp);
                }
            }
            let doc_base_url = Url::parse(&doc_base).ok();
            let page_url_opt = self.url.as_ref();
            let inline_has_custom_referrer = !doc_ref_policy.is_empty()
                || page_url_opt.is_some_and(|pu| pu.as_str() != doc_base)
                || module_scripts
                    .iter()
                    .any(|s| s.src.is_none() && s.referrer_policy.is_some());
            if !inline_has_custom_referrer {
                let inline_mod_imports: Vec<(String, diting_net::ResourceType)> = self
                    .js
                    .as_ref()
                    .and_then(|js| {
                        js.with_dom(|dom| {
                            super::super::preload::collect_inline_module_import_urls(
                                dom,
                                page_url_opt,
                                doc_base_url.as_ref(),
                                |_| false,
                            )
                        })
                    })
                    .unwrap_or_default();
                for (full_url, rt) in inline_mod_imports {
                    let csp_ok = self.js.as_ref().is_none_or(|js| {
                        Url::parse(&full_url)
                            .ok()
                            .is_some_and(|u| js.csp_allows_external_script(&u, None))
                    });
                    if !self.url_blocked(&full_url) && csp_ok {
                        push_mod_url(full_url, rt, true, None, doc_ref_policy.to_string());
                    }
                }
            }
        }
        (module_sources, network_urls)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_and_load_module_graphs(
        &mut self,
        module_scripts: &[ScriptInfo],
        async_module_specs: &[helpers::AsyncModuleSpec],
        doc_ref_policy: &str,
        sweep_ctx: &mut helpers::ParserClassicSweepCtx,
        script_deadline_ms: u64,
        lifecycle_close_reserve_ms: u64,
        fetch_backstop: tokio::time::Instant,
        nav_deadline: tokio::time::Instant,
    ) -> PreparedModuleGraphs {
        let (mut module_sources, network_urls) =
            self.collect_module_network_urls(module_scripts, doc_ref_policy);
        let referrer = self.url.as_ref().map(|u| u.to_string());
        let mod_fetch_ms = script_deadline_ms.min(rem_before_deadline(
            nav_deadline,
            lifecycle_close_reserve_ms,
        ));
        let mod_nav_cap = nav_deadline
            .checked_sub(tokio::time::Duration::from_millis(
                lifecycle_close_reserve_ms,
            ))
            .unwrap_or(nav_deadline);
        let mod_script_deadline = (tokio::time::Instant::now()
            + tokio::time::Duration::from_millis(mod_fetch_ms))
        .min(mod_nav_cap);
        let mod_fetch_backstop = fetch_backstop.max(mod_script_deadline).min(mod_nav_cap);
        let mut mod_tasks = Vec::with_capacity(network_urls.len());
        for (url, resource_type, blocking, nonce, referrer_policy) in network_urls {
            let preloaded = self.preloaded_scripts.remove(&(url.clone(), resource_type));
            mod_tasks.push(ModuleFetchTask {
                url,
                resource_type,
                preloaded,
                blocking,
                nonce,
                referrer_policy,
            });
        }
        // Preserve any remaining `<link rel="modulepreload">` entries (e.g.
        // pages with no parser `<script type="module">` whose inline bootloader
        // dynamically injects `<script type="module" async>` or calls `import()`)
        // instead of aborting their warm HTTP/2 transfers and discarding already
        // downloaded module bodies.
        let unconsumed_module_preloads: Vec<(String, super::super::preload::PreloadedScript)> =
            std::mem::take(&mut self.preloaded_scripts)
                .into_iter()
                .filter_map(|((url, rt), handle)| {
                    (rt == diting_net::ResourceType::ModuleScript).then_some((url, handle))
                })
                .collect();
        let doc_csp = std::sync::Arc::new(
            self.js
                .as_ref()
                .map(|j| j.csp_snapshot())
                .unwrap_or_default(),
        );
        let (fetched_mod_res, wave_inflight_handoff) = fetch_module_sources_wave(
            mod_tasks,
            self.subresource_transport(),
            self.url.clone(),
            referrer,
            std::sync::Arc::clone(&doc_csp),
            mod_script_deadline,
            mod_fetch_backstop,
            ASYNC_ONLY_GRACE,
            std::sync::Arc::clone(&self.nav_progress),
        )
        .await;
        module_sources.extend(fetched_mod_res);
        // Drop unused `decode_non_html` buffers before SRI + single UTF-8 decode.
        for entry in module_sources.values_mut().flatten() {
            entry.code = String::new();
        }
        let mut batch_roots: Vec<(String, Option<String>)> = Vec::new();
        let mut batch_idx_by_url: HashMap<String, usize> = HashMap::new();
        let mut planned_by_mod: Vec<Option<(Option<usize>, PlannedMod)>> =
            Vec::with_capacity(module_scripts.len());
        for ms in module_scripts {
            if let Some(ref src) = ms.src {
                let full_url = resolve_module_specifier(src, &ms.base_url);
                tracing::info!("Loading ES module: {}", full_url);
                let ok_entry = match module_sources.get(&full_url) {
                    Some(Ok(entry)) => {
                        let sri_ok = ms
                            .integrity
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_none_or(|i| {
                                diting_js::security::verify_subresource_integrity(
                                    &entry.raw_bytes,
                                    i,
                                )
                            });
                        let mime_ok = diting_js::module_loader::is_javascript_mime_essence(
                            &entry.content_type,
                        );
                        if !sri_ok || !mime_ok {
                            tracing::warn!(
                                "Refused module {} (sri_ok={sri_ok}, mime={})",
                                entry.final_url,
                                entry.content_type
                            );
                            None
                        } else {
                            Some(entry)
                        }
                    }
                    Some(Err(e)) => {
                        tracing::warn!("ES module error ({}): {}", full_url, e);
                        None
                    }
                    None => {
                        tracing::warn!("ES module skipped ({}): fetch deadline", full_url);
                        None
                    }
                };
                if let Some(entry) = ok_entry {
                    let final_u = entry.final_url.clone();
                    let resp_rp = entry.resp_referrer_policy.clone();
                    if let Some(js) = &self.js {
                        let eff_rp = resp_rp
                            .as_deref()
                            .or(ms.referrer_policy.as_deref())
                            .unwrap_or(doc_ref_policy);
                        if !eff_rp.is_empty() {
                            js.set_module_referrer_policy(&full_url, eff_rp);
                            js.set_module_referrer_policy(&final_u, eff_rp);
                        }
                        let mopts = diting_js::ScriptHostOptions {
                            base_url: final_u.clone(),
                            nonce: ms.nonce.clone().unwrap_or_default(),
                            credentials: diting_js::ScriptHostOptions::credentials_from_crossorigin(
                                ms.crossorigin.as_deref(),
                            ),
                            referrer_policy: eff_rp.to_string(),
                            opaque_base: false,
                        };
                        js.register_script_referrer_opts(&full_url, mopts.clone());
                        js.register_script_referrer_opts(&final_u, mopts);
                    }
                    let idx = *batch_idx_by_url.entry(full_url.clone()).or_insert_with(|| {
                        let i = batch_roots.len();
                        let inline_code = (final_u == full_url)
                            .then(|| helpers::decode_utf8_bom_only(&entry.raw_bytes));
                        batch_roots.push((full_url.clone(), inline_code));
                        i
                    });
                    self.set_script_ctx(2, &final_u, ms.nonce.as_deref(), Some(&final_u));
                    planned_by_mod.push(Some((
                        Some(idx),
                        PlannedMod::Ext(final_u, ms.nid, ms.nonce.clone()),
                    )));
                } else {
                    planned_by_mod.push(Some((None, PlannedMod::Fail(ms.nid))));
                }
            } else if !ms.inline.is_empty() {
                if !sweep_ctx.inline_script_meta_inited {
                    if !sweep_ctx.raw_html_loaded {
                        sweep_ctx.raw_html_loaded = true;
                        sweep_ctx.raw_html = self.document_raw_html();
                    }
                    if let Some(js) = &self.js {
                        js.with_dom(|dom| {
                            sweep_ctx.ensure_inline_script_meta(dom, || None);
                        });
                    }
                }
                let (_, html_line, html_col) = sweep_ctx
                    .inline_script_meta
                    .get(&ms.nid)
                    .copied()
                    .unwrap_or((false, 1, 1));
                if let Some(js) = self.js.as_mut() {
                    if !js.csp_allows_inline_script(&ms.inline, ms.nonce.as_deref()) {
                        tracing::info!("Blocked inline module script [nid {}] by CSP", ms.nid);
                        planned_by_mod.push(None);
                        continue;
                    }
                    let spec = js.next_inline_module_specifier(&ms.base_url);
                    let eff_rp = ms.referrer_policy.as_deref().unwrap_or(doc_ref_policy);
                    if !eff_rp.is_empty() {
                        js.set_module_referrer_policy(&spec, eff_rp);
                    }
                    js.register_script_referrer_opts(
                        &spec,
                        diting_js::ScriptHostOptions {
                            base_url: ms.base_url.clone(),
                            nonce: ms.nonce.clone().unwrap_or_default(),
                            credentials: diting_js::ScriptHostOptions::credentials_from_crossorigin(
                                ms.crossorigin.as_deref(),
                            ),
                            referrer_policy: eff_rp.to_string(),
                            opaque_base: false,
                        },
                    );
                    let padded = helpers::pad_inline_script_lines(&ms.inline, html_line, html_col)
                        .into_owned();
                    let idx = batch_roots.len();
                    batch_roots.push((spec.clone(), Some(padded)));
                    self.set_script_ctx(2, &ms.base_url, ms.nonce.as_deref(), Some(&spec));
                    planned_by_mod.push(Some((
                        Some(idx),
                        PlannedMod::Inl(ms.nid, ms.base_url.clone(), ms.nonce.clone()),
                    )));
                } else {
                    planned_by_mod.push(None);
                }
            } else {
                planned_by_mod.push(None);
            }
        }
        let async_ext_urls: HashSet<String> = async_module_specs
            .iter()
            .filter_map(|ms| {
                ms.src
                    .as_deref()
                    .map(|s| resolve_module_specifier(s, &ms.base_url))
            })
            .collect();
        if let Some(js) = &self.js {
            for (url, res) in &mut module_sources {
                if let Ok(entry) = res {
                    // Root 0 with inline code registers on pass 1 before any import runs.
                    let root0_inline = batch_idx_by_url
                        .get(url)
                        .is_some_and(|&idx| idx == 0 && batch_roots[0].1.is_some());
                    if let Some(ref rp) = entry.resp_referrer_policy {
                        js.set_module_referrer_policy(url, rp);
                        js.set_module_referrer_policy(&entry.final_url, rp);
                    }
                    if !root0_inline {
                        let code = batch_idx_by_url
                            .get(url)
                            .and_then(|&idx| batch_roots[idx].1.clone())
                            .unwrap_or_else(|| helpers::decode_utf8_bom_only(&entry.raw_bytes));
                        js.seed_module_cache_entry(
                            url.clone(),
                            entry.final_url.clone(),
                            entry.content_type.clone(),
                            code,
                        );
                    }
                    if !async_ext_urls.contains(url) {
                        entry.raw_bytes = Vec::new();
                    }
                }
            }
            let mut combined_inflight = wave_inflight_handoff;
            let async_rt_sink = js.pending_async_rt_handle();
            for (url, preloaded) in unconsumed_module_preloads {
                if module_sources.contains_key(&url)
                    || async_ext_urls.contains(&url)
                    || self.url_blocked(&url)
                {
                    continue;
                }
                let ready_outcome = preloaded.watch_rx().borrow().clone();
                match ready_outcome {
                    Some(diting_js::ops::DocumentPreloadOutcome::Ok(resp_arc, dur_ms)) => {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        js.push_async_rt(super::super::load::build_rt_record(
                            &url,
                            "other",
                            &resp_arc,
                            (now_ms - dur_ms).max(0.0),
                            dur_ms,
                            false,
                            self.url.as_ref(),
                            true,
                        ));
                        let content_type = resp_arc.content_type().unwrap_or("").to_string();
                        if (200..=299).contains(&resp_arc.status)
                            && super::super::scripts_security::subresource_passes_corp_and_sri(
                                &resp_arc,
                                self.url.as_ref(),
                                Some("anonymous"),
                                None,
                            )
                            .is_ok()
                            && super::super::scripts_security::resp_passes_module_csp(
                                &resp_arc,
                                self.url.as_ref(),
                                &doc_csp,
                                "",
                            )
                            .is_ok()
                            && diting_js::module_loader::is_javascript_mime_essence(&content_type)
                        {
                            let code = helpers::decode_utf8_bom_only(&resp_arc.body);
                            if let Some(rp) = resp_arc
                                .header("referrer-policy")
                                .and_then(diting_js::ops::last_valid_referrer_token)
                            {
                                js.set_module_referrer_policy(&url, &rp);
                                js.set_module_referrer_policy(resp_arc.url.as_str(), &rp);
                            }
                            js.seed_module_cache_entry(
                                url,
                                resp_arc.url.to_string(),
                                content_type,
                                code,
                            );
                        }
                    }
                    Some(
                        diting_js::ops::DocumentPreloadOutcome::Failed(_)
                        | diting_js::ops::DocumentPreloadOutcome::Aborted,
                    ) => {}
                    None => {
                        let handle = preloaded.into_module_preload_handle(
                            url.clone(),
                            self.url.clone(),
                            std::sync::Arc::clone(&doc_csp),
                            Some(std::sync::Arc::clone(&async_rt_sink)),
                        );
                        combined_inflight.entry(url).or_insert(handle);
                    }
                }
            }
            if let Some(graph) = self.preloaded_module_graph.take() {
                let (completed, inflight) =
                    graph.into_handoff_with_rt(Some(std::sync::Arc::clone(&async_rt_sink)));
                for (url, entry) in completed {
                    if !module_sources.contains_key(&url) && !async_ext_urls.contains(&url) {
                        if let Some(rt_rec) = entry.rt_record {
                            js.push_async_rt(rt_rec);
                        }
                        if let Some(ref rp) = entry.resp_referrer_policy {
                            js.set_module_referrer_policy(&url, rp);
                            js.set_module_referrer_policy(&entry.final_url, rp);
                        }
                        js.seed_module_cache_entry(
                            url,
                            entry.final_url,
                            entry.content_type,
                            entry.code,
                        );
                    }
                }
                for (url, handle) in inflight {
                    combined_inflight.entry(url).or_insert(handle);
                }
            }
            if !combined_inflight.is_empty() {
                js.seed_module_preloads(combined_inflight);
            }
        } else {
            self.preloaded_module_graph = None;
        }
        if async_module_specs.is_empty() {
            module_sources.clear();
        }

        let policy = self.execution_policy();
        let graph_budget_ms = if let Some(ms) = policy.script_timeout_ms {
            ms.min(rem_before_deadline(nav_deadline, lifecycle_close_reserve_ms / 2).max(50))
        } else {
            script_deadline_ms
                .max(module_eval_budget_ms())
                .min(rem_before_deadline(nav_deadline, lifecycle_close_reserve_ms / 2).max(100))
        };
        let loaded_graphs = match self.js.as_mut() {
            Some(js) if !batch_roots.is_empty() => {
                js.preload_module_graphs(batch_roots, graph_budget_ms).await
            }
            _ => Vec::new(),
        };
        PreparedModuleGraphs {
            module_sources,
            planned_by_mod,
            loaded_graphs,
        }
    }

    pub(super) async fn run_post_parse_and_lifecycle(&mut self, params: PostParseParams) {
        let PostParseParams {
            all_to_execute,
            post_parse_classic_tasks,
            deferred_queue,
            mut async_classic_indices,
            async_module_specs,
            prepared_mods,
            mut fetched,
            mut intercept_ids,
            mut sweep_ctx,
            transport,
            doc_referrer,
            doc_charset,
            page_url_snap,
            external_total,
            script_deadline_ms,
            script_deadline,
            fetch_backstop,
            nav_deadline,
            wait_until,
        } = params;
        let PreparedModuleGraphs {
            mut module_sources,
            mut planned_by_mod,
            loaded_graphs,
        } = prepared_mods;

        // Fetch Wave 2 (`defer` + `async` external classic scripts together in
        // parallel so completion order distinguishes fast async scripts from
        // slow defer/async scripts per HTML §4.12.1.1).
        let mut wave2_arrival_rank: HashMap<usize, usize> = HashMap::new();
        if !post_parse_classic_tasks.is_empty() {
            let (wave2_results, wave2_cut) = super::super::preload::fetch_classic_script_wave(
                post_parse_classic_tasks,
                transport,
                doc_referrer,
                script_deadline,
                fetch_backstop,
                ASYNC_ONLY_GRACE,
                std::sync::Arc::clone(&self.nav_progress),
            )
            .await;
            if wave2_cut {
                tracing::warn!(
                    "execute_scripts: post-parse fetch deadline reached after {}/{} script bodies",
                    self.nav_progress.script_arrivals(),
                    external_total,
                );
            }
            let (wave2_timings, wave2_failed, wave2_arrival) = helpers::decode_classic_wave(
                wave2_results,
                |idx| script_meta_for_decode(&all_to_execute, idx),
                doc_charset.as_deref(),
                page_url_snap.as_ref(),
                &mut fetched,
                &mut intercept_ids,
            );
            for (rank, idx) in wave2_arrival.into_iter().enumerate() {
                wave2_arrival_rank.entry(idx).or_insert(rank);
            }
            for (url, err_msg, failure, intercept_id) in wave2_failed {
                let row_id =
                    self.record_failed_network_event(&url, "GET", "Script", err_msg, failure);
                if let Some(pre) = intercept_id {
                    self.rekey_network_row(&row_id, &pre);
                }
            }
            if let Some(js) = &mut self.js {
                js.push_resource_timings(wave2_timings);
            }
        }

        // Order async classic scripts by actual download completion order;
        // any async classic script that completed BEFORE the slowest defer
        // script runs prior to `deferred_queue` (HTML §4.12.1.1).
        async_classic_indices.sort_by_key(|idx| {
            (
                wave2_arrival_rank.get(idx).copied().unwrap_or(usize::MAX),
                *idx,
            )
        });
        let max_defer_rank = deferred_queue
            .iter()
            .filter_map(|item| match item {
                PostParseItem::Classic(c_idx) => wave2_arrival_rank.get(c_idx).copied(),
                PostParseItem::Module(_) => None,
            })
            .max();
        let (early_async_classic, late_async_classic): (Vec<usize>, Vec<usize>) =
            async_classic_indices.into_iter().partition(|idx| {
                all_to_execute[*idx].blocking_render
                    || max_defer_rank
                        .is_some_and(|dr| wave2_arrival_rank.get(idx).is_some_and(|&r| r < dr))
            });

        let policy = self.execution_policy();
        let lifecycle_timeout_ms = policy.script_timeout_ms.unwrap_or(5_000);
        let rs_timed_out = if let Some(js) = &mut self.js {
            let rs_wd = js.arm_watchdog(std::time::Duration::from_millis(lifecycle_timeout_ms));
            js.set_ready_state("interactive");
            js.dispatch_lifecycle_event(
                diting_js::LifecycleTarget::Document,
                "readystatechange",
                false,
                false,
            );
            js.disarm_watchdog(rs_wd)
        } else {
            false
        };
        if rs_timed_out && policy.strict_script_timeout {
            self.record_script_timeout_error(format!(
                "JS_TIMEOUT: readystatechange handler exceeded {}ms limit",
                lifecycle_timeout_ms
            ));
            return;
        }

        let post_parse_phase_ms =
            script_deadline_ms.min(rem_before_deadline(nav_deadline, 350).max(50));
        let post_parse_deadline =
            tokio::time::Instant::now() + tokio::time::Duration::from_millis(post_parse_phase_ms);
        let early_len = early_async_classic.len();
        for (pos, c_idx) in early_async_classic.into_iter().enumerate() {
            let now = tokio::time::Instant::now();
            if now >= post_parse_deadline {
                break;
            }
            let script = &all_to_execute[c_idx];
            let per_script_timeout_ms = super::classic_per_script_timeout_ms(
                policy.script_timeout_ms,
                post_parse_deadline
                    .saturating_duration_since(now)
                    .as_millis() as u64,
                post_parse_phase_ms,
                early_len.saturating_sub(pos),
            );
            self.run_classic_with_ctx(
                c_idx,
                script,
                -1,
                script_deadline_ms,
                per_script_timeout_ms,
                &mut fetched,
                &intercept_ids,
                &mut sweep_ctx,
            );
            if self
                .js
                .as_ref()
                .is_some_and(|js| js.take_script_timed_out())
            {
                self.record_script_timeout_error(format!(
                    "JS_TIMEOUT: script exceeded {}ms limit",
                    per_script_timeout_ms
                ));
                return;
            }
        }

        self.run_deferred_script_queue(
            deferred_queue,
            &all_to_execute,
            &mut planned_by_mod,
            &loaded_graphs,
            script_deadline_ms,
            post_parse_phase_ms,
            post_parse_deadline,
            nav_deadline,
            &mut fetched,
            &intercept_ids,
            &mut sweep_ctx,
        )
        .await;
        if self.has_script_timeout_error() {
            return;
        }

        // Drain any `document.write("<script defer src>")` scripts before DCL.
        while tokio::time::Instant::now() < post_parse_deadline {
            let pending = self
                .js
                .as_mut()
                .is_some_and(|js| js.has_pending_written_defer_scripts());
            if !pending {
                break;
            }
            let rem_ms = post_parse_deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis()
                .min(50) as u64;
            if rem_ms == 0 {
                break;
            }
            if let Some(js) = self.js.as_mut() {
                let idle = js.run_event_loop_until_idle(rem_ms).await;
                if idle && js.has_pending_written_defer_scripts() {
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            } else {
                break;
            }
        }
        if let Some(js) = &mut self.js {
            js.flush_written_defer_scripts();
        }

        let dcl_timed_out = if let Some(js) = &mut self.js {
            if !sweep_ctx.done_link_nids.is_empty() {
                js.finalize_parser_csp_sweep(&sweep_ctx.done_link_nids);
                sweep_ctx.done_link_nids.clear();
            }
            let dcl_wd = js.arm_watchdog(std::time::Duration::from_millis(lifecycle_timeout_ms));
            js.set_ready_state("interactive");
            js.dispatch_lifecycle_event(
                diting_js::LifecycleTarget::Document,
                "DOMContentLoaded",
                true,
                false,
            );
            js.disarm_watchdog(dcl_wd)
        } else {
            false
        };
        if dcl_timed_out && policy.strict_script_timeout {
            self.record_script_timeout_error(format!(
                "JS_TIMEOUT: DOMContentLoaded handler exceeded {}ms limit",
                lifecycle_timeout_ms
            ));
            return;
        }
        if !self.fetch_parser_media {
            self.boot_parser_subresources_if_needed();
        }

        if wait_until == crate::lifecycle::WaitUntil::DomContentLoaded {
            self.settle_until_idle(50).await;
            if let Some(js) = &self.js {
                js.set_document_script_preloads(HashMap::new());
                js.clear_pending_module_preloads();
                if !js.has_pending_dynamic_imports() {
                    js.clear_module_source_cache();
                }
            }
            return;
        }
        if async_module_specs.is_empty()
            && let Some(js) = &self.js
            && !js.has_pending_dynamic_imports()
            && !js.has_pending_dynamic_scripts()
        {
            js.clear_pending_module_preloads();
        }

        if !late_async_classic.is_empty() {
            self.settle_until_idle(250).await;
        }
        let late_len = late_async_classic.len();
        for (pos, c_idx) in late_async_classic.into_iter().enumerate() {
            let now = tokio::time::Instant::now();
            if now >= post_parse_deadline {
                break;
            }
            let script = &all_to_execute[c_idx];
            let per_script_timeout_ms = super::classic_per_script_timeout_ms(
                policy.script_timeout_ms,
                post_parse_deadline
                    .saturating_duration_since(now)
                    .as_millis() as u64,
                post_parse_phase_ms,
                late_len.saturating_sub(pos),
            );
            self.run_classic_with_ctx(
                c_idx,
                script,
                -1,
                script_deadline_ms,
                per_script_timeout_ms,
                &mut fetched,
                &intercept_ids,
                &mut sweep_ctx,
            );
            if self
                .js
                .as_ref()
                .is_some_and(|js| js.take_script_timed_out())
            {
                self.record_script_timeout_error(format!(
                    "JS_TIMEOUT: script exceeded {}ms limit",
                    per_script_timeout_ms
                ));
                return;
            }
        }

        self.execute_async_modules_in_completion_order(
            async_module_specs,
            &module_sources,
            nav_deadline,
            post_parse_deadline,
        )
        .await;
        module_sources.clear();

        self.finish_document_lifecycle(nav_deadline).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_deferred_script_queue(
        &mut self,
        deferred_queue: Vec<PostParseItem>,
        all_to_execute: &[ScriptInfo],
        planned_by_mod: &mut [Option<(Option<usize>, PlannedMod)>],
        loaded_graphs: &[Result<diting_js::ModuleId, String>],
        script_deadline_ms: u64,
        post_parse_phase_ms: u64,
        post_parse_deadline: tokio::time::Instant,
        nav_deadline: tokio::time::Instant,
        fetched: &mut HashMap<usize, (String, String, diting_net::Response)>,
        intercept_ids: &HashMap<usize, String>,
        sweep_ctx: &mut helpers::ParserClassicSweepCtx,
    ) {
        let policy = self.execution_policy();
        let strict_script_timeout = policy.strict_script_timeout;
        let mod_budget_base = policy
            .script_timeout_ms
            .unwrap_or_else(module_eval_budget_ms);
        let queue_len = deferred_queue.len();
        for (pos, item) in deferred_queue.into_iter().enumerate() {
            let now = tokio::time::Instant::now();
            if now >= post_parse_deadline {
                tracing::warn!(
                    "execute_scripts: post-parse script deadline reached, skipping remaining deferred scripts"
                );
                break;
            }
            match item {
                PostParseItem::Classic(c_idx) => {
                    let script = &all_to_execute[c_idx];
                    let per_script_timeout_ms = super::classic_per_script_timeout_ms(
                        policy.script_timeout_ms,
                        post_parse_deadline
                            .saturating_duration_since(now)
                            .as_millis() as u64,
                        post_parse_phase_ms,
                        queue_len.saturating_sub(pos),
                    );
                    self.run_classic_with_ctx(
                        c_idx,
                        script,
                        -1,
                        script_deadline_ms,
                        per_script_timeout_ms,
                        fetched,
                        intercept_ids,
                        sweep_ctx,
                    );
                    if self
                        .js
                        .as_ref()
                        .is_some_and(|js| js.take_script_timed_out())
                    {
                        self.record_script_timeout_error(format!(
                            "JS_TIMEOUT: script exceeded {}ms limit",
                            per_script_timeout_ms
                        ));
                        break;
                    }
                }
                PostParseItem::Module(m_idx) => {
                    let Some(Some((batch_idx_opt, plan))) =
                        planned_by_mod.get_mut(m_idx).map(Option::take)
                    else {
                        continue;
                    };
                    if let PlannedMod::Fail(nid) = plan {
                        if !self.script_moved_from_prep_doc(nid) {
                            self.dispatch_parser_script_event_sync(nid, "error");
                        }
                        continue;
                    }
                    let Some(graph_res) = batch_idx_opt.and_then(|i| loaded_graphs.get(i)) else {
                        continue;
                    };
                    let budget =
                        mod_budget_base.min(rem_before_deadline(nav_deadline, 300).max(50));
                    match (plan, graph_res) {
                        (PlannedMod::Ext(url, nid, nonce), Ok(mid)) => {
                            if self.script_moved_from_prep_doc(nid) {
                                continue;
                            }
                            self.set_script_ctx(1, &url, nonce.as_deref(), Some(&url));
                            let res = match self.js.as_mut() {
                                Some(js) => Some(
                                    js.evaluate_loaded_module_for_script(
                                        *mid,
                                        budget,
                                        &format!("Module {url}"),
                                        Some(nid),
                                    )
                                    .await,
                                ),
                                None => None,
                            };
                            self.set_script_ctx(0, "", None, None);
                            if let Some(Ok(())) = res {
                                let em = HashMap::new();
                                self.record_network_event(&url, "GET", "Script", 200, &em, &em, 0);
                            } else if let Some(Err(e)) = res {
                                tracing::warn!("ES module error ({}): {}", url, e);
                                if strict_script_timeout && e.contains("timed out") {
                                    self.record_script_timeout_error(format!("JS_TIMEOUT: {e}"));
                                    break;
                                }
                            }
                        }
                        (PlannedMod::Ext(url, nid, _), Err(e)) => {
                            tracing::warn!("ES module error ({}): {}", url, e);
                            self.handle_module_graph_err(nid, e, &url, true);
                        }
                        (PlannedMod::Inl(nid, base, nonce), Ok(mid)) => {
                            if self.script_moved_from_prep_doc(nid) {
                                continue;
                            }
                            self.set_script_ctx(1, &base, nonce.as_deref(), None);
                            let mut mod_timeout = None;
                            if let Some(js) = self.js.as_mut()
                                && let Err(e) = js
                                    .evaluate_loaded_module(*mid, budget, "Inline module")
                                    .await
                            {
                                tracing::warn!("Inline ES module error: {}", e);
                                if strict_script_timeout && e.contains("timed out") {
                                    mod_timeout = Some(format!("JS_TIMEOUT: {e}"));
                                }
                            }
                            self.set_script_ctx(0, "", None, None);
                            if let Some(msg) = mod_timeout {
                                self.record_script_timeout_error(msg);
                                break;
                            }
                        }
                        (PlannedMod::Inl(nid, base, _), Err(e)) => {
                            tracing::warn!("Inline ES module error: {}", e);
                            self.handle_module_graph_err(nid, e, &base, false);
                        }
                        (PlannedMod::Fail(nid), _) => {
                            if !self.script_moved_from_prep_doc(nid) {
                                self.dispatch_parser_script_event_sync(nid, "error");
                            }
                        }
                    }
                }
            }
        }
    }

    async fn finish_document_lifecycle(&mut self, nav_deadline: tokio::time::Instant) {
        let policy = self.execution_policy();
        let load_timeout_ms = policy.script_timeout_ms.unwrap_or(5_000);
        let pre_load_ceil = nav_deadline.checked_sub(tokio::time::Duration::from_millis(300));
        if self.pending_parser_media.is_empty() {
            self.settle_pending_work_until(pre_load_ceil, None, false)
                .await;
            let load_timed_out = if let Some(js) = &mut self.js {
                if !js.has_pending_dynamic_imports() && !js.has_pending_dynamic_scripts() {
                    js.clear_pending_module_preloads();
                }
                let load_wd = js.arm_watchdog(std::time::Duration::from_millis(load_timeout_ms));
                js.set_ready_state("complete");
                js.dispatch_lifecycle_event(
                    diting_js::LifecycleTarget::Document,
                    "readystatechange",
                    false,
                    false,
                );
                js.dispatch_lifecycle_event(
                    diting_js::LifecycleTarget::Window,
                    "load",
                    false,
                    false,
                );
                js.disarm_watchdog(load_wd)
            } else {
                false
            };
            if !self.has_pending_navigation() {
                self.document_completely_loaded = true;
            }
            if load_timed_out && policy.strict_script_timeout {
                self.record_script_timeout_error(format!(
                    "JS_TIMEOUT: load handler exceeded {}ms limit",
                    load_timeout_ms
                ));
            } else {
                // Load handlers routinely kick off their own async work (e.g.
                // byte-WAF PoW setInterval or analytics fetches). Bound this
                // post-load window tight (400ms dynamic cap) so lazy telemetry
                // chunks never double-bill navigation time after `load` already fired,
                // while still allowing active dynamic `import()` graphs to settle.
                let post_load_ceil =
                    nav_deadline.checked_sub(tokio::time::Duration::from_millis(80));
                let post_load_cap = if policy.strict_script_timeout {
                    load_timeout_ms.min(400)
                } else {
                    400
                };
                self.settle_pending_work_until(post_load_ceil, Some(post_load_cap), true)
                    .await;
            }
        } else {
            // CDP deferred-load path (`fetch_parser_media`): DCL already fired
            // and `load` is deferred until parser media finishes asynchronously.
            // Keep pre-return settle brief so trailing analytics/lazy chunks do
            // not stall `Page.navigate` / `DOMContentLoaded` for seconds.
            self.settle_pending_work_until(pre_load_ceil, Some(200), false)
                .await;
        }
        if let Some(js) = &mut self.js {
            js.set_document_script_preloads(HashMap::new());
            js.clear_pending_module_preloads();
            if !js.has_pending_dynamic_imports() {
                js.clear_module_source_cache();
            }
            js.trim_heap();
        }
    }
}
