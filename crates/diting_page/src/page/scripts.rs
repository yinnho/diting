//! Script execution pipeline for the loaded document: inline/external scripts,
//! ES module graphs, module eval budgets and the env init hook. Split from
//! page/mod.rs (ARCHITECTURE.md P2 batch 3); behavior unchanged. This
//! module names the fetch policy and the eval budget a script run uses.

pub(super) mod helpers;
mod phases;

use std::collections::{HashMap, HashSet};

use url::Url;

use super::Page;
use super::load::subresource_allowed;
use super::preload::ClassicFetchTask;
use super::scripts_security::{ClassicScriptSecurity, env_init_script_source};
#[cfg(test)]
pub(super) use helpers::{env_init_script_from, module_eval_budget_from};

const ASYNC_ONLY_GRACE: tokio::time::Duration = tokio::time::Duration::from_millis(50);

fn rem_before_deadline(nav_deadline: tokio::time::Instant, reserve_ms: u64) -> u64 {
    (nav_deadline
        .saturating_duration_since(tokio::time::Instant::now())
        .as_millis() as u64)
        .saturating_sub(reserve_ms)
}

/// Adaptive soft script-fetch deadline when `DITING_SCRIPT_DEADLINE_MS` is unset:
/// preserves the 6s default on standard 15s navigations while giving 30-45s
/// callers up to 14s so 40+ script SPAs do not starve on slow networks.
pub(super) fn default_script_deadline_ms(initial_nav_rem_ms: u64) -> u64 {
    initial_nav_rem_ms
        .saturating_mul(2)
        .saturating_div(5)
        .clamp(6_000, 14_000)
}

/// Derive the per-script V8 watchdog limit for one classic `<script>` inside a
/// phase bounded by `phase_budget_ms` with `rem_phase_ms` remaining.
///
/// - Explicit execution-policy caps (`ui-compositor` / `ui-check` / WebDriver)
///   are honored verbatim.
/// - The final script in the queue may use the full remaining phase budget
///   (including any `DITING_SCRIPT_DEADLINE_MS` override) so heavy entry
///   bundles are not killed at 5s while `classic budget` still has headroom.
/// - Earlier scripts when more classic scripts follow keep a bounded share
///   (`max(5s, 2/3 of phase budget)`, capped at `8s`, and bounded by `rem`) so
///   a wedged middle script (e.g. an infinite loop or hanging sync XHR) cannot
///   starve footer scripts or lifecycle events.
pub(super) fn classic_per_script_timeout_ms(
    policy_timeout_ms: Option<u64>,
    rem_phase_ms: u64,
    phase_budget_ms: u64,
    remaining_scripts: usize,
) -> u64 {
    if let Some(ms) = policy_timeout_ms {
        return ms;
    }
    let rem = rem_phase_ms.max(100);
    if remaining_scripts <= 1 {
        rem.min(phase_budget_ms.max(5_000))
    } else {
        let share = phase_budget_ms
            .saturating_mul(2)
            .saturating_div(3)
            .clamp(5_000, 8_000);
        rem.min(share)
    }
}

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
    charset: Option<String>,
    referrer_policy: Option<String>,
    in_head: bool,
    blocking_render: bool,
}

#[derive(Debug, Clone, Copy)]
enum PostParseItem {
    Classic(usize),
    Module(usize),
}

fn script_meta_for_decode(
    all_to_execute: &[ScriptInfo],
    idx: usize,
) -> Option<helpers::ScriptMetaForDecode<'_>> {
    all_to_execute
        .get(idx)
        .map(|s| helpers::ScriptMetaForDecode {
            charset: s.charset.as_deref(),
            blocking_render: s.blocking_render,
            is_sync_head_classic: s.src.is_some()
                && s.in_head
                && s.kind == ScriptKind::Classic
                && !s.is_defer
                && !s.is_async,
            is_cors: s.crossorigin.is_some(),
        })
}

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

    /// Register an internal host/CDP preload hook that runs with
    /// `CDP_BRIDGE_PRIVILEGED` before user init scripts and page scripts.
    pub fn add_privileged_preload_script(&mut self, script: String) {
        self.privileged_preload_scripts.push(script);
    }

    /// Drop the newest host-privileged preload registration matching `script`.
    pub fn remove_privileged_preload_script(&mut self, script: &str) -> bool {
        match self
            .privileged_preload_scripts
            .iter()
            .rposition(|s| s == script)
        {
            Some(i) => {
                self.privileged_preload_scripts.remove(i);
                true
            }
            None => false,
        }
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

    #[allow(clippy::too_many_arguments)]
    fn run_classic_with_ctx(
        &mut self,
        idx: usize,
        script: &ScriptInfo,
        ceiling: i64,
        deadline_ms: u64,
        per_script_timeout_ms: u64,
        fetched: &mut HashMap<usize, (String, String, diting_net::Response)>,
        intercept_ids: &HashMap<usize, String>,
        sweep_ctx: &mut helpers::ParserClassicSweepCtx,
    ) {
        if self.script_moved_from_prep_doc(script.nid) {
            return;
        }
        let is_ext = script.src.is_some();
        if let Some(raw_src) = script
            .src
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let eff_base = (!script.base_url.is_empty())
                .then(|| Url::parse(&script.base_url).ok())
                .flatten();
            let base_ref = eff_base.as_ref().or(self.url.as_ref());
            let full_url = if raw_src.starts_with("http://") || raw_src.starts_with("https://") {
                raw_src.to_string()
            } else if let Some(b) = base_ref {
                b.join(raw_src)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| raw_src.to_string())
            } else {
                raw_src.to_string()
            };
            if let Some(js) = &mut self.js
                && js.has_csp()
            {
                let allowed = Url::parse(&full_url)
                    .ok()
                    .is_none_or(|u| js.csp_allows_external_script(&u, script.nonce.as_deref()));
                if js.has_csp_violations() {
                    js.flush_csp_violations(Some(script.nid), 0, 0);
                }
                if !allowed {
                    tracing::info!("Blocked external script by CSP: {}", full_url);
                    self.fire_parser_script_event(script.nid, "error", ceiling > 0);
                    return;
                }
            }
        }
        let (cb, cr) = if is_ext {
            fetched
                .get(&idx)
                .map(|(u, _, r)| (r.url.to_string(), Some(u.clone())))
                .unwrap_or_else(|| (script.base_url.clone(), None))
        } else {
            (script.base_url.clone(), None)
        };
        let sec = ClassicScriptSecurity {
            nonce: script.nonce.as_deref(),
            integrity: script.integrity.as_deref(),
            crossorigin: script.crossorigin.as_deref(),
            referrer_policy: script.referrer_policy.as_deref(),
            base_url: &cb,
        };
        self.set_script_ctx(1, &cb, sec.nonce, cr.as_deref());
        self.run_classic_script_item(
            idx,
            is_ext,
            &script.inline,
            script.nid,
            ceiling,
            deadline_ms,
            per_script_timeout_ms,
            sec,
            fetched,
            intercept_ids,
            sweep_ctx,
        );
        self.set_script_ctx(0, "", None, None);
    }

    fn collect_document_scripts(&self) -> Option<Vec<ScriptInfo>> {
        let js = self.js.as_ref()?;
        let document_url = self.url_string();
        Some(
            js.with_dom(|dom| {
                let script_ids = super::load::collect_script_nodes(dom);
                // Walk the tree once tracking the <base href> in effect at
                // each script's encounter position.
                let mut bases_at_script = HashMap::new();
                let mut active_base = Url::parse(&document_url).ok();
                let mut found_base = false;
                for nid in dom.descendants(dom.document()) {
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
                let header_csp = self.js.as_ref().is_some_and(|j| j.has_header_csp());
                if header_csp {
                    for nid in dom.descendants(dom.document()) {
                        if dom.get_node(nid).is_some_and(|n| n.is_element()) {
                            dom.hide_nonce_if_present(nid);
                        }
                    }
                }
                let mut scripts = Vec::new();

                for sid in script_ids {
                    if let Some(node) = dom.get_node(sid) {
                        let src = super::load::script_external_url(&node);
                        let is_svg_script = node
                            .as_element()
                            .is_some_and(|e| e.ns.as_str() == "http://www.w3.org/2000/svg");
                        let classified = if is_svg_script {
                            diting_js::module_loader::classify_script_attributes(
                                node.get_attribute("type"),
                                None,
                                None,
                                None,
                            )
                        } else {
                            diting_js::module_loader::classify_script_attributes(
                                node.get_attribute("type"),
                                node.get_attribute("language"),
                                node.get_attribute("for"),
                                node.get_attribute("event"),
                            )
                        };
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
                            // HTML §4.12.1.1 / SVG2: child text content is the
                            // concatenation of direct child Text nodes only (not
                            // text inside nested elements such as nested `<script>`).
                            let mut buf = String::new();
                            for child in dom.children(sid) {
                                if let Some(cn) = dom.get_node(child)
                                    && let Some(t) = cn.text_content_of_text_node()
                                {
                                    buf.push_str(t);
                                }
                            }
                            buf
                        } else {
                            String::new()
                        };

                        if matches!(kind, ScriptKind::ImportMap)
                            || src.is_some()
                            || !inline_code.is_empty()
                        {
                            let in_head = dom.ancestors(sid).into_iter().any(|anc| {
                                dom.get_node(anc).is_some_and(|n| {
                                    n.as_element().is_some_and(|e| e.local.as_str() == "head")
                                })
                            });
                            let blocking_render = node.get_attribute("blocking").is_some_and(|b| {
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
                                nonce: dom.effective_nonce(sid),
                                integrity: node.get_attribute("integrity").map(str::to_string),
                                crossorigin: node.get_attribute("crossorigin").map(str::to_string),
                                charset: node.get_attribute("charset").map(str::to_string),
                                referrer_policy: node
                                    .get_attribute("referrerpolicy")
                                    .and_then(diting_js::ops::last_valid_referrer_token),
                                in_head,
                                blocking_render,
                            });
                        }
                    }
                }
                scripts
            })
            .unwrap_or_default(),
        )
    }

    fn snapshot_doc_script_preloads(
        &self,
        document_base: Option<&Url>,
    ) -> HashMap<(String, diting_net::ResourceType), diting_js::ops::DocumentScriptPreload> {
        if self.preloaded_scripts.is_empty() {
            return HashMap::new();
        }
        let page_url_opt = self.url.as_ref();
        let keys = self
            .js
            .as_ref()
            .and_then(|js| {
                js.with_dom(|dom| {
                    super::preload::collect_preload_as_script_keys(
                        dom,
                        page_url_opt,
                        document_base,
                        |u| self.url_blocked(u),
                    )
                })
            })
            .unwrap_or_default();
        let mut map = HashMap::with_capacity(keys.len());
        for key in keys {
            if let Some(p) = self.preloaded_scripts.get(&key) {
                map.insert(key, p.document_preload_handle());
            }
        }
        map
    }

    fn plan_classic_fetch_waves(
        &mut self,
        all_to_execute: &[ScriptInfo],
        document_base: Option<&Url>,
    ) -> (Vec<ClassicFetchTask>, Vec<ClassicFetchTask>, usize) {
        let mut fetch_tasks: Vec<(usize, String, diting_net::ResourceType)> = Vec::new();
        for (i, script) in all_to_execute.iter().enumerate() {
            if let Some(src_url) = &script.src {
                let effective_base = if !script.base_url.is_empty() {
                    Url::parse(&script.base_url).ok()
                } else {
                    None
                };
                let base_ref = effective_base.as_ref().or(document_base);
                let full_url = if src_url.starts_with("http://") || src_url.starts_with("https://")
                {
                    src_url.clone()
                } else if let Some(base) = base_ref {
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
                        js.csp_allows_external_script_quiet(&u, script.nonce.as_deref())
                    });
                    if !allowed {
                        tracing::info!(
                            "Blocked external script by CSP (pre-fetch skip): {}",
                            full_url
                        );
                        continue;
                    }
                }
                let script_rt =
                    diting_net::ResourceType::for_script(false, script.crossorigin.as_deref());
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
        let mut dedup_key_idx: HashMap<(String, diting_net::ResourceType), usize> = HashMap::new();
        for (idx, url, script_rt) in fetch_tasks {
            if let Some(&slot) = dedup_key_idx.get(&(url.clone(), script_rt)) {
                dedup_tasks[slot].0.push(idx);
            } else {
                let slot = dedup_tasks.len();
                dedup_key_idx.insert((url.clone(), script_rt), slot);
                dedup_tasks.push((vec![idx], url, script_rt));
            }
        }
        let external_total = dedup_tasks.len();

        // Split classic external fetches into two HTML §4.12.1.1 waves:
        // - Wave 1 (`sync_tasks`): parse-blocking sync-classic scripts.
        //   Executed immediately once landed, never stalled behind slow
        //   `<script async>` chunks or cross-site async trackers.
        // - Wave 2 (`post_parse_classic_tasks`): defer + async classic scripts
        //   whose t=0 preloads keep running in the background while sync and
        //   module phases execute.
        let mut sync_tasks = Vec::new();
        let mut post_parse_classic_tasks = Vec::new();
        for (indices, url, script_rt) in dedup_tasks {
            let preloaded = self.preloaded_scripts.remove(&(url.clone(), script_rt));
            let is_sync = indices.iter().any(|&idx| {
                let s = &all_to_execute[idx];
                !(s.src.is_some() && (s.is_async || s.is_defer))
            });
            let is_defer = indices.iter().any(|&idx| {
                let s = &all_to_execute[idx];
                s.src.is_some() && s.is_defer && !s.is_async
            });
            if is_sync {
                sync_tasks.push(ClassicFetchTask {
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
                post_parse_classic_tasks.push(ClassicFetchTask {
                    indices,
                    url,
                    script_rt,
                    preloaded,
                    blocking: is_defer || same_site,
                });
            }
        }
        (sync_tasks, post_parse_classic_tasks, external_total)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_sync_classic_scripts(
        &mut self,
        sync_classic_indices: &[usize],
        all_to_execute: &[ScriptInfo],
        parser_order: &[u32],
        parser_idx: &HashMap<u32, usize>,
        non_exec_script_nids: &[u32],
        script_doc_pos: &HashMap<u32, usize>,
        deferred_meta_csp: &[(usize, u32, String)],
        script_deadline_ms: u64,
        lifecycle_close_reserve_ms: u64,
        nav_deadline: tokio::time::Instant,
        fetched: &mut HashMap<usize, (String, String, diting_net::Response)>,
        intercept_ids: &HashMap<usize, String>,
        sweep_ctx: &mut helpers::ParserClassicSweepCtx,
        has_frames: bool,
        has_shadow: bool,
    ) {
        // #79: execution gets its own budget, armed AFTER the fetch phase.
        // The soft deadline bounds the serial classic loop; the watchdog is
        // the hard backstop for inline scripts, which run back-to-back with
        // no await between them, so neither the soft deadline (only checked
        // between scripts) nor the per-script guard can interrupt a page
        // burning the budget across many synchronous scripts (the real-world
        // SPA / anti-bot busy-loop hang — the xiaohongshu jsvmp-scan shape
        // that filed this issue).
        let policy = self.execution_policy();
        let classic_exec_ms = script_deadline_ms
            .min(rem_before_deadline(nav_deadline, lifecycle_close_reserve_ms).max(100));
        let exec_deadline =
            tokio::time::Instant::now() + tokio::time::Duration::from_millis(classic_exec_ms);
        let wd_grace_ms = if policy.strict_script_timeout {
            50
        } else {
            rem_before_deadline(nav_deadline, classic_exec_ms + 250).clamp(250, 1000)
        };
        let mut exec_wd = self.js.as_mut().map(|js| {
            js.arm_watchdog(std::time::Duration::from_millis(
                classic_exec_ms + wd_grace_ms,
            ))
        });

        let non_exec_set: HashSet<u32> = non_exec_script_nids.iter().copied().collect();
        let parser_slot_cap = self
            .js
            .as_ref()
            .and_then(|js| js.with_dom(|d| d.node_slot_count()))
            .unwrap_or(0);
        let mut marked_ceiling: usize = 0;
        let mut next_deferred_meta = 0usize;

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
                deferred_meta_csp,
                &mut next_deferred_meta,
                spos,
            );
            if (has_frames || has_shadow)
                && let Some(js) = &mut self.js
            {
                js.load_iframe_srcs_up_to(has_shadow, Some(script.nid));
            }
            let ceiling = parser_idx.get(&script.nid).map(|x| *x as i64).unwrap_or(-1);
            if ceiling > 0 {
                let ceil_u = (ceiling as usize).min(parser_order.len());
                if ceil_u > marked_ceiling {
                    let delta: Vec<u32> = parser_order[marked_ceiling..ceil_u]
                        .iter()
                        .copied()
                        .filter(|nid| !non_exec_set.contains(nid))
                        .collect();
                    marked_ceiling = ceil_u;
                    if !delta.is_empty()
                        && let Some(js) = &mut self.js
                    {
                        js.mark_parser_scripts_started(&delta);
                    }
                }
            }
            let rem_classic_ms = exec_deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis() as u64;
            let remaining_scripts = sync_classic_indices.len().saturating_sub(step_pos);
            let per_script_timeout_ms = classic_per_script_timeout_ms(
                policy.script_timeout_ms,
                rem_classic_ms,
                classic_exec_ms,
                remaining_scripts,
            );
            self.run_classic_with_ctx(
                i,
                script,
                ceiling,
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
                let msg = format!(
                    "JS_TIMEOUT: script exceeded {}ms limit",
                    per_script_timeout_ms
                );
                self.record_script_timeout_error(msg);
                break;
            }
            // HTML §13.2.6.4.7: if this script's `document.write()` emitted a
            // parser-blocking external `<script src>`, pause parser progression
            // until it fetches, executes, and drains any buffered written tail
            // before advancing to the next parser `<script>`.
            if self
                .js
                .as_mut()
                .is_some_and(|js| js.has_pending_write_blocking_script())
            {
                if let (Some(js), Some(wd)) = (self.js.as_mut(), exec_wd.take()) {
                    js.disarm_watchdog(wd);
                }
                while tokio::time::Instant::now() < exec_deadline {
                    let still_blocking = self
                        .js
                        .as_mut()
                        .is_some_and(|js| js.has_pending_write_blocking_script());
                    if !still_blocking {
                        break;
                    }
                    let rem_ms = exec_deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .as_millis()
                        .min(50) as u64;
                    if rem_ms == 0 {
                        break;
                    }
                    if let Some(js) = self.js.as_mut() {
                        let idle = js.run_event_loop_until_idle(rem_ms).await;
                        if idle && js.has_pending_write_blocking_script() {
                            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                        }
                    } else {
                        break;
                    }
                }
                let rem_ms = exec_deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64;
                if rem_ms > 0 {
                    exec_wd = self.js.as_mut().map(|js| {
                        js.arm_watchdog(std::time::Duration::from_millis(rem_ms + wd_grace_ms))
                    });
                }
            }
            // HTML §13.2.6: advance parser-insertion `MutationObserver`
            // notifications past nodes between this classic script and the
            // next parser classic script (or EOF).
            if let Some(js) = &mut self.js {
                let next_sync_nid = sync_classic_indices
                    .get(step_pos + 1)
                    .map(|&next_i| all_to_execute[next_i].nid);
                let next_ceiling = next_sync_nid
                    .and_then(|nid| parser_idx.get(&nid).map(|&idx| idx as i32))
                    .unwrap_or(-1);
                js.set_global_i32("__parserScriptCeiling", next_ceiling);
                js.notify_parser_nodes_inserted(script.nid, next_sync_nid, parser_slot_cap);
            }
        }
        super::scripts_security::flush_deferred_meta_csp(
            self.js.as_ref(),
            deferred_meta_csp,
            &mut next_deferred_meta,
            usize::MAX,
        );

        // #120: parsing is "done" for every later phase — deferred scripts,
        // module graphs, DCL/load handlers and the settle loop all run with
        // the full document visible. Also covers the budget-break path, where
        // the last classic script's ceiling would otherwise stay armed.
        if let Some(js) = &mut self.js {
            js.set_global_i32("__parserScriptCeiling", -1);
            if has_frames || has_shadow {
                js.load_iframe_srcs_up_to(has_shadow, None);
            }
        }

        if let Some(token) = exec_wd.take()
            && let Some(js) = self.js.as_mut()
            && js.disarm_watchdog(token)
        {
            if policy.strict_script_timeout {
                let msg = format!(
                    "JS_TIMEOUT: classic script phase exceeded {}ms limit",
                    classic_exec_ms
                );
                self.record_script_timeout_error(msg);
            } else {
                tracing::warn!(
                    "execute_scripts: classic script phase overran the watchdog; \
                             module + load phases continue on a recovered isolate"
                );
            }
        }
    }

    pub(super) async fn execute_scripts(
        &mut self,
        nav_deadline: tokio::time::Instant,
        wait_until: crate::lifecycle::WaitUntil,
        has_frames: bool,
        has_shadow: bool,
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
        let policy = self.execution_policy();
        let initial_nav_rem_ms = rem_before_deadline(nav_deadline, 0);
        let script_deadline_ms: u64 = if let Some(ms) = policy.script_timeout_ms {
            ms
        } else {
            std::env::var("DITING_SCRIPT_DEADLINE_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or_else(|| default_script_deadline_ms(initial_nav_rem_ms))
        };
        let exec_tail_reserve_ms = (initial_nav_rem_ms / 2).clamp(600, 4_500);
        let fetch_cap_ms = rem_before_deadline(nav_deadline, exec_tail_reserve_ms);
        let now_start = tokio::time::Instant::now();
        let script_deadline = now_start + tokio::time::Duration::from_millis(script_deadline_ms);
        let nav_fetch_ceiling =
            (now_start + tokio::time::Duration::from_millis(fetch_cap_ms)).max(script_deadline);

        let Some(all_scripts) = self.collect_document_scripts() else {
            return;
        };

        // Parser-order script visibility (#120): Chrome executes a classic
        // script before the parser has inserted any LATER script elements, so
        // self-locating loaders (KISSY reverse-scans
        // getElementsByTagName('script') for their own tag) must not see them.
        // Our pipeline parses the whole document first, so we emulate the
        // contract with a JS-side ceiling: script queries drop parser scripts
        // positioned after the running one (bootstrap.js _parserVisibleIds).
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
        let parser_idx: HashMap<u32, usize> = parser_order
            .iter()
            .enumerate()
            .map(|(i, nid)| (*nid, i))
            .collect();
        let exec_nids: HashSet<u32> = all_scripts.iter().map(|s| s.nid).collect();
        let non_exec_script_nids: Vec<u32> = parser_order
            .iter()
            .copied()
            .filter(|nid| !exec_nids.contains(nid))
            .collect();
        let (script_doc_pos, deferred_meta_csp) = (!self.bypass_csp)
            .then(|| {
                self.js
                    .as_ref()?
                    .with_dom(super::scripts_security::collect_deferred_meta_csp)
            })
            .flatten()
            .unwrap_or_default();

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
                if let Some(js) = &self.js
                    && let Err(error) = js.add_import_map(&script.inline, &script.base_url)
                {
                    tracing::warn!("Ignoring invalid import map: {}", error);
                }
            }
        }

        let mut all_to_execute: Vec<ScriptInfo> = Vec::new();
        let mut sync_classic_indices: Vec<usize> = Vec::new();
        let mut deferred_queue: Vec<PostParseItem> = Vec::new();
        let mut async_classic_indices: Vec<usize> = Vec::new();
        let mut module_scripts: Vec<ScriptInfo> = Vec::new();
        let mut async_module_specs: Vec<helpers::AsyncModuleSpec> = Vec::new();

        for script in all_scripts {
            match script.kind {
                ScriptKind::ImportMap => continue,
                ScriptKind::Module => {
                    if script.is_async {
                        async_module_specs.push(helpers::AsyncModuleSpec {
                            src: script.src,
                            inline: script.inline,
                            nid: script.nid,
                            base_url: script.base_url,
                            nonce: script.nonce,
                            integrity: script.integrity,
                            crossorigin: script.crossorigin,
                        });
                    } else {
                        let mod_idx = module_scripts.len();
                        deferred_queue.push(PostParseItem::Module(mod_idx));
                        module_scripts.push(script);
                    }
                }
                ScriptKind::Classic => {
                    let c_idx = all_to_execute.len();
                    // WHATWG HTML §4.12.1.1: inline classic scripts ignore
                    // `defer` and `async`; on external classic scripts `async`
                    // takes precedence over `defer`.
                    if script.src.is_some() && script.is_async {
                        async_classic_indices.push(c_idx);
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
            async_classic_indices.len() + async_module_specs.len()
        );

        // Snapshot `<link rel="preload" as="script">` handles from the t=0
        // preload map BEFORE `plan_classic_fetch_waves` consumes entries.
        let doc_script_preloads = self.snapshot_doc_script_preloads(document_base.as_ref());
        let (sync_tasks, post_parse_classic_tasks, external_total) =
            self.plan_classic_fetch_waves(&all_to_execute, document_base.as_ref());

        let transport = self.subresource_transport();
        let doc_referrer = self.url.as_ref().map(|u| u.to_string());
        const SCRIPT_FETCH_BACKSTOP: tokio::time::Duration = tokio::time::Duration::from_secs(120);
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
            .count()
            + async_module_specs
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
            sync_tasks,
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

        let doc_charset: Option<String> = self.js.as_mut().and_then(|js| js.document_charset());
        let mut fetched: HashMap<usize, (String, String, diting_net::Response)> = HashMap::new();
        let mut intercept_ids: HashMap<usize, String> = HashMap::new();
        let page_url_snap = self.url.clone();
        let (wave1_timings, wave1_failed, _) = helpers::decode_classic_wave(
            wave1_results,
            |idx| script_meta_for_decode(&all_to_execute, idx),
            doc_charset.as_deref(),
            page_url_snap.as_ref(),
            &mut fetched,
            &mut intercept_ids,
        );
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
            js.set_ready_state("loading");
            // #48: window named access must be live before ANY page script runs.
            js.call_global_void("_namedBoot");
            // The document URL (including its fragment) is stamped after the
            // JS snapshot boots, so :target is still empty until this runs.
            js.sync_css_target();
            // Parser-built stylesheets never pass through the JS insertion
            // hooks (js/bootstrap.js), so enumerate them before the script loop.
            js.call_global_void("__prepareInitialStylesheets");
        }

        // Host-internal CDP preload hooks run with bridge privilege BEFORE
        // unprivileged user `Page.addScriptToEvaluateOnNewDocument` scripts
        // and page scripts.
        let priv_preload_sources = self.privileged_preload_scripts.clone();
        let preload_sources = self.preload_scripts.clone();
        static ENV_INIT_SCRIPT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let env_init = ENV_INIT_SCRIPT.get_or_init(env_init_script_source);
        if let Some(js) = &mut self.js {
            for source in &priv_preload_sources {
                if let Err(e) = js.execute_privileged_script_guarded("<preload>", source.as_str()) {
                    tracing::debug!("Privileged preload script error: {}", e);
                }
            }
            for source in &preload_sources {
                if let Err(e) = js.execute_script_guarded("<preload>", source.as_str()) {
                    tracing::debug!("Preload script error: {}", e);
                }
            }
            if let Some(source) = env_init.as_deref()
                && let Err(e) = js.execute_script_guarded("<init-script>", source)
            {
                tracing::debug!("Init script error: {}", e);
            }
            // #120: hand bootstrap.js the document-order parser script list.
            js.init_parser_script_order(&parser_order, &non_exec_script_nids);
        }
        if self
            .js
            .as_ref()
            .is_some_and(|js| js.take_script_timed_out())
        {
            let msg = format!(
                "JS_TIMEOUT: preload script exceeded {}ms limit",
                self.effective_script_timeout_ms()
            );
            self.record_script_timeout_error(msg);
            return;
        }

        let lifecycle_close_reserve_ms = (rem_before_deadline(nav_deadline, 0) / 3).clamp(300, 800);
        let mut sweep_ctx = helpers::ParserClassicSweepCtx::default();
        self.run_sync_classic_scripts(
            &sync_classic_indices,
            &all_to_execute,
            &parser_order,
            &parser_idx,
            &non_exec_script_nids,
            &script_doc_pos,
            &deferred_meta_csp,
            script_deadline_ms,
            lifecycle_close_reserve_ms,
            nav_deadline,
            &mut fetched,
            &intercept_ids,
            &mut sweep_ctx,
            has_frames,
            has_shadow,
        )
        .await;
        if self.has_script_timeout_error() {
            return;
        }

        let doc_ref_policy = self
            .js
            .as_ref()
            .map(|js| js.sync_document_referrer_policy())
            .unwrap_or_default();
        let prepared_mods = self
            .prepare_and_load_module_graphs(
                &module_scripts,
                &async_module_specs,
                &doc_ref_policy,
                &mut sweep_ctx,
                script_deadline_ms,
                lifecycle_close_reserve_ms,
                fetch_backstop,
                nav_deadline,
            )
            .await;

        self.run_post_parse_and_lifecycle(phases::PostParseParams {
            all_to_execute,
            post_parse_classic_tasks,
            deferred_queue,
            async_classic_indices,
            async_module_specs,
            prepared_mods,
            fetched,
            intercept_ids,
            sweep_ctx,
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
        })
        .await;
    }
}

#[cfg(test)]
mod classic_budget_tests {
    use super::classic_per_script_timeout_ms;

    #[test]
    fn explicit_policy_timeout_always_wins() {
        assert_eq!(
            classic_per_script_timeout_ms(Some(500), 12_000, 12_000, 1),
            500
        );
        assert_eq!(classic_per_script_timeout_ms(Some(500), 100, 6_000, 5), 500);
    }

    #[test]
    fn final_script_uses_remaining_classic_budget() {
        // Final bundle on a 6s classic budget gets the remaining 5.9s instead
        // of dying at a hardcoded 5s while classic budget still has headroom.
        assert_eq!(classic_per_script_timeout_ms(None, 5_900, 6_000, 1), 5_900);
        // Final bundle on a 30s nav (12s classic budget) gets full remaining budget.
        assert_eq!(
            classic_per_script_timeout_ms(None, 11_800, 12_000, 1),
            11_800
        );
        // Explicit DITING_SCRIPT_DEADLINE_MS=20000 lets the final bundle use it.
        assert_eq!(
            classic_per_script_timeout_ms(None, 19_500, 20_000, 1),
            19_500
        );
        // Small phase deadline (2s) is honored rather than raised to 5s.
        assert_eq!(classic_per_script_timeout_ms(None, 1_900, 2_000, 1), 1_900);
    }

    #[test]
    fn middle_script_keeps_footer_headroom_when_more_scripts_follow() {
        // Standard 6s classic budget with scripts behind -> stays at 5s guard.
        assert_eq!(classic_per_script_timeout_ms(None, 5_900, 6_000, 3), 5_000);
        // 12s classic budget with scripts behind -> 2/3 share (8s), leaving >=4s for footer.
        assert_eq!(
            classic_per_script_timeout_ms(None, 11_900, 12_000, 3),
            8_000
        );
        // Large 20s budget still caps middle scripts at 8s so a wedged spinner
        // leaves headroom for later scripts and lifecycle events.
        assert_eq!(
            classic_per_script_timeout_ms(None, 19_500, 20_000, 3),
            8_000
        );
        // Never exceeds remaining phase time.
        assert_eq!(classic_per_script_timeout_ms(None, 2_400, 12_000, 3), 2_400);
    }
}
