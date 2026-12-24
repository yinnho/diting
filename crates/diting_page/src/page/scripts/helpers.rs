//! Helpers for `scripts.rs`: charset decoding for classic & module scripts,
//! module error reporting, synchronous trusted script event dispatch, and
//! arrival-order async module execution.

use std::collections::{HashMap, HashSet, VecDeque};

use url::Url;

use super::super::load::subresource_allowed;
use super::super::scripts_security::{
    normalize_newlines, open_tag_has_duplicate_or_unsafe_attr, scan_raw_html_tags, PrefetchedModule,
};
use super::super::Page;

/// Module evaluation budget (ms): the timeout driving a module's load + eval
/// to completion during the script phase. Default 10s;
/// `DITING_MODULE_EVAL_TIMEOUT_MS` raises it for slow module graphs
/// (dev-server HMR clients — obscura#531).
pub(in crate::page) fn module_eval_budget_ms() -> u64 {
    module_eval_budget_from(
        std::env::var("DITING_MODULE_EVAL_TIMEOUT_MS")
            .ok()
            .as_deref(),
    )
}

pub(in crate::page) fn module_eval_budget_from(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.min(3_600_000))
        .unwrap_or(10_000)
}

pub(in crate::page) fn resolve_module_specifier(src: &str, base_url: &str) -> String {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        src.to_string()
    } else {
        Url::parse(base_url)
            .ok()
            .and_then(|base| base.join(src).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| src.to_string())
    }
}

/// Engine-side init hook: `DITING_INIT_SCRIPT=<path>` runs its file
/// contents before any page script on every navigation (same slot as CDP
/// preloads).
pub(in crate::page) fn env_init_script_source() -> Option<String> {
    env_init_script_from(std::env::var("DITING_INIT_SCRIPT").ok().as_deref())
}

pub(in crate::page) fn env_init_script_from(path: Option<&str>) -> Option<String> {
    let source = path.and_then(|p| std::fs::read_to_string(p).ok())?;
    if source.trim().is_empty() {
        None
    } else {
        Some(source)
    }
}

/// Per-navigation cache shared across classic script execution: avoids cloning
/// and rescanning the full raw HTML for every inline `<script>` and drives the
/// incremental pure-Rust parser CSP sweep.
#[derive(Default)]
pub(in crate::page) struct ParserClassicSweepCtx {
    pub(in crate::page) raw_html_loaded: bool,
    pub(in crate::page) raw_html: Option<String>,
    pub(in crate::page) inline_script_meta_inited: bool,
    pub(in crate::page) inline_script_meta: HashMap<u32, (bool, u32, u32)>,
    pub(in crate::page) style_pos: HashMap<u32, (u32, u32)>,
    pub(in crate::page) parser_styled_nids: HashSet<u32>,
    pub(in crate::page) swept_nids: HashSet<u32>,
    pub(in crate::page) done_link_nids: Vec<u32>,
    pub(in crate::page) checked_style_urls: HashSet<String>,
    pub(in crate::page) style_pos_inited: bool,
}

/// Pad an inline `<script>`'s source with leading newlines/spaces so V8 reports
/// the script's exact 1-based HTML line and column in `ErrorEvent` / stack frames.
pub(in crate::page) fn pad_inline_script_lines(
    code: &str,
    html_line: u32,
    html_col: u32,
) -> std::borrow::Cow<'_, str> {
    if html_line > 1
        || (html_line == 1 && html_col > 1 && !code.starts_with('\n') && !code.starts_with('\r'))
    {
        let mut buf = String::with_capacity(code.len() + html_line as usize + html_col as usize);
        for _ in 1..html_line {
            buf.push('\n');
        }
        if !code.starts_with('\n') && !code.starts_with('\r') {
            for _ in 1..html_col {
                buf.push(' ');
            }
        }
        buf.push_str(code);
        std::borrow::Cow::Owned(buf)
    } else {
        std::borrow::Cow::Borrowed(code)
    }
}

/// HTML §8.1.6.5: a classic `<script>` fetched in `no-cors` mode (no `crossorigin`
/// attribute) whose request URL, final URL, or any redirect hop is cross-origin
/// produces an opaque/tainted response and MUST mute uncaught errors (`"Script error."`).
/// `data:` URLs have response type `"default"` and are never muted.
pub(in crate::page) fn classic_script_muted_errors(
    doc_url: Option<&Url>,
    req_url: &str,
    resp: &diting_net::Response,
    crossorigin: Option<&str>,
) -> bool {
    if crossorigin.is_some() {
        return false;
    }
    if req_url.trim_start().starts_with("data:") || resp.url.scheme() == "data" {
        return false;
    }
    let Some(doc) = doc_url else {
        return false;
    };
    let doc_orig = doc.origin();
    let cross = |u: &Url| u.origin() != doc_orig;
    if cross(&resp.url) {
        return true;
    }
    if Url::parse(req_url).ok().is_some_and(|u| cross(&u)) {
        return true;
    }
    resp.redirected_from.iter().any(cross)
}

impl ParserClassicSweepCtx {
    pub(in crate::page) fn raw_html_ref(
        &mut self,
        loader: impl FnOnce() -> Option<String>,
    ) -> Option<&str> {
        if !self.raw_html_loaded {
            self.raw_html_loaded = true;
            self.raw_html = loader();
        }
        self.raw_html.as_deref()
    }

    pub(in crate::page) fn ensure_inline_script_meta(
        &mut self,
        dom: &diting_dom::DomTree,
        loader: impl FnOnce() -> Option<String>,
    ) {
        if self.inline_script_meta_inited {
            return;
        }
        self.inline_script_meta_inited = true;
        let Some(html) = self.raw_html_ref(loader) else {
            return;
        };
        let mut by_body: HashMap<String, VecDeque<(bool, u32, u32)>> = HashMap::new();
        for (open_attrs, body, line, col) in scan_raw_html_tags(html, "script") {
            let unsafe_attr = open_tag_has_duplicate_or_unsafe_attr(open_attrs);
            by_body
                .entry(normalize_newlines(body).into_owned())
                .or_default()
                .push_back((unsafe_attr, line, col));
        }
        if by_body.is_empty() {
            return;
        }
        for cand in dom.descendants(dom.document()) {
            let Some(node) = dom.get_node(cand) else {
                continue;
            };
            let Some(el) = node.as_element() else {
                continue;
            };
            if el.local.as_str().eq_ignore_ascii_case("script")
                && node.get_attribute("src").is_none()
            {
                let tc = dom.text_content(cand);
                let norm = normalize_newlines(&tc);
                if let Some(entry) = by_body.get_mut(norm.as_ref()).and_then(VecDeque::pop_front) {
                    self.inline_script_meta.insert(cand.raw(), entry);
                }
            }
        }
    }
}

/// WHATWG Encoding §4.2 "UTF-8 decode": strip ONLY a leading UTF-8 BOM
/// (`0xEF 0xBB 0xBF`) — never sniff UTF-16 BOMs or honor HTTP `charset=` —
/// and decode the remaining bytes as UTF-8 with U+FFFD replacement.
pub(in crate::page) fn decode_utf8_bom_only(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

fn content_type_has_charset(ct: &str) -> bool {
    ct.split(';').skip(1).any(|param| {
        let mut kv = param.splitn(2, '=');
        let k = kv.next().unwrap_or("").trim();
        let v = kv.next().unwrap_or("").trim().trim_matches('"');
        k.eq_ignore_ascii_case("charset") && !v.is_empty()
    })
}

/// Decode a classic external `<script src>` per WHATWG HTML §4.12.1.1:
/// 1. BOM (UTF-8 / UTF-16BE / UTF-16LE) — handled inside `decode_non_html`
/// 2. HTTP `Content-Type` `charset=` parameter
/// 3. `<script charset="...">` attribute
/// 4. Document's character encoding (`document.characterSet`)
/// 5. Fallback UTF-8.
pub(super) fn decode_classic_script_body(
    bytes: &[u8],
    content_type: Option<&str>,
    script_charset: Option<&str>,
    doc_charset: Option<&str>,
) -> String {
    if content_type.is_some_and(content_type_has_charset) {
        return diting_net::decode_non_html(bytes, content_type);
    }
    let fallback_label = script_charset
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| doc_charset.map(str::trim).filter(|s| !s.is_empty()));
    if let Some(label) = fallback_label {
        let synth = format!("text/javascript; charset={label}");
        return diting_net::decode_non_html(bytes, Some(&synth));
    }
    diting_net::decode_non_html(bytes, content_type)
}

/// Parse an encoded cached-error marker emitted by `ModuleMap::instantiate_module`:
/// `"Module load error: __DITING_MOD_ERR__:<err_slot_id>:<filename>[\n<detail>]"`.
pub(super) fn parse_mod_err_marker(err: &str) -> Option<(usize, &str)> {
    let pos = err.find("__DITING_MOD_ERR__:")?;
    let rest = &err[pos + "__DITING_MOD_ERR__:".len()..];
    let first_line = rest.split('\n').next().unwrap_or(rest);
    let (id_str, file) = first_line.split_once(':')?;
    let err_id = id_str.parse::<usize>().ok()?;
    Some((err_id, file))
}

/// Extract relative/HTTP(S) static import specifiers from an inline module body
/// so async inline modules can fetch their direct dependencies concurrently and
/// execute in completion order (`module/inline-async-execorder.html`).
pub(super) fn extract_inline_static_imports(code: &str, base_url: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !code.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let rem = &code[i..];
        let matched = rem.starts_with("import")
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
            && rem.as_bytes().get(6).is_some_and(|b| {
                b.is_ascii_whitespace() || *b == b'"' || *b == b'\'' || *b == b'{' || *b == b'*'
            });
        if !matched {
            i += 1;
            continue;
        }
        // Advance to end of statement (`;` or newline) and look for a quoted specifier.
        let stmt_end = rem
            .find(';')
            .or_else(|| rem.find('\n'))
            .unwrap_or(rem.len());
        let stmt = &rem[6..stmt_end];
        let search_part = stmt.rfind("from").map(|p| &stmt[p + 4..]).unwrap_or(stmt);
        let trimmed = search_part.trim_start();
        if let Some(q) = trimmed
            .as_bytes()
            .first()
            .copied()
            .filter(|&b| b == b'"' || b == b'\'')
        {
            let rest = &trimmed[1..];
            if let Some(close) = rest.find(q as char) {
                let spec = &rest[..close];
                let full = resolve_module_specifier(spec, base_url);
                if (full.starts_with("http://") || full.starts_with("https://"))
                    && !out.contains(&full)
                {
                    out.push(full);
                }
            }
        }
        i += 6 + stmt_end;
    }
    out
}

pub(super) struct ScriptMetaForDecode<'a> {
    pub(super) charset: Option<&'a str>,
    pub(super) blocking_render: bool,
    pub(super) is_sync_head_classic: bool,
    pub(super) is_cors: bool,
}

pub(super) type FailedScriptRow = (String, String, diting_net::NetFailure, Option<String>);

#[allow(clippy::too_many_arguments)]
pub(super) fn decode_classic_wave<'a>(
    entries: Vec<super::super::preload::ClassicFetchEntry>,
    meta_for: impl Fn(usize) -> Option<ScriptMetaForDecode<'a>>,
    doc_charset: Option<&str>,
    page_url_snap: Option<&Url>,
    fetched: &mut std::collections::HashMap<usize, (String, String, diting_net::Response)>,
    intercept_ids: &mut std::collections::HashMap<usize, String>,
) -> (
    Vec<diting_js::ops::ResourceTimingRecord>,
    Vec<FailedScriptRow>,
    Vec<usize>,
) {
    let mut script_timings = Vec::new();
    let mut failed_rows = Vec::new();
    let mut arrival_order = Vec::new();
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
                arrival_order.extend(indices.iter().copied());
                failed_rows.push((url, err_msg, failure, intercept_id));
                continue;
            }
        };
        let total_refs = indices.len();
        for (pos, idx) in indices.into_iter().enumerate() {
            arrival_order.push(idx);
            if let Some(ref iid) = intercept_id {
                intercept_ids.insert(idx, iid.clone());
            }
            let meta = meta_for(idx);
            let code = decode_classic_script_body(
                &resp.body,
                resp.content_type(),
                meta.as_ref().and_then(|m| m.charset),
                doc_charset,
            );
            if let Some((start_ms, dur_ms)) = rt {
                let rb = meta
                    .as_ref()
                    .is_some_and(|m| m.blocking_render || m.is_sync_head_classic);
                let is_cors = meta.as_ref().is_some_and(|m| m.is_cors);
                script_timings.push(super::super::load::build_rt_record(
                    &url,
                    "script",
                    &resp,
                    start_ms,
                    dur_ms,
                    rb,
                    page_url_snap,
                    is_cors,
                ));
            }
            if pos + 1 == total_refs {
                fetched.insert(idx, (url, code, resp));
                break;
            }
            fetched.insert(idx, (url.clone(), code, resp.clone()));
        }
    }
    (script_timings, failed_rows, arrival_order)
}

pub(super) struct AsyncModuleSpec {
    pub(super) src: Option<String>,
    pub(super) inline: String,
    pub(super) nid: u32,
    pub(super) base_url: String,
    pub(super) nonce: Option<String>,
    pub(super) integrity: Option<String>,
    pub(super) crossorigin: Option<String>,
}

impl Page {
    pub(super) fn script_moved_from_prep_doc(&mut self, nid: u32) -> bool {
        self.js
            .as_mut()
            .is_some_and(|js| js.script_moved_from_prep_doc(nid))
    }

    pub(super) fn set_script_ctx(
        &mut self,
        op: u8,
        base: &str,
        nonce: Option<&str>,
        rfr: Option<&str>,
    ) {
        // op: 0 = pop, 1 = push (+ optional reg), 2 = reg only
        let Some(js) = &self.js else { return };
        if op == 0 {
            js.pop_script_ctx();
        } else {
            let nonce_s = nonce.unwrap_or("");
            if op == 1 {
                js.push_script_ctx(base, nonce_s);
            }
            if let Some(r) = rfr.filter(|x| !x.is_empty()) {
                js.register_script_ctx(r, base, nonce_s);
            }
        }
    }

    /// Synchronously dispatch a trusted `load` or `error` event on a parser-inserted
    /// `<script>` element (HTML §4.12.1.1 step 7).
    pub(super) fn dispatch_parser_script_event_sync(&mut self, nid: u32, event_name: &str) {
        if let Some(js) = &mut self.js {
            let flush = js.has_csp_violations();
            js.fire_parser_script_event(nid, event_name, flush, false);
        }
    }

    pub(super) fn handle_module_graph_err(
        &mut self,
        nid: u32,
        err: &str,
        filename: &str,
        is_external: bool,
    ) {
        if self.script_moved_from_prep_doc(nid) {
            return;
        }
        if let Some((err_id, marker_file)) = parse_mod_err_marker(err) {
            let eff_file = if marker_file.is_empty() {
                filename
            } else {
                marker_file
            };
            if let Some(js) = &mut self.js {
                js.report_cached_module_error(err_id, eff_file);
            }
            if is_external {
                self.dispatch_parser_script_event_sync(nid, "load");
            }
            return;
        }
        if err.contains("SyntaxError") {
            if let Some(js) = &mut self.js {
                js.report_syntax_error(err, filename);
            }
            if is_external {
                self.dispatch_parser_script_event_sync(nid, "load");
            }
        } else {
            self.dispatch_parser_script_event_sync(nid, "error");
        }
    }

    /// Fetch and execute `<script type="module" async>` elements in completion
    /// order so fast async modules (external or inline with fast imports) run
    /// before slow-trickling ones (`module/inline-async-execorder.html`).
    pub(super) async fn execute_async_modules_in_completion_order(
        &mut self,
        async_mods: Vec<AsyncModuleSpec>,
        already_fetched: &std::collections::HashMap<String, Result<PrefetchedModule, String>>,
        nav_deadline: tokio::time::Instant,
        post_parse_deadline: tokio::time::Instant,
    ) {
        use futures::stream::StreamExt as _;
        if async_mods.is_empty() {
            return;
        }
        let transport = self.subresource_transport();
        let doc_url = self.url.clone();
        let referrer = self.url.as_ref().map(|u| u.to_string());
        let mut futs = futures::stream::FuturesUnordered::new();

        for (idx, ms) in async_mods.iter().enumerate() {
            let transport = transport.clone();
            let doc_url = doc_url.clone();
            let referrer = referrer.clone();
            let src_opt = ms.src.clone();
            let inline = ms.inline.clone();
            let base_url = ms.base_url.clone();
            let crossorigin = ms.crossorigin.clone();
            let cached_ext = src_opt.as_deref().and_then(|s| {
                let full = resolve_module_specifier(s, &base_url);
                already_fetched.get(&full).map(|r| {
                    (
                        full,
                        r.as_ref()
                            .map(|p| {
                                (
                                    p.final_url.clone(),
                                    p.content_type.clone(),
                                    p.raw_bytes.clone(),
                                )
                            })
                            .map_err(Clone::clone),
                    )
                })
            });
            let blocked_ext = src_opt.as_deref().is_some_and(|s| {
                let full = resolve_module_specifier(s, &base_url);
                !subresource_allowed(self.url.as_ref(), &full)
                    || self.url_blocked(&full)
                    || self.js.as_ref().is_some_and(|js| {
                        !Url::parse(&full)
                            .ok()
                            .is_some_and(|u| js.csp_allows_external_script(&u, ms.nonce.as_deref()))
                    })
            });
            let blocked_inline = src_opt.is_none()
                && self
                    .js
                    .as_ref()
                    .is_some_and(|js| !js.csp_allows_inline_script(&inline, ms.nonce.as_deref()));
            let inline_deps = if src_opt.is_none() && !blocked_inline {
                extract_inline_static_imports(&inline, &base_url)
                    .into_iter()
                    .filter(|u| {
                        subresource_allowed(self.url.as_ref(), u)
                            && !self.url_blocked(u)
                            && !already_fetched.contains_key(u)
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };

            futs.push(async move {
                if let Some(src) = src_opt {
                    let full = resolve_module_specifier(&src, &base_url);
                    if blocked_ext {
                        return (idx, Vec::new(), Some(Err(format!("blocked async module {full}"))));
                    }
                    if let Some((_, res)) = cached_ext {
                        return (idx, Vec::new(), Some(res));
                    }
                    if full.starts_with("data:") {
                        if let Some(body) = super::super::load::decode_data_uri(&full) {
                            let ct = full
                                .strip_prefix("data:")
                                .and_then(|s| s.split(',').next())
                                .and_then(|m| m.split(';').next())
                                .unwrap_or("")
                                .to_string();
                            return (idx, Vec::new(), Some(Ok((full, ct, body))));
                        }
                        return (idx, Vec::new(), Some(Err(format!("invalid data module {full}"))));
                    }
                    let rt = diting_net::ResourceType::for_script(true, crossorigin.as_deref());
                    let res = match Url::parse(&full) {
                        Ok(spec) => match transport.fetch(&spec, rt, referrer.as_deref(), false).await {
                            Ok(resp) if (200..=299).contains(&resp.status) => {
                                match super::super::scripts_security::subresource_passes_corp_and_sri(
                                    &resp,
                                    doc_url.as_ref(),
                                    None,
                                    None,
                                ) {
                                    Ok(()) => Ok((
                                        resp.url.to_string(),
                                        resp.content_type().unwrap_or("").to_string(),
                                        resp.body,
                                    )),
                                    Err(r) => Err(format!("Blocked module {full} ({r})")),
                                }
                            }
                            Ok(resp) => Err(format!("Module {full} returned HTTP {}", resp.status)),
                            Err(e) => Err(format!("Module fetch failed ({full}): {e}")),
                        },
                        Err(e) => Err(format!("Invalid module URL {full}: {e}")),
                    };
                    (idx, Vec::new(), Some(res))
                } else {
                    if blocked_inline {
                        return (idx, Vec::new(), None);
                    }
                    let rt = diting_net::ResourceType::for_script(true, crossorigin.as_deref());
                    let mut fetched_deps = Vec::new();
                    for dep_url in inline_deps {
                        if let Ok(spec) = Url::parse(&dep_url) {
                            if let Ok(resp) = transport.fetch(&spec, rt, referrer.as_deref(), false).await {
                                if (200..=299).contains(&resp.status) {
                                    fetched_deps.push((
                                        dep_url,
                                        resp.url.to_string(),
                                        resp.content_type().unwrap_or("").to_string(),
                                        decode_utf8_bom_only(&resp.body),
                                    ));
                                }
                            }
                        }
                    }
                    (idx, fetched_deps, None)
                }
            });
        }

        let rem_ms = || {
            nav_deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis() as u64
        };
        while let Some((idx, fetched_deps, ext_res)) = {
            let now = tokio::time::Instant::now();
            if now >= post_parse_deadline {
                None
            } else {
                tokio::time::timeout(
                    post_parse_deadline.saturating_duration_since(now),
                    futs.next(),
                )
                .await
                .ok()
                .flatten()
            }
        } {
            let ms = &async_mods[idx];
            if self.script_moved_from_prep_doc(ms.nid) {
                continue;
            }
            if let Some(js) = &self.js {
                for (u, fin, ct, code) in fetched_deps {
                    js.seed_module_cache_entry(u, fin, ct, code);
                }
            }
            let budget = module_eval_budget_ms().min(rem_ms().saturating_sub(300).max(50));
            if let Some(ref src) = ms.src {
                let full_url = resolve_module_specifier(src, &ms.base_url);
                let ok_tuple = match ext_res {
                    Some(Ok((fin, ct, raw_bytes))) => {
                        let sri_ok = ms
                            .integrity
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_none_or(|i| {
                                diting_js::security::verify_subresource_integrity(&raw_bytes, i)
                            });
                        let mime_ok = diting_js::module_loader::is_javascript_mime_essence(&ct);
                        if sri_ok && mime_ok {
                            Some((fin, ct, decode_utf8_bom_only(&raw_bytes)))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                let Some((final_u, ct, code)) = ok_tuple else {
                    self.dispatch_parser_script_event_sync(ms.nid, "error");
                    continue;
                };
                if let Some(js) = &self.js {
                    js.seed_module_cache_entry(full_url.clone(), final_u.clone(), ct, code.clone());
                }
                self.set_script_ctx(1, &final_u, ms.nonce.as_deref(), Some(&final_u));
                let root_pair = if final_u == full_url {
                    (full_url.clone(), Some(code))
                } else {
                    (full_url.clone(), None)
                };
                let load_res = match self.js.as_mut() {
                    Some(js) => js
                        .preload_module_graphs(vec![root_pair], budget)
                        .await
                        .into_iter()
                        .next(),
                    None => None,
                };
                match load_res {
                    Some(Ok(mid)) => {
                        let res = match self.js.as_mut() {
                            Some(js) => Some(
                                js.evaluate_loaded_module(
                                    mid,
                                    budget,
                                    &format!("Module {final_u}"),
                                )
                                .await,
                            ),
                            None => None,
                        };
                        self.set_script_ctx(0, "", None, None);
                        if res.is_some() {
                            let em = std::collections::HashMap::new();
                            self.record_network_event(&final_u, "GET", "Script", 200, &em, &em, 0);
                            self.dispatch_parser_script_event_sync(ms.nid, "load");
                        }
                    }
                    Some(Err(e)) => {
                        self.set_script_ctx(0, "", None, None);
                        self.handle_module_graph_err(ms.nid, &e, &final_u, true);
                    }
                    None => {
                        self.set_script_ctx(0, "", None, None);
                    }
                }
            } else if !ms.inline.is_empty() {
                let allowed = self
                    .js
                    .as_ref()
                    .is_some_and(|js| js.csp_allows_inline_script(&ms.inline, ms.nonce.as_deref()));
                if !allowed {
                    continue;
                }
                let spec = match self.js.as_mut() {
                    Some(js) => js.next_inline_module_specifier(&ms.base_url),
                    None => continue,
                };
                self.set_script_ctx(1, &ms.base_url, ms.nonce.as_deref(), Some(&spec));
                let load_res = match self.js.as_mut() {
                    Some(js) => js
                        .preload_module_graphs(vec![(spec, Some(ms.inline.clone()))], budget)
                        .await
                        .into_iter()
                        .next(),
                    None => None,
                };
                match load_res {
                    Some(Ok(mid)) => {
                        if let Some(js) = self.js.as_mut() {
                            let _ = js
                                .evaluate_loaded_module(mid, budget, "Inline module")
                                .await;
                        }
                        self.set_script_ctx(0, "", None, None);
                    }
                    Some(Err(e)) => {
                        self.set_script_ctx(0, "", None, None);
                        self.handle_module_graph_err(ms.nid, &e, &ms.base_url, false);
                    }
                    None => {
                        self.set_script_ctx(0, "", None, None);
                    }
                }
            }
        }
    }
}
