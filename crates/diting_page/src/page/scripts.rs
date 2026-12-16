//! Script execution pipeline for the loaded document: inline/external scripts,
//! ES module graphs, module eval budgets and the env init hook. Split from
//! page/mod.rs (ARCHITECTURE.md P2 batch 3); behavior unchanged. This
//! module names the fetch policy and the eval budget a script run uses.

use url::Url;

use super::load::{decode_data_uri, subresource_allowed};
#[cfg(test)]
pub(super) use super::scripts_security::{
    env_init_script_from, module_eval_budget_from, signer_gate_source_from,
};
use super::scripts_security::{
    env_init_script_source, env_signer_gate_source, fetch_module_sources_wave,
    module_eval_budget_ms, resolve_module_specifier, ClassicScriptSecurity, ModuleFetchTask,
    PrefetchedModule,
};
use super::Page;

impl Page {
    /// Resolve the document base URL per HTML spec:
    /// https://html.spec.whatwg.org/multipage/urls-and-fetching.html#document-base-url
    /// Falls back to self.url when no <base href> exists.
    pub(super) fn resolve_base_url(&self) -> Option<url::Url> {
        let doc_url = self.url.as_ref()?;
        let base_href: Option<String> = self.js.as_ref().and_then(|js| {
            js.with_dom(|dom| match dom.query_selector("base[href]") {
                Ok(Some(nid)) => dom
                    .get_node(nid)
                    .and_then(|n| n.get_attribute("href").map(|s| s.to_string())),
                _ => None,
            })
            .flatten()
        });
        match base_href {
            Some(href) => doc_url.join(&href).ok(),
            None => Some(doc_url.clone()),
        }
    }

    /// Store the caller-registered document-start group. Does not change
    /// the group that runs ([`Self::set_preload_scripts`]).
    pub fn set_user_preload_scripts(&mut self, scripts: Vec<String>) {
        self.user_preload_scripts = scripts;
    }

    pub fn user_preload_scripts(&self) -> &[String] {
        &self.user_preload_scripts
    }

    pub fn set_preload_scripts(&mut self, scripts: Vec<String>) {
        self.preload_scripts = scripts;
    }

    /// Register one more document-start script (CDP
    /// `Page.addScriptToEvaluateOnNewDocument`). Both groups move: the
    /// registered group is what the session recomputes the running group
    /// from at its next navigation, and the running group is what runs if
    /// the page navigates itself first — nothing recomputes that path.
    pub fn add_preload_script(&mut self, script: String) {
        self.user_preload_scripts.push(script.clone());
        self.preload_scripts.push(script);
    }

    /// Drop the newest registration whose source is exactly `script` (CDP
    /// `Page.removeScriptToEvaluateOnNewDocument`), from both groups.
    /// False when no registration holds that source.
    pub fn remove_preload_script(&mut self, script: &str) -> bool {
        let dropped = match self.user_preload_scripts.iter().rposition(|s| s == script) {
            Some(i) => {
                self.user_preload_scripts.remove(i);
                true
            }
            None => false,
        };
        if let Some(i) = self.preload_scripts.iter().rposition(|s| s == script) {
            self.preload_scripts.remove(i);
        }
        dropped
    }

    fn script_moved_from_prep_doc(&mut self, nid: u32) -> bool {
        self.js.as_mut().is_some_and(|js| {
            let code = format!("(function(){{var e=typeof _wrapEl==='function'?_wrapEl({nid}):null;return !!(e&&(e._ditingMovedDoc||(e._ditingPrepDoc&&e.ownerDocument&&e.ownerDocument!==e._ditingPrepDoc)));}})()");
            js.evaluate(&code)
                .is_ok_and(|v| v == serde_json::Value::Bool(true))
        })
    }

    fn set_script_ctx(&mut self, op: u8, base: &str, nonce: Option<&str>, rfr: Option<&str>) {
        // op: 0 = pop, 1 = push (+ optional reg), 2 = reg only
        let Some(js) = &mut self.js else { return };
        let j = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
        let src = if op == 0 {
            "globalThis._OPS&&_OPS.op_dom('script_ctx_pop','','');".to_string()
        } else {
            let mut s = if op == 1 {
                format!(
                    "globalThis._OPS&&_OPS.op_dom('script_ctx_push',{},{});",
                    j(base),
                    j(nonce.unwrap_or(""))
                )
            } else {
                String::new()
            };
            if let Some(r) = rfr.filter(|x| !x.is_empty()) {
                let p = format!("{base}\0{}", nonce.unwrap_or(""));
                s.push_str(&format!(
                    "globalThis._OPS&&_OPS.op_dom('script_ctx_reg',{},{});",
                    j(r),
                    j(&p)
                ));
            }
            s
        };
        if !src.is_empty() {
            let _ = js.execute_script("<script-ctx>", &src);
        }
    }

    fn handle_module_graph_err(&mut self, nid: u32, err: &str, filename: &str, is_external: bool) {
        if self.script_moved_from_prep_doc(nid) {
            return;
        }
        if err.contains("SyntaxError") {
            if let Some(js) = &mut self.js {
                let m = serde_json::to_string(err).unwrap_or_else(|_| "\"SyntaxError\"".into());
                let f = serde_json::to_string(filename).unwrap_or_else(|_| "\"\"".into());
                let _ = js.execute_script(
                    "<module-syntax-err>",
                    &format!("globalThis.__diting_reportUncaughtError&&__diting_reportUncaughtError(new SyntaxError({m}),{f});"),
                );
            }
            if is_external {
                self.fire_parser_script_event(nid, "load");
            }
        } else {
            self.fire_parser_script_event(nid, "error");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_classic_with_ctx(
        &mut self,
        idx: usize,
        is_ext: bool,
        inline: &str,
        nid: u32,
        base_url: &str,
        ceiling: i64,
        deadline_ms: u64,
        sec: ClassicScriptSecurity<'_>,
        fetched: &mut std::collections::HashMap<usize, (String, String, diting_net::Response)>,
        intercept_ids: &std::collections::HashMap<usize, String>,
    ) {
        if self.script_moved_from_prep_doc(nid) {
            return;
        }
        let (cb, cr) = if is_ext {
            fetched
                .get(&idx)
                .map(|(u, _, r)| (r.url.to_string(), Some(u.clone())))
                .unwrap_or_else(|| (base_url.to_string(), None))
        } else {
            (base_url.to_string(), None)
        };
        self.set_script_ctx(1, &cb, sec.nonce, cr.as_deref());
        self.run_classic_script_item(
            idx,
            is_ext,
            inline,
            nid,
            ceiling,
            deadline_ms,
            sec,
            fetched,
            intercept_ids,
        );
        self.set_script_ctx(0, "", None, None);
    }

    pub(super) async fn execute_scripts(
        &mut self,
        nav_deadline: tokio::time::Instant,
        wait_until: crate::lifecycle::WaitUntil,
    ) {
        tracing::info!(
            "execute_scripts called, js runtime exists: {}",
            self.js.is_some()
        );
        // Compute document base URL, respecting <base href>.
        let document_base = self.resolve_base_url();
        // Soft deadline on the fetch phase of script execution. Heavy SPAs
        // (GitHub, Linear, CodeSandbox) ship 50+ scripts and our serial
        // fetch + execute loop can blow past a 15-25s goto timeout.
        // Override via DITING_SCRIPT_DEADLINE_MS for slow networks.
        // The execution phase gets its own bounded budget armed after the
        // fetch phase (#79), while sharing `nav_deadline` (Moli `FetchDeadline`
        // invariant) so a trickling script fetch never runs into outer future
        // cancellation before arrived scripts, `DOMContentLoaded`, and `load` fire.
        let script_deadline_ms: u64 = std::env::var("DITING_SCRIPT_DEADLINE_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(6_000);
        let rem_before = |reserve_ms: u64| -> u64 {
            (nav_deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis() as u64)
                .saturating_sub(reserve_ms)
        };
        let initial_nav_rem_ms = rem_before(0);
        let exec_tail_reserve_ms = (initial_nav_rem_ms / 2).clamp(600, 4_500);
        let fetch_cap_ms = rem_before(exec_tail_reserve_ms);
        let now_start = tokio::time::Instant::now();
        let script_deadline = now_start + tokio::time::Duration::from_millis(script_deadline_ms);
        let nav_fetch_ceiling =
            (now_start + tokio::time::Duration::from_millis(fetch_cap_ms)).max(script_deadline);

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum ScriptKind {
            Classic,
            Module,
            ImportMap,
        }

        #[derive(Debug)]
        struct ScriptInfo {
            src: Option<String>,
            inline: String,
            is_defer: bool,
            is_async: bool,
            kind: ScriptKind,
            nid: u32,
            /// Document base URL at this element's parser encounter point.
            /// A later <base href> must not rebase an earlier import map
            /// (upstream 34373c3 temporal-base semantics).
            base_url: String,
            nonce: Option<String>,
            integrity: Option<String>,
            crossorigin: Option<String>,
            in_head: bool,
            blocking_render: bool,
        }

        let all_scripts = match &self.js {
            Some(js) => {
                let document_url = self.url_string();
                js.with_dom(|dom| {
                    let script_ids = super::load::collect_script_nodes(dom);
                    // Walk the tree once tracking the <base href> in effect at
                    // each script's encounter position.
                    let mut bases_at_script = std::collections::HashMap::new();
                    let mut active_base = Url::parse(&document_url).ok();
                    let mut found_base = false;
                    if let Some(root) = Some(dom.document()) {
                        for nid in dom.descendants(root) {
                            let Some(node) = dom.get_node(nid) else {
                                continue;
                            };
                            let Some(name) = node.as_element() else {
                                continue;
                            };
                            if name.local.as_str() == "base" && !found_base {
                                if let Some(href) = node.get_attribute("href") {
                                    found_base = true;
                                    if let Some(resolved) =
                                        active_base.as_ref().and_then(|base| base.join(href).ok())
                                    {
                                        active_base = Some(resolved);
                                    }
                                }
                            } else if name.local.as_str() == "script" {
                                bases_at_script.insert(
                                    nid.raw(),
                                    active_base
                                        .as_ref()
                                        .map(ToString::to_string)
                                        .unwrap_or_else(|| document_url.clone()),
                                );
                            }
                        }
                    }
                    let mut scripts = Vec::new();

                    for sid in script_ids {
                        if let Some(node) = dom.get_node(sid) {
                            let src = super::load::script_external_url(&node);
                            let classified = diting_js::module_loader::classify_script_attributes(
                                node.get_attribute("type"),
                                node.get_attribute("language"),
                                node.get_attribute("for"),
                                node.get_attribute("event"),
                            );
                            let is_defer = node.get_attribute("defer").is_some();
                            let is_async = node.get_attribute("async").is_some();
                            let kind = match classified {
                                "module" => ScriptKind::Module,
                                "importmap" => ScriptKind::ImportMap,
                                "classic" => {
                                    // HTML §4.12.1.1 step 15: a module-capable UA MUST NOT
                                    // execute classic scripts carrying the `nomodule` attribute.
                                    if node.get_attribute("nomodule").is_some() {
                                        continue;
                                    }
                                    ScriptKind::Classic
                                }
                                _ => continue,
                            };

                            let inline_code = if src.is_none() {
                                dom.text_content(sid)
                            } else {
                                String::new()
                            };

                            if matches!(kind, ScriptKind::ImportMap)
                                || src.is_some()
                                || !inline_code.trim().is_empty()
                            {
                                let in_head = dom.ancestors(sid).into_iter().any(|anc| {
                                    dom.get_node(anc).is_some_and(|n| {
                                        n.as_element().is_some_and(|e| e.local.as_str() == "head")
                                    })
                                });
                                let blocking_render =
                                    node.get_attribute("blocking").is_some_and(|b| {
                                        b.split_ascii_whitespace()
                                            .any(|t| t.eq_ignore_ascii_case("render"))
                                    });
                                scripts.push(ScriptInfo {
                                    src,
                                    inline: inline_code,
                                    is_defer,
                                    is_async,
                                    kind,
                                    nid: sid.raw(),
                                    base_url: bases_at_script
                                        .get(&sid.raw())
                                        .cloned()
                                        .unwrap_or_else(|| document_url.clone()),
                                    nonce: node.get_attribute("nonce").map(str::to_string),
                                    integrity: node.get_attribute("integrity").map(str::to_string),
                                    crossorigin: node
                                        .get_attribute("crossorigin")
                                        .map(str::to_string),
                                    in_head,
                                    blocking_render,
                                });
                            }
                        }
                    }
                    scripts
                })
                .unwrap_or_default()
            }
            None => return,
        };

        // Parser-order script visibility (#120): Chrome executes a classic
        // script before the parser has inserted any LATER script elements, so
        // self-locating loaders (KISSY reverse-scans
        // getElementsByTagName('script') for their own tag) must not see them.
        // Our pipeline parses the whole document first, so we emulate the
        // contract with a JS-side ceiling: script queries drop parser scripts
        // positioned after the running one (bootstrap.js _parserVisibleIds).
        // The order list comes from the DOM script query — every <script>
        // element in the document, including empty/foreign-type ones the
        // execution list below legitimately skips.
        let parser_order: Vec<u32> = match &self.js {
            Some(js) => js
                .with_dom(|dom| {
                    super::load::collect_script_nodes(dom)
                        .into_iter()
                        .map(|sid| sid.raw())
                        .collect::<Vec<u32>>()
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let parser_idx: std::collections::HashMap<u32, usize> = parser_order
            .iter()
            .enumerate()
            .map(|(i, nid)| (*nid, i))
            .collect();
        let (script_doc_pos, deferred_meta_csp) = (!self.bypass_csp)
            .then(|| {
                self.js
                    .as_ref()?
                    .with_dom(super::scripts_security::collect_deferred_meta_csp)
            })
            .flatten()
            .unwrap_or_default();
        let mut next_deferred_meta = 0usize;

        // Import maps register before any module graph starts (upstream
        // 34373c3). Parser-discovered maps merge in encounter order using the
        // base URL in effect at each element; a later map cannot rebind a
        // specifier an earlier resolution already observed.
        for script in &all_scripts {
            if script.kind == ScriptKind::ImportMap {
                if script.src.is_some() {
                    tracing::warn!("External import maps are not supported");
                    continue;
                }
                if let Some(js) = &self.js {
                    if let Err(error) = js.add_import_map(&script.inline, &script.base_url) {
                        tracing::warn!("Ignoring invalid import map: {}", error);
                    }
                }
            }
        }

        #[derive(Debug, Clone, Copy)]
        enum PostParseItem {
            Classic(usize),
            Module(usize),
        }

        let mut all_to_execute: Vec<ScriptInfo> = Vec::new();
        let mut sync_classic_indices: Vec<usize> = Vec::new();
        let mut deferred_queue: Vec<PostParseItem> = Vec::new();
        let mut async_queue: Vec<PostParseItem> = Vec::new();
        let mut module_scripts: Vec<ScriptInfo> = Vec::new();

        for script in all_scripts {
            match script.kind {
                ScriptKind::ImportMap => continue,
                ScriptKind::Module => {
                    let mod_idx = module_scripts.len();
                    if script.is_async {
                        async_queue.push(PostParseItem::Module(mod_idx));
                    } else {
                        deferred_queue.push(PostParseItem::Module(mod_idx));
                    }
                    module_scripts.push(script);
                }
                ScriptKind::Classic => {
                    let c_idx = all_to_execute.len();
                    // WHATWG HTML §4.12.1.1: inline classic scripts ignore
                    // `defer` and `async`; on external classic scripts `async`
                    // takes precedence over `defer`.
                    if script.src.is_some() && script.is_async {
                        async_queue.push(PostParseItem::Classic(c_idx));
                    } else if script.src.is_some() && script.is_defer {
                        deferred_queue.push(PostParseItem::Classic(c_idx));
                    } else {
                        sync_classic_indices.push(c_idx);
                    }
                    all_to_execute.push(script);
                }
            }
        }

        tracing::info!(
            "Found {} sync-classic + {} deferred (classic+module) + {} async (classic+module) scripts",
            sync_classic_indices.len(),
            deferred_queue.len(),
            async_queue.len()
        );

        let mut resolved: Vec<(usize, String)> = Vec::new();
        let mut fetch_tasks: Vec<(usize, String, diting_net::ResourceType)> = Vec::new();

        for (i, script) in all_to_execute.iter().enumerate() {
            if let Some(src_url) = &script.src {
                let full_url = if src_url.starts_with("http://") || src_url.starts_with("https://")
                {
                    src_url.clone()
                } else if let Some(base) = &document_base {
                    base.join(src_url)
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| src_url.clone())
                } else {
                    src_url.clone()
                };

                if !subresource_allowed(self.url.as_ref(), &full_url) {
                    // Block file://, data:, javascript:, and other
                    // off-origin schemes from being injected as a
                    // <script src>. Without this an http page can
                    // include <script src="file:///etc/passwd"> and
                    // see the body parsed as JS source.
                    tracing::warn!(
                        "blocking cross-scheme <script src>: page={} src={}",
                        self.url_string(),
                        full_url,
                    );
                    continue;
                }
                if self.url_blocked(&full_url) {
                    tracing::info!("Blocked script by Network.setBlockedURLs: {}", full_url);
                    continue;
                }
                if let Some(js) = &self.js {
                    let allowed = Url::parse(&full_url).ok().is_some_and(|u| {
                        js.csp_allows_external_script(&u, script.nonce.as_deref())
                    });
                    if !allowed {
                        tracing::info!("Blocked external script by CSP: {}", full_url);
                        continue;
                    }
                }
                let script_rt =
                    diting_net::ResourceType::for_script(false, script.crossorigin.as_deref());
                resolved.push((i, full_url.clone()));
                fetch_tasks.push((i, full_url, script_rt));
            }
        }

        // Deduplicate classic external `<script src>` network fetches by
        // `(full_url, script_rt)` while preserving exact per-element HTML5
        // execution order, SRI/CSP validation, and load-event dispatch: each
        // duplicate tag shares the single downloaded body (and consumes the
        // preload entry once) instead of issuing redundant wire requests.
        let mut dedup_tasks: Vec<(Vec<usize>, String, diting_net::ResourceType)> =
            Vec::with_capacity(fetch_tasks.len());
        let mut dedup_key_idx: std::collections::HashMap<
            (String, diting_net::ResourceType),
            usize,
        > = std::collections::HashMap::new();
        for (idx, url, script_rt) in fetch_tasks {
            if let Some(&slot) = dedup_key_idx.get(&(url.clone(), script_rt)) {
                dedup_tasks[slot].0.push(idx);
            } else {
                let slot = dedup_tasks.len();
                dedup_key_idx.insert((url.clone(), script_rt), slot);
                dedup_tasks.push((vec![idx], url, script_rt));
            }
        }

        // Snapshot `<link rel="preload" as="script">` handles from the t=0
        // preload map BEFORE `<script src>` removes its entries so both shared
        // URLs (`<script src="X">` + `<link rel="preload" as="script" href="X">`)
        // and preload-only dynamic bundles (`<link rel="preload" as="script" href="Y">`)
        // can be handed into `JsRuntime` before `__prepareInitialStylesheets()`.
        let doc_script_preloads: std::collections::HashMap<
            (String, diting_net::ResourceType),
            diting_js::ops::DocumentScriptPreload,
        > = if !self.preloaded_scripts.is_empty() {
            let page_url_opt = self.url.as_ref();
            let keys = self
                .js
                .as_ref()
                .and_then(|js| {
                    js.with_dom(|dom| {
                        super::preload::collect_preload_as_script_keys(
                            dom,
                            page_url_opt,
                            document_base.as_ref(),
                            |u| self.url_blocked(u),
                        )
                    })
                })
                .unwrap_or_default();
            let mut map = std::collections::HashMap::with_capacity(keys.len());
            for key in keys {
                if let Some(p) = self.preloaded_scripts.get(&key) {
                    map.insert(key, p.document_preload_handle());
                }
            }
            map
        } else {
            std::collections::HashMap::new()
        };

        let transport = self.subresource_transport();
        let doc_referrer = self.url.as_ref().map(|u| u.to_string());
        let external_total = dedup_tasks.len();
        // Split classic external fetches into two HTML §4.12.1.1 waves:
        // - Wave 1 (`sync_defer_tasks`): parse-blocking sync-classic and defer
        //   scripts. Executed immediately once landed, never stalled behind
        //   slow `<script async>` chunks or cross-site async trackers.
        // - Wave 2 (`async_only_tasks`): `<script async>` scripts (whose t=0
        //   preloads keep running in the background while sync, module, and
        //   defer phases execute). Same-site async bundles keep full blocking
        //   protection (Gatsby/Webpack/Grommet); cross-site async trackers use
        //   ASYNC_ONLY_GRACE once same-site async entries settle.
        let mut sync_defer_tasks = Vec::new();
        let mut async_only_tasks = Vec::new();
        for (indices, url, script_rt) in dedup_tasks {
            let preloaded = self.preloaded_scripts.remove(&(url.clone(), script_rt));
            let is_non_async = indices.iter().any(|&idx| {
                let s = &all_to_execute[idx];
                !(s.src.is_some() && s.is_async)
            });
            if is_non_async {
                sync_defer_tasks.push(super::preload::ClassicFetchTask {
                    indices,
                    url,
                    script_rt,
                    preloaded,
                    blocking: true,
                });
            } else {
                let same_site = self.url.as_ref().is_some_and(|doc_url| {
                    url::Url::parse(&url)
                        .ok()
                        .is_some_and(|u| diting_net::is_same_site(doc_url, &u))
                });
                async_only_tasks.push(super::preload::ClassicFetchTask {
                    indices,
                    url,
                    script_rt,
                    preloaded,
                    blocking: same_site,
                });
            }
        }

        const SCRIPT_FETCH_BACKSTOP: tokio::time::Duration = tokio::time::Duration::from_secs(120);
        const ASYNC_ONLY_GRACE: tokio::time::Duration = tokio::time::Duration::from_millis(400);
        let fetch_backstop = (script_deadline
            + SCRIPT_FETCH_BACKSTOP
                .saturating_sub(tokio::time::Duration::from_millis(script_deadline_ms)))
        .min(nav_fetch_ceiling);
        let external_module_total = module_scripts
            .iter()
            .filter(|s| {
                s.src
                    .as_deref()
                    .is_some_and(|src| !src.trim_start().starts_with("data:"))
            })
            .count();
        self.nav_progress
            .note_script_phase(external_total + external_module_total);
        let (wave1_results, wave1_cut) = super::preload::fetch_classic_script_wave(
            sync_defer_tasks,
            transport.clone(),
            doc_referrer.clone(),
            script_deadline,
            fetch_backstop,
            ASYNC_ONLY_GRACE,
            std::sync::Arc::clone(&self.nav_progress),
        )
        .await;
        if wave1_cut {
            tracing::warn!(
                "execute_scripts: fetch deadline reached after {}/{} script bodies \
                 arrived; the {} arrived bodies and all inline scripts still execute \
                 on a fresh budget — raise via DITING_SCRIPT_DEADLINE_MS",
                self.nav_progress.script_arrivals(),
                external_total,
                self.nav_progress.script_arrivals(),
            );
        }

        let mut fetched: std::collections::HashMap<usize, (String, String, diting_net::Response)> =
            std::collections::HashMap::new();
        let mut intercept_ids: std::collections::HashMap<usize, String> =
            std::collections::HashMap::new();
        type FailedScriptRow = (String, String, diting_net::NetFailure, Option<String>);
        let page_url_snap = self.url.clone();
        let decode_wave = |entries: Vec<super::preload::ClassicFetchEntry>,
                           fetched: &mut std::collections::HashMap<
            usize,
            (String, String, diting_net::Response),
        >,
                           intercept_ids: &mut std::collections::HashMap<usize, String>|
         -> (
            Vec<diting_js::ops::ResourceTimingRecord>,
            Vec<FailedScriptRow>,
        ) {
            let mut script_timings = Vec::new();
            let mut failed_rows = Vec::new();
            for (indices, url, resp_res, rt, intercept_id) in entries {
                let resp = match resp_res {
                    Ok(r) => r,
                    Err((err_msg, mut failure)) => {
                        if matches!(failure, diting_net::NetFailure::Other) {
                            let low = err_msg.to_ascii_lowercase();
                            const MAP: &[(&str, diting_net::NetFailure)] = &[
                                ("blockedbyclient", diting_net::NetFailure::BlockedByClient),
                                ("aborted", diting_net::NetFailure::Aborted),
                                (
                                    "internetdisconnected",
                                    diting_net::NetFailure::InternetDisconnected,
                                ),
                                (
                                    "connectionrefused",
                                    diting_net::NetFailure::ConnectionRefused,
                                ),
                                ("connectionreset", diting_net::NetFailure::ConnectionReset),
                                ("namenotresolved", diting_net::NetFailure::NameNotResolved),
                                ("timedout", diting_net::NetFailure::TimedOut),
                            ];
                            if let Some((_, nf)) = MAP.iter().find(|(k, _)| low.contains(k)) {
                                failure = nf.clone();
                            }
                        }
                        failed_rows.push((url, err_msg, failure, intercept_id));
                        continue;
                    }
                };
                let code = diting_net::decode_non_html(&resp.body, resp.content_type());
                let total_refs = indices.len();
                for (pos, idx) in indices.into_iter().enumerate() {
                    if let Some(ref iid) = intercept_id {
                        intercept_ids.insert(idx, iid.clone());
                    }
                    if let Some((start_ms, dur_ms)) = rt {
                        let s = all_to_execute.get(idx);
                        let rb = s.is_some_and(|s| {
                            s.blocking_render
                                || (s.src.is_some()
                                    && s.in_head
                                    && s.kind == ScriptKind::Classic
                                    && !s.is_defer
                                    && !s.is_async)
                        });
                        let is_cors = s.is_some_and(|s| s.crossorigin.is_some());
                        script_timings.push(super::load::build_rt_record(
                            &url,
                            "script",
                            &resp,
                            start_ms,
                            dur_ms,
                            rb,
                            page_url_snap.as_ref(),
                            is_cors,
                        ));
                    }
                    if pos + 1 == total_refs {
                        fetched.insert(idx, (url, code, resp));
                        break;
                    }
                    fetched.insert(idx, (url.clone(), code.clone(), resp.clone()));
                }
            }
            (script_timings, failed_rows)
        };
        let (wave1_timings, wave1_failed) =
            decode_wave(wave1_results, &mut fetched, &mut intercept_ids);
        for (url, err_msg, failure, intercept_id) in wave1_failed {
            let row_id = self.record_failed_network_event(&url, "GET", "Script", err_msg, failure);
            if let Some(pre) = intercept_id {
                self.rekey_network_row(&row_id, &pre);
            }
        }
        if let Some(js) = &mut self.js {
            js.push_resource_timings(wave1_timings);
        }

        // Spec: readyState is "loading" while parser-discovered scripts execute.
        // Scripts that check readyState === 'loading' will register DOMContentLoaded
        // listeners instead of calling their callback immediately.
        if let Some(js) = &mut self.js {
            if !doc_script_preloads.is_empty() {
                js.set_document_script_preloads(doc_script_preloads);
            }
            let _ = js.execute_script(
                "<ready-state>",
                "globalThis.__documentReadyState__ = 'loading';",
            );
            // #48: window named access must be live before ANY page script
            // runs — Chrome resolves id/name elements onto the global before
            // the first script, and a script's first statement may be a bare
            // identifier (`hero.focus()`), which never touches `document`.
            // The JS side is idempotent (_namedScanned), so this is a no-op
            // after the first navigation script phase.
            let _ = js.execute_script(
                "<named-boot>",
                "globalThis._namedBoot&&globalThis._namedBoot();",
            );
            // The document URL (including its fragment) is stamped after the
            // JS snapshot boots, so :target is still empty until this runs.
            // Page scripts and the load listener both read it.
            let _ = js.execute_script(
                "<css-target>",
                "if (typeof __diting_syncCssTarget === 'function') __diting_syncCssTarget();",
            );
            // Parser-built stylesheets never pass through the JS insertion
            // hooks (js/bootstrap.js), so their load events only fire if we
            // enumerate them here — before the script loop, so inline scripts
            // that register listeners still catch the queued tasks, matching
            // Chrome's task-after-sheet-applies ordering.
            let _ = js.execute_script(
                "<initial-sheets>",
                "if (typeof __prepareInitialStylesheets === 'function') __prepareInitialStylesheets();",
            );
        }

        // CDP `Page.addScriptToEvaluateOnNewDocument` contract: preload
        // sources must run BEFORE any of the page's own scripts. This is
        // also where puppeteer's `exposeFunction` wrapper installs itself —
        // if preload runs after page scripts, every early binding call
        // hits an undefined function and silently no-ops.
        let preload_sources = self.preload_scripts.clone();
        static ENV_INIT_SCRIPT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let env_init = ENV_INIT_SCRIPT.get_or_init(env_init_script_source);
        // Same slot, different lifecycle: the signer gate's realm state
        // (seenAt/signed counters) must reset per navigation, so this one is
        // NOT a OnceLock — the source is, the object it defines is fresh
        // every page.
        static SIGNER_GATE_SOURCE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let signer_gate_src = SIGNER_GATE_SOURCE
            .get_or_init(env_signer_gate_source)
            .clone();
        if let Some(js) = &mut self.js {
            if let Some(source) = signer_gate_src.as_deref() {
                let _ = js.execute_script("<signer-gate>", source);
            }
            for source in &preload_sources {
                if let Err(e) = js.execute_script_guarded("<preload>", source.as_str()) {
                    tracing::debug!("Preload script error: {}", e);
                }
            }
            if let Some(source) = env_init.as_deref() {
                if let Err(e) = js.execute_script_guarded("<init-script>", source) {
                    tracing::debug!("Init script error: {}", e);
                }
            }
            // #120: hand bootstrap.js the document-order parser script list.
            // The ceiling starts at -1 (nothing hidden) and each classic
            // script's prologue bumps it to its own index.
            if let Ok(order) = serde_json::to_string(&parser_order) {
                let _ = js.execute_script(
                    "<parser-order>",
                    &format!(
                        "globalThis.__parserScriptOrder={o};\
                         globalThis.__parserScriptIdx=new Map(globalThis.__parserScriptOrder.map(function(n,i){{return[n,i];}}));\
                         globalThis.__parserScriptCeiling=-1;\
                         if(typeof _wrapEl==='function'){{for(var __pi=0;__pi<globalThis.__parserScriptOrder.length;__pi++){{var __se=_wrapEl(globalThis.__parserScriptOrder[__pi]);if(__se&&!__se._ditingPrepDoc)__se._ditingPrepDoc=document;}}}}",
                        o = order
                    ),
                );
            }
        }

        // #79: execution gets its own budget, armed AFTER the fetch phase.
        // The soft deadline bounds the serial classic loop; the watchdog is
        // the hard backstop for inline scripts, which run back-to-back with
        // no await between them, so neither the soft deadline (only checked
        // between scripts) nor the per-script guard can interrupt a page
        // burning the budget across many synchronous scripts (the real-world
        // SPA / anti-bot busy-loop hang — the xiaohongshu jsvmp-scan shape
        // that filed this issue).
        let lifecycle_close_reserve_ms = (rem_before(0) / 3).clamp(300, 800);
        let classic_exec_ms =
            script_deadline_ms.min(rem_before(lifecycle_close_reserve_ms).max(100));
        let exec_deadline =
            tokio::time::Instant::now() + tokio::time::Duration::from_millis(classic_exec_ms);
        let wd_grace_ms = rem_before(classic_exec_ms + 250).clamp(250, 1000);
        let mut exec_wd = self.js.as_mut().map(|js| {
            js.arm_watchdog(std::time::Duration::from_millis(
                classic_exec_ms + wd_grace_ms,
            ))
        });

        for (step_pos, &i) in sync_classic_indices.iter().enumerate() {
            let script = &all_to_execute[i];
            if tokio::time::Instant::now() >= exec_deadline
                || exec_wd.as_ref().is_some_and(|t| t.fired())
            {
                let burner = if step_pos > 0 {
                    sync_classic_indices
                        .get(step_pos - 1)
                        .and_then(|&prev| all_to_execute.get(prev))
                        .map(|s| match s.src.as_deref() {
                            Some(url) => format!("external {url}"),
                            None => format!("inline [nid {}, {} bytes]", s.nid, s.inline.len()),
                        })
                        .unwrap_or_else(|| "unknown".to_string())
                } else {
                    "the fetch phase alone (network)".to_string()
                };
                tracing::warn!(
                    "execute_scripts: classic budget ({}ms, DITING_SCRIPT_DEADLINE_MS) \
                     exhausted after {}; skipping {} remaining sync scripts",
                    script_deadline_ms,
                    burner,
                    sync_classic_indices.len() - step_pos,
                );
                break;
            }
            let spos = script_doc_pos
                .get(&script.nid)
                .copied()
                .unwrap_or(usize::MAX);
            super::scripts_security::flush_deferred_meta_csp(
                self.js.as_ref(),
                &deferred_meta_csp,
                &mut next_deferred_meta,
                spos,
            );
            if next_deferred_meta > 0
                && script.src.is_some()
                && super::scripts_security::external_script_blocked_after_meta(
                    self.js.as_ref(),
                    fetched.get(&i).map(|(u, _, _)| u.as_str()),
                    script.nonce.as_deref(),
                )
            {
                self.fire_parser_script_event(script.nid, "error");
                continue;
            }
            let ceiling = parser_idx.get(&script.nid).map(|x| *x as i64).unwrap_or(-1);
            self.run_classic_with_ctx(
                i,
                script.src.is_some(),
                &script.inline,
                script.nid,
                &script.base_url,
                ceiling,
                script_deadline_ms,
                ClassicScriptSecurity {
                    nonce: script.nonce.as_deref(),
                    integrity: script.integrity.as_deref(),
                    crossorigin: script.crossorigin.as_deref(),
                },
                &mut fetched,
                &intercept_ids,
            );
        }
        super::scripts_security::flush_deferred_meta_csp(
            self.js.as_ref(),
            &deferred_meta_csp,
            &mut next_deferred_meta,
            usize::MAX,
        );

        // #120: parsing is "done" for every later phase — deferred scripts,
        // module graphs, DCL/load handlers and the settle loop all run with
        // the full document visible. Also covers the budget-break path, where
        // the last classic script's ceiling would otherwise stay armed.
        if let Some(js) = &mut self.js {
            let _ = js.execute_script("<parser-clear>", "globalThis.__parserScriptCeiling=-1;");
        }

        if let Some(token) = exec_wd.take() {
            if let Some(js) = self.js.as_mut() {
                if js.disarm_watchdog(token) {
                    tracing::warn!(
                        "execute_scripts: classic script phase overran the watchdog; \
                         module + load phases continue on a recovered isolate"
                    );
                }
            }
        }

        let mut module_sources: std::collections::HashMap<
            String,
            Result<PrefetchedModule, String>,
        > = std::collections::HashMap::new();
        // (url, resource_type, blocking) — `blocking` marks entry modules
        // (deferred `<script type="module" src>`, same-site async modules, and
        // direct static imports of inline modules) so live streams outlive
        // `script_deadline` up to `mod_fetch_backstop`, while speculative
        // `<link rel="modulepreload">` hints and cross-site async modules use
        // `ASYNC_ONLY_GRACE` once entry modules settle.
        let mut network_urls: Vec<(String, diting_net::ResourceType, bool)> = Vec::new();
        let mut seen_urls: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut push_mod_url =
            |full_url: String, rt: diting_net::ResourceType, is_blocking: bool| {
                if let Some(&idx) = seen_urls.get(&full_url) {
                    network_urls[idx].2 |= is_blocking;
                } else {
                    let idx = network_urls.len();
                    seen_urls.insert(full_url.clone(), idx);
                    network_urls.push((full_url, rt, is_blocking));
                }
            };
        for script in &module_scripts {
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
            if full_url.starts_with("data:") {
                if let Some(body) = decode_data_uri(&full_url) {
                    let content_type = full_url
                        .strip_prefix("data:")
                        .and_then(|s| s.split(',').next())
                        .and_then(|m| m.split(';').next())
                        .unwrap_or("")
                        .to_string();
                    module_sources.insert(
                        full_url.clone(),
                        Ok(PrefetchedModule {
                            code: String::from_utf8_lossy(&body).into_owned(),
                            raw_bytes: body,
                            final_url: full_url,
                            content_type,
                        }),
                    );
                    continue;
                }
            }
            if full_url.starts_with("http://") || full_url.starts_with("https://") {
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
                push_mod_url(full_url, mod_rt, is_blocking);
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
            let preload_hrefs: Vec<(String, diting_net::ResourceType, Option<String>)> = self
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
                                let nonce = node.get_attribute("nonce").map(str::to_string);
                                (!href.is_empty()).then(|| (href.to_string(), rt, nonce))
                            })
                            .take(MAX_MODULEPRELOAD_HINTS)
                            .collect()
                    })
                })
                .unwrap_or_default();
            for (href, rt, nonce) in preload_hrefs {
                let full_url = resolve_module_specifier(&href, &doc_base);
                let csp_ok = self.js.as_ref().is_none_or(|js| {
                    Url::parse(&full_url)
                        .ok()
                        .is_some_and(|u| js.csp_allows_external_script(&u, nonce.as_deref()))
                });
                if (full_url.starts_with("http://") || full_url.starts_with("https://"))
                    && subresource_allowed(self.url.as_ref(), &full_url)
                    && !self.url_blocked(&full_url)
                    && csp_ok
                {
                    push_mod_url(full_url, rt, false);
                }
            }
            let doc_base_url = Url::parse(&doc_base).ok();
            let page_url_opt = self.url.as_ref();
            let inline_mod_imports: Vec<(String, diting_net::ResourceType)> = self
                .js
                .as_ref()
                .and_then(|js| {
                    js.with_dom(|dom| {
                        super::preload::collect_inline_module_import_urls(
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
                    push_mod_url(full_url, rt, true);
                }
            }
        }
        let referrer = self.url.as_ref().map(|u| u.to_string());
        let mod_fetch_ms = script_deadline_ms.min(rem_before(lifecycle_close_reserve_ms));
        let mod_script_deadline =
            tokio::time::Instant::now() + tokio::time::Duration::from_millis(mod_fetch_ms);
        let mod_nav_cap = nav_deadline
            .checked_sub(tokio::time::Duration::from_millis(
                lifecycle_close_reserve_ms,
            ))
            .unwrap_or(nav_deadline);
        let mod_fetch_backstop = fetch_backstop.max(mod_script_deadline).min(mod_nav_cap);
        let mut mod_tasks = Vec::with_capacity(network_urls.len());
        for (url, resource_type, blocking) in network_urls {
            let preloaded = self.preloaded_scripts.remove(&(url.clone(), resource_type));
            mod_tasks.push(ModuleFetchTask {
                url,
                resource_type,
                preloaded,
                blocking,
            });
        }
        self.preloaded_scripts.clear();
        let (fetched_mod_res, wave_inflight_handoff) = fetch_module_sources_wave(
            mod_tasks,
            self.subresource_transport(),
            self.url.clone(),
            referrer,
            mod_script_deadline,
            mod_fetch_backstop,
            ASYNC_ONLY_GRACE,
            std::sync::Arc::clone(&self.nav_progress),
        )
        .await;
        module_sources.extend(fetched_mod_res);
        if let Some(js) = &self.js {
            for (url, res) in &module_sources {
                if let Ok(entry) = res {
                    js.seed_module_cache_entry(
                        url.clone(),
                        entry.final_url.clone(),
                        entry.content_type.clone(),
                        entry.code.clone(),
                    );
                }
            }
            let mut combined_inflight = wave_inflight_handoff;
            if let Some(graph) = self.preloaded_module_graph.take() {
                let (completed, inflight) = graph.into_handoff();
                for (url, entry) in completed {
                    if !module_sources.contains_key(&url) {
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
        enum PlannedMod {
            Ext(String, u32, Option<String>),
            Inl(u32, String, Option<String>),
            Fail(u32),
        }
        let mut batch_roots: Vec<(String, Option<String>)> = Vec::new();
        let mut batch_idx_by_url: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut planned_by_mod: Vec<Option<(Option<usize>, PlannedMod)>> =
            Vec::with_capacity(module_scripts.len());
        for ms in &module_scripts {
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
                    let idx = *batch_idx_by_url.entry(final_u.clone()).or_insert_with(|| {
                        let i = batch_roots.len();
                        batch_roots.push((final_u.clone(), Some(entry.code.clone())));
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
                if let Some(js) = self.js.as_mut() {
                    if !js.csp_allows_inline_script(&ms.inline, ms.nonce.as_deref()) {
                        tracing::info!("Blocked inline module script [nid {}] by CSP", ms.nid);
                        planned_by_mod.push(None);
                        continue;
                    }
                    let spec = js.next_inline_module_specifier(&ms.base_url);
                    let idx = batch_roots.len();
                    batch_roots.push((spec.clone(), Some(ms.inline.clone())));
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

        let graph_budget_ms = script_deadline_ms
            .max(module_eval_budget_ms())
            .min(rem_before(lifecycle_close_reserve_ms / 2).max(100));
        let loaded_graphs = match self.js.as_mut() {
            Some(js) if !batch_roots.is_empty() => {
                js.preload_module_graphs(batch_roots, graph_budget_ms).await
            }
            _ => Vec::new(),
        };

        // Execute deferred scripts (interleaved classic `defer` + non-`async`
        // `<script type="module">` in exact document order per HTML §4.12.1.1),
        // then collect Wave 2 (`<script async>` classic bodies that continued
        // downloading in the background) and execute arrived `async` scripts.
        let post_parse_phase_ms = script_deadline_ms.min(rem_before(350).max(50));
        let post_parse_deadline =
            tokio::time::Instant::now() + tokio::time::Duration::from_millis(post_parse_phase_ms);
        let mut evaluated_modules: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        let mut async_only_tasks_opt = Some(async_only_tasks);
        'post_parse: for (wave_idx, queue) in [deferred_queue, async_queue].into_iter().enumerate()
        {
            if wave_idx == 1 {
                if let Some(async_tasks) = async_only_tasks_opt.take() {
                    if !async_tasks.is_empty() {
                        let (wave2_results, wave2_cut) = super::preload::fetch_classic_script_wave(
                            async_tasks,
                            transport.clone(),
                            doc_referrer.clone(),
                            script_deadline,
                            fetch_backstop,
                            ASYNC_ONLY_GRACE,
                            std::sync::Arc::clone(&self.nav_progress),
                        )
                        .await;
                        if wave2_cut {
                            tracing::warn!(
                                "execute_scripts: async fetch deadline reached after {}/{} script bodies \
                                 arrived; arrived async scripts still execute — raise via DITING_SCRIPT_DEADLINE_MS",
                                self.nav_progress.script_arrivals(),
                                external_total,
                            );
                        }
                        let (wave2_timings, wave2_failed) =
                            decode_wave(wave2_results, &mut fetched, &mut intercept_ids);
                        for (url, err_msg, failure, intercept_id) in wave2_failed {
                            let row_id = self.record_failed_network_event(
                                &url, "GET", "Script", err_msg, failure,
                            );
                            if let Some(pre) = intercept_id {
                                self.rekey_network_row(&row_id, &pre);
                            }
                        }
                        if let Some(js) = &mut self.js {
                            js.push_resource_timings(wave2_timings);
                        }
                    }
                }
            }
            for item in queue {
                if tokio::time::Instant::now() >= post_parse_deadline {
                    tracing::warn!(
                        "execute_scripts: post-parse script deadline reached, skipping remaining deferred/async scripts"
                    );
                    break 'post_parse;
                }
                match item {
                    PostParseItem::Classic(c_idx) => {
                        let script = &all_to_execute[c_idx];
                        self.run_classic_with_ctx(
                            c_idx,
                            script.src.is_some(),
                            &script.inline,
                            script.nid,
                            &script.base_url,
                            -1,
                            script_deadline_ms,
                            ClassicScriptSecurity {
                                nonce: script.nonce.as_deref(),
                                integrity: script.integrity.as_deref(),
                                crossorigin: script.crossorigin.as_deref(),
                            },
                            &mut fetched,
                            &intercept_ids,
                        );
                    }
                    PostParseItem::Module(m_idx) => {
                        let Some(Some((batch_idx_opt, plan))) =
                            planned_by_mod.get_mut(m_idx).map(Option::take)
                        else {
                            continue;
                        };
                        if let PlannedMod::Fail(nid) = plan {
                            if !self.script_moved_from_prep_doc(nid) {
                                self.fire_parser_script_event(nid, "error");
                            }
                            continue;
                        }
                        let (Some(bi), Some(graph_res)) = (
                            batch_idx_opt,
                            batch_idx_opt.and_then(|i| loaded_graphs.get(i)),
                        ) else {
                            continue;
                        };
                        let budget = module_eval_budget_ms().min(rem_before(300).max(50));
                        match (plan, graph_res) {
                            (PlannedMod::Ext(url, nid, nonce), Ok(mid)) => {
                                if self.script_moved_from_prep_doc(nid) {
                                    continue;
                                }
                                if !evaluated_modules.insert(bi) {
                                    self.fire_parser_script_event(nid, "load");
                                    continue;
                                }
                                self.set_script_ctx(1, &url, nonce.as_deref(), Some(&url));
                                let res = match self.js.as_mut() {
                                    Some(js) => Some(
                                        js.evaluate_loaded_module(
                                            *mid,
                                            budget,
                                            &format!("Module {url}"),
                                        )
                                        .await,
                                    ),
                                    None => None,
                                };
                                self.set_script_ctx(0, "", None, None);
                                if let Some(Ok(())) = res {
                                    let em = std::collections::HashMap::new();
                                    self.record_network_event(
                                        &url, "GET", "Script", 200, &em, &em, 0,
                                    );
                                    self.fire_parser_script_event(nid, "load");
                                } else if let Some(Err(e)) = res {
                                    tracing::warn!("ES module error ({}): {}", url, e);
                                    self.fire_parser_script_event(nid, "load");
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
                                if let Some(js) = self.js.as_mut() {
                                    if let Err(e) = js
                                        .evaluate_loaded_module(*mid, budget, "Inline module")
                                        .await
                                    {
                                        tracing::warn!("Inline ES module error: {}", e);
                                    }
                                }
                                self.set_script_ctx(0, "", None, None);
                            }
                            (PlannedMod::Inl(nid, base, _), Err(e)) => {
                                tracing::warn!("Inline ES module error: {}", e);
                                self.handle_module_graph_err(nid, e, &base, false);
                            }
                            (PlannedMod::Fail(nid), _) => {
                                if !self.script_moved_from_prep_doc(nid) {
                                    self.fire_parser_script_event(nid, "error");
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(js) = &mut self.js {
            // Promote any completed speculative module preloads into the ready
            // cache and drop still-pending unimported ones so leftover hung
            // `<link rel="modulepreload">` fetches cannot stall post-load
            // settle or `NetworkIdle`.
            js.clear_pending_module_preloads();
            // Spec order: readyState -> interactive, fire DOMContentLoaded on
            // both document and window. The window `load` event intentionally
            // does NOT fire here: script elements — parser-inserted and
            // dynamically-inserted alike — delay the load event until they
            // execute (#44), so load waits for the settle loop below. A
            // listener registered by a late-arriving dynamic script
            // (proxydetect-style visual suites hang their whole scheduler on
            // `window.addEventListener("load", …)`) must catch the event.
            // A page's DOMContentLoaded listener can spin exactly like a
            // script can — without a bound it would pin this synchronous
            // execute_script (and the whole session thread) forever. 5s
            // matches the per-script guard.
            let dcl_wd = js.arm_watchdog(std::time::Duration::from_secs(5));
            let _ = js.execute_script("<dcl-events>",
                "globalThis.__documentReadyState__ = 'interactive';\n\
                 try { var __dcl = new Event('DOMContentLoaded', {bubbles:true,cancelable:false}); if (typeof __diting_markTrusted === 'function') __diting_markTrusted(__dcl); document.dispatchEvent(__dcl); } catch(e) {}");
            js.disarm_watchdog(dcl_wd);
        }

        if wait_until == crate::lifecycle::WaitUntil::DomContentLoaded {
            // Caller explicitly asked for DOMContentLoaded: flush immediate
            // microtasks / DCL callbacks briefly and return without blocking
            // on pre-load settle, `window.load`, or post-load settle.
            self.settle_until_idle(50).await;
            return;
        }

        // (#44) Give dynamically-inserted scripts their landing window before
        // load fires, bounded so `load` still fires inside `nav_deadline`.
        let pre_load_ceil = nav_deadline.checked_sub(tokio::time::Duration::from_millis(300));
        self.settle_pending_work_until(pre_load_ceil, None).await;

        if self.pending_parser_media.is_empty() {
            if let Some(js) = &mut self.js {
                // (#44) Now that the settle loop has let dynamically-inserted
                // scripts land and execute, the load lifecycle closes: readyState
                // flips to complete and load fires. The dispatch fires every
                // handler path exactly once, with a real Event: the window.onload
                // property via __windowOnHandlers, and the `<body onload="...">`
                // content attribute via the body-reflecting fallback in the
                // window dispatch wrapper (the #37 contract — byte-WAF challenge
                // pages drive their whole PoW from `<body onload="readygo()">`).
                // A load listener can spin exactly like a script can, so the 5s
                // watchdog bound carries over.
                let load_wd = js.arm_watchdog(std::time::Duration::from_secs(5));
                let _ = js.execute_script("<load-events>",
                    "globalThis.__documentReadyState__ = 'complete';\n\
                     try { var __ld = new Event('load', {bubbles:false,cancelable:false}); if (typeof __diting_markTrusted === 'function') __diting_markTrusted(__ld); window.dispatchEvent(__ld); } catch(e) {}");
                js.disarm_watchdog(load_wd);
            }

            // Load handlers routinely kick off their own async work: the
            // byte-WAF PoW spins a setInterval from `<body onload="readygo()">`
            // that ends in a location.reload(), analytics fire fetches. Bound
            // this post-load window tighter (1s dynamic cap) so lazy telemetry
            // chunks never double-bill navigation time after `load` already fired.
            let post_load_ceil = nav_deadline.checked_sub(tokio::time::Duration::from_millis(80));
            self.settle_pending_work_until(post_load_ceil, Some(1_000))
                .await;
        }
    }
}
