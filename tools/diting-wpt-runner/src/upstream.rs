// Official upstream web-platform-tests (WPT) discovery & server backend for diting-wpt-runner.
// Supports both official Python `wptserve` (when `<wpt_root>/tools/wptserve` is present) and a
// self-contained Rust HTTP/HTTPS Axum fallback server, without modifying files in `<wpt_root>`.

use crate::manifest::{
    ExpectedStatus, WptExpectation, WptManifestOrigin, WptManifestSource, WptManifestSuite,
    WptManifestTest,
};
use crate::runner::{WptCasePlan, WptCaseRequest, WptWaitUntil};
use crate::upstream_filter::{
    NonTestharnessReason, UpstreamDiscoveryStats, classify_non_testharness_html, extract_html_attr,
    is_html_like_path, is_manual_or_visual_path, is_print_or_ref_path,
};
pub(crate) use crate::upstream_native::build_self_signed_acceptor;
use crate::upstream_native::spawn_native_upstream;
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub const DEFAULT_UPSTREAM_CORE_SUITES: &[&str] = &[
    "dom",
    "domparsing",
    "domxpath",
    "selection",
    "url",
    "urlpattern",
    "encoding",
    "compression",
    "console",
    "fetch/api",
    "fetch/data-urls",
    "xhr",
    "streams",
    "websockets",
    "webmessaging",
    "eventsource",
    "cors",
    "html/semantics/forms",
    "html/semantics/scripting-1",
    "html/semantics/tabular-data",
    "html/semantics/interactive-elements",
    "html/dom",
    "html/webappapis/atob",
    "html/webappapis/microtask-queuing",
    "html/webappapis/structured-clone",
    "html/webappapis/timers",
    "webstorage",
    "IndexedDB",
    "FileAPI",
    "cookies",
    "css/cssom",
    "css/cssom-view",
    "css/selectors",
    "css/css-variables",
    "css/css-properties-values-api",
    "intersection-observer",
    "resize-observer",
    "WebCryptoAPI",
    "workers",
    "hr-time",
    "user-timing",
    "performance-timeline",
    "resource-timing",
    "trusted-types",
    "subresource-integrity",
    "content-security-policy",
    "webmcp",
];

#[derive(Debug, Clone)]
pub struct UpstreamDiscoveryOptions {
    pub wpt_root: PathBuf,
    pub suites: Vec<String>,
    pub case_substring_filter: Option<String>,
    pub max_per_suite: Option<usize>,
    pub include_tentative: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacProxyKind {
    Http,
    Https,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacProxyConfig {
    pub kind: PacProxyKind,
    pub bypass_list: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DiscoveredUpstreamCase {
    pub plan: WptCasePlan,
    pub url_path_and_query: String,
    pub https: bool,
    pub h2: bool,
    pub subdomain_www: bool,
    pub suite_name: String,
    pub pac_proxy: Option<PacProxyConfig>,
}

#[derive(Debug, Clone)]
pub struct UpstreamDiscoveryResult {
    pub commit: String,
    pub cases: Vec<DiscoveredUpstreamCase>,
    pub stats: UpstreamDiscoveryStats,
}

pub fn git_head_commit(dir: &Path) -> String {
    Command::new("git")
        .args([
            "-C",
            &dir.to_string_lossy(),
            "rev-parse",
            "--short=10",
            "HEAD",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "local-tree".to_string())
}

pub fn discover_upstream_wpt_cases(
    opts: &UpstreamDiscoveryOptions,
) -> Result<(String, Vec<DiscoveredUpstreamCase>)> {
    let res = discover_upstream_wpt_cases_with_stats(opts)?;
    Ok((res.commit, res.cases))
}

pub fn discover_upstream_wpt_cases_with_stats(
    opts: &UpstreamDiscoveryOptions,
) -> Result<UpstreamDiscoveryResult> {
    let root = opts.wpt_root.canonicalize().with_context(|| {
        format!(
            "failed to canonicalize WPT root {}",
            opts.wpt_root.display()
        )
    })?;
    let commit = git_head_commit(&root);

    let suites: Vec<String> = if opts.suites.is_empty() {
        DEFAULT_UPSTREAM_CORE_SUITES
            .iter()
            .filter(|s| root.join(**s).exists())
            .map(|s| (*s).to_string())
            .collect()
    } else {
        opts.suites.clone()
    };
    if suites.is_empty() {
        anyhow::bail!(
            "no upstream WPT suite directories found under {} (pass --upstream-suites or run checkout_upstream_wpt.sh)",
            root.display()
        );
    }

    let mut all_cases = Vec::new();
    let mut seen_urls = BTreeSet::new();
    let mut stats = UpstreamDiscoveryStats::default();

    for suite in &suites {
        let suite_path = root.join(suite.trim_matches('/'));
        if !suite_path.exists() {
            continue;
        }
        let mut files = Vec::new();
        collect_suite_files(&suite_path, &mut files)?;
        files.sort();

        let mut suite_count = 0usize;
        for file_path in files {
            if let Some(cap) = opts.max_per_suite
                && suite_count >= cap
            {
                break;
            }
            let rel = file_path
                .strip_prefix(&root)
                .unwrap_or(&file_path)
                .to_string_lossy()
                .replace('\\', "/");
            if !opts.include_tentative && rel.contains(".tentative.") {
                continue;
            }
            let expanded =
                expand_upstream_source_file(&root, &file_path, &rel, suite, &commit, &mut stats)?;
            for item in expanded {
                if let Some(needle) = &opts.case_substring_filter
                    && !item.plan.test.id.contains(needle)
                    && !item.url_path_and_query.contains(needle)
                {
                    continue;
                }
                if !seen_urls.insert(item.url_path_and_query.clone()) {
                    continue;
                }
                all_cases.push(item);
                suite_count += 1;
                if let Some(cap) = opts.max_per_suite
                    && suite_count >= cap
                {
                    break;
                }
            }
        }
    }

    if all_cases.is_empty() {
        anyhow::bail!(
            "upstream WPT discovery found 0 executable testharness cases under {}",
            root.display()
        );
    }
    Ok(UpstreamDiscoveryResult {
        commit,
        cases: all_cases,
        stats,
    })
}

fn is_skipped_dir_name(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "resources"
                | "support"
                | "tools"
                | "common"
                | "interfaces"
                | "images"
                | "fonts"
                | "css21"
        )
}

fn is_skipped_file_name(name: &str) -> bool {
    name.starts_with('.') || name.starts_with('_')
}

fn collect_suite_files(path: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    for entry in std::fs::read_dir(path)
        .with_context(|| format!("failed to read directory {}", path.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let p = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            if !is_skipped_dir_name(name_str) {
                collect_suite_files(&p, out)?;
            }
        } else if ft.is_file() && !is_skipped_file_name(name_str) {
            out.push(p);
        }
    }
    Ok(())
}

fn parse_js_meta(source: &str) -> (Vec<String>, Vec<String>, bool, Option<String>) {
    let mut globals_raw = Vec::new();
    let mut variants = Vec::new();
    let mut long_timeout = false;
    let mut pac = None;

    for line in source.lines() {
        let trimmed = line.trim_start();
        let Some(after_slashes) = trimmed.strip_prefix("//") else {
            if trimmed.is_empty() {
                continue;
            }
            break;
        };
        let Some(meta) = after_slashes.trim_start().strip_prefix("META:") else {
            break;
        };
        let meta = meta.trim();
        if let Some(g) = meta.strip_prefix("global=") {
            for tok in g.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                globals_raw.push(tok.to_string());
            }
        } else if let Some(v) = meta.strip_prefix("variant=") {
            variants.push(v.trim().to_string());
        } else if let Some(t) = meta.strip_prefix("timeout=")
            && t.trim() == "long"
        {
            long_timeout = true;
        } else if let Some(p) = meta.strip_prefix("pac=") {
            let p = p.trim();
            if !p.is_empty() {
                pac = Some(p.to_string());
            }
        }
    }

    let resolved_globals = resolve_any_js_globals(&globals_raw);
    if variants.is_empty() {
        variants.push(String::new());
    }
    (resolved_globals, variants, long_timeout, pac)
}

fn resolve_pac_proxy_kind(
    wpt_root: &Path,
    fs_path: &Path,
    pac_ref: &str,
) -> Option<PacProxyConfig> {
    let pac_path = if let Some(stripped) = pac_ref.strip_prefix('/') {
        wpt_root.join(stripped)
    } else {
        fs_path.parent()?.join(pac_ref)
    };
    let body = std::fs::read_to_string(pac_path).ok()?;
    let kind = if body.contains("\"HTTPS ") || body.contains("'HTTPS ") {
        PacProxyKind::Https
    } else if body.contains("\"PROXY ") || body.contains("'PROXY ") {
        PacProxyKind::Http
    } else {
        return None;
    };
    // PAC scripts like `https-proxy.sub.pac` only route `.wpt` hosts through the
    // proxy and return `"DIRECT"` for `web-platform.test` so the test harness
    // page itself loads directly.
    let bypass_list = if body.contains("DIRECT") && body.contains(".wpt") {
        Some("web-platform.test,*.web-platform.test,127.0.0.1,localhost".to_string())
    } else {
        None
    };
    Some(PacProxyConfig { kind, bypass_list })
}

fn resolve_any_js_globals(tokens: &[String]) -> Vec<String> {
    if tokens.is_empty() {
        return vec!["window".to_string(), "worker".to_string()];
    }
    let has_negation_or_default = tokens.iter().any(|t| t == "default" || t.starts_with('!'));
    let mut set: Vec<&'static str> = if has_negation_or_default {
        vec!["window", "worker"]
    } else {
        Vec::new()
    };

    let add = |g: &'static str, list: &mut Vec<&'static str>| {
        if !list.contains(&g) {
            list.push(g);
        }
    };
    let remove = |g: &'static str, list: &mut Vec<&'static str>| {
        list.retain(|x| *x != g);
    };

    for tok in tokens {
        match tok.as_str() {
            "default" => {
                add("window", &mut set);
                add("worker", &mut set);
            }
            "window" => add("window", &mut set),
            "window-module" => add("window-module", &mut set),
            "worker" | "dedicatedworker" => add("worker", &mut set),
            "sharedworker" => add("sharedworker", &mut set),
            "serviceworker" => add("serviceworker", &mut set),
            "dedicatedworker-module" => add("worker-module", &mut set),
            "sharedworker-module" => add("sharedworker-module", &mut set),
            "serviceworker-module" => add("serviceworker-module", &mut set),
            "!window" => remove("window", &mut set),
            "!window-module" => remove("window-module", &mut set),
            "!worker" | "!dedicatedworker" => remove("worker", &mut set),
            "!sharedworker" => remove("sharedworker", &mut set),
            "!serviceworker" => remove("serviceworker", &mut set),
            "!dedicatedworker-module" => remove("worker-module", &mut set),
            "!sharedworker-module" => remove("sharedworker-module", &mut set),
            "!serviceworker-module" => remove("serviceworker-module", &mut set),
            "!default" => {
                remove("window", &mut set);
                remove("worker", &mut set);
            }
            _ => {}
        }
    }
    set.into_iter().map(str::to_string).collect()
}

fn parse_html_variants_and_timeout(source: &str) -> (Vec<String>, bool) {
    let mut variants = Vec::new();
    let mut long_timeout = false;
    let lower = source.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(pos) = lower[cursor..].find("<meta") {
        let start = cursor + pos + 5;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag_raw = &source[start..start + end_rel];
        cursor = start + end_rel + 1;
        let name = extract_html_attr(tag_raw, "name");
        let content = extract_html_attr(tag_raw, "content");
        if let Some(n) = name {
            if n.eq_ignore_ascii_case("variant") {
                variants.push(content.unwrap_or_default());
            } else if n.eq_ignore_ascii_case("timeout")
                && content
                    .as_deref()
                    .is_some_and(|c| c.trim().eq_ignore_ascii_case("long"))
            {
                long_timeout = true;
            }
        }
    }
    if variants.is_empty() {
        variants.push(String::new());
    }
    (variants, long_timeout)
}

fn expand_upstream_source_file(
    wpt_root: &Path,
    fs_path: &Path,
    rel_path: &str,
    suite_name: &str,
    commit: &str,
    stats: &mut UpstreamDiscoveryStats,
) -> Result<Vec<DiscoveredUpstreamCase>> {
    let mut out = Vec::new();
    let html_like = is_html_like_path(rel_path);
    if is_manual_or_visual_path(rel_path) {
        if html_like {
            stats.record(NonTestharnessReason::ManualOrVisual);
        }
        return Ok(out);
    }
    if is_print_or_ref_path(rel_path) {
        if html_like {
            stats.record(NonTestharnessReason::PrintOrReference);
        }
        return Ok(out);
    }

    let file_h2 = rel_path.contains(".h2.");
    let file_https = rel_path.contains(".https.") || file_h2;

    if let Some(stem) = rel_path.strip_suffix(".any.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (globals, variants, long_timeout, pac_ref) = parse_js_meta(&source);
        let pac_proxy = pac_ref
            .as_deref()
            .and_then(|p| resolve_pac_proxy_kind(wpt_root, fs_path, p));
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for g in globals {
            let (html_path, global_label, force_https) = match g.as_str() {
                "window" => (format!("/{stem}.any.html"), "window", false),
                "window-module" => (format!("/{stem}.any.window-module.html"), "window", false),
                "worker" => (format!("/{stem}.any.worker.html"), "worker", false),
                "worker-module" => (format!("/{stem}.any.worker-module.html"), "worker", false),
                "sharedworker" => (
                    format!("/{stem}.any.sharedworker.html"),
                    "sharedworker",
                    false,
                ),
                "sharedworker-module" => (
                    format!("/{stem}.any.sharedworker-module.html"),
                    "sharedworker",
                    false,
                ),
                "serviceworker" => (format!("/{stem}.any.serviceworker.html"), "window", true),
                "serviceworker-module" => (
                    format!("/{stem}.any.serviceworker-module.html"),
                    "window",
                    true,
                ),
                _ => continue,
            };
            for var in &variants {
                let url_path = format!("{html_path}{var}");
                let mut item = make_discovered_case(
                    &url_path,
                    rel_path,
                    suite_name,
                    global_label,
                    timeout_ms,
                    file_https || force_https,
                    file_h2,
                    commit,
                );
                item.pac_proxy = pac_proxy.clone();
                out.push(item);
            }
        }
        return Ok(out);
    }

    if let Some(stem) = rel_path.strip_suffix(".window.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (_globals, variants, long_timeout, pac_ref) = parse_js_meta(&source);
        let pac_proxy = pac_ref
            .as_deref()
            .and_then(|p| resolve_pac_proxy_kind(wpt_root, fs_path, p));
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for var in &variants {
            let url_path = format!("/{stem}.window.html{var}");
            let mut item = make_discovered_case(
                &url_path, rel_path, suite_name, "window", timeout_ms, file_https, file_h2, commit,
            );
            item.pac_proxy = pac_proxy.clone();
            out.push(item);
        }
        return Ok(out);
    }

    if let Some(stem) = rel_path.strip_suffix(".worker.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (_globals, variants, long_timeout, pac_ref) = parse_js_meta(&source);
        let pac_proxy = pac_ref
            .as_deref()
            .and_then(|p| resolve_pac_proxy_kind(wpt_root, fs_path, p));
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for var in &variants {
            let url_path = format!("/{stem}.worker.html{var}");
            let mut item = make_discovered_case(
                &url_path, rel_path, suite_name, "worker", timeout_ms, file_https, file_h2, commit,
            );
            item.pac_proxy = pac_proxy.clone();
            out.push(item);
        }
        return Ok(out);
    }

    if html_like {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        if let Some(reason) = classify_non_testharness_html(rel_path, &source) {
            stats.record(reason);
            return Ok(out);
        }
        let (variants, long_timeout) = parse_html_variants_and_timeout(&source);
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        let test_type = if source.contains("idlharness.js") {
            "idlharness"
        } else {
            "testharness"
        };
        for var in &variants {
            let url_path = format!("/{rel_path}{var}");
            let mut item = make_discovered_case(
                &url_path, rel_path, suite_name, "window", timeout_ms, file_https, file_h2, commit,
            );
            item.plan.test.test_type = test_type.to_string();
            out.push(item);
        }
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn make_discovered_case(
    url_path_and_query: &str,
    rel_source_path: &str,
    suite_name: &str,
    global_label: &str,
    timeout_ms: u64,
    https: bool,
    h2: bool,
    commit: &str,
) -> DiscoveredUpstreamCase {
    let id = url_path_and_query.trim_start_matches('/').to_string();
    let top_tag = suite_name
        .split('/')
        .next()
        .unwrap_or(suite_name)
        .to_string();
    let mut tags = vec![suite_name.to_string()];
    if top_tag != suite_name {
        tags.push(top_tag);
    }
    let test = WptManifestTest {
        id,
        upstream: url_path_and_query.to_string(),
        upstream_commit: commit.to_string(),
        local_path: format!("upstream/{rel_source_path}"),
        query: String::new(),
        test_type: "testharness".to_string(),
        global: global_label.to_string(),
        origin: WptManifestOrigin::Trusted,
        status: "pass".to_string(),
        wait_until: "load".to_string(),
        timeout_ms,
        suite: WptManifestSuite::Broad,
        source: Some(WptManifestSource::UpstreamWpt),
        source_path: Some(rel_source_path.to_string()),
        source_commit: Some(commit.to_string()),
        tags,
        actions: Vec::new(),
        notes: "auto-discovered upstream WPT case".to_string(),
    };
    let (var_https, var_h2, var_www) = parse_wpt_flags_from_url(url_path_and_query);
    let https = https || var_https || var_h2;
    let h2 = h2 || var_h2;
    let subdomain_www = var_www || rel_source_path.contains(".www.");
    let plan = WptCasePlan {
        test,
        expected: WptExpectation {
            status: ExpectedStatus::Pass,
            reason: String::new(),
        },
    };
    DiscoveredUpstreamCase {
        plan,
        url_path_and_query: url_path_and_query.to_string(),
        https,
        h2,
        subdomain_www,
        suite_name: suite_name.to_string(),
        pac_proxy: None,
    }
}

/// Extract upstream WPT `wpt_flags` query parameters (`https`, `h2`, `www`)
/// matching `tools/manifest/item.py` (`URLManifestItem._flags`).
fn parse_wpt_flags_from_url(url_path_and_query: &str) -> (bool, bool, bool) {
    let Some((_, query)) = url_path_and_query.split_once('?') else {
        return (false, false, false);
    };
    let query = query.split('#').next().unwrap_or(query);
    let mut https = false;
    let mut h2 = false;
    let mut www = false;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "wpt_flags"
        {
            match v {
                "https" => https = true,
                "h2" => h2 = true,
                "www" => www = true,
                _ => {}
            }
        }
    }
    (https, h2, www)
}

#[derive(Deserialize)]
struct WptserveReadyInfo {
    http_port: u16,
    https_port: u16,
    #[serde(default)]
    h2_port: Option<u16>,
}

pub enum UpstreamServerHandle {
    Wptserve {
        child: Child,
        http_port: u16,
        https_port: u16,
        h2_port: Option<u16>,
    },
    NativeRust {
        http_port: u16,
        https_port: u16,
        shutdown_txs: Vec<oneshot::Sender<()>>,
        tasks: Vec<JoinHandle<()>>,
    },
}

impl UpstreamServerHandle {
    pub async fn spawn(wpt_root: &Path, force_native: bool) -> Result<Self> {
        let root = wpt_root.canonicalize()?;
        if !force_native
            && root.join("tools/wptserve").is_dir()
            && let Ok(handle) = Self::spawn_wptserve(&root)
        {
            return Ok(handle);
        }
        Self::spawn_native_rust(&root).await
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Wptserve { .. } => "wptserve",
            Self::NativeRust { .. } => "native-rust-axum",
        }
    }

    pub fn h2_port(&self) -> Option<u16> {
        match self {
            Self::Wptserve { h2_port, .. } => *h2_port,
            Self::NativeRust { .. } => None,
        }
    }

    pub fn build_request(&self, item: &DiscoveredUpstreamCase) -> WptCaseRequest {
        let (host, http_port, https_port, h2_port) = match self {
            Self::Wptserve {
                http_port,
                https_port,
                h2_port,
                ..
            } => ("web-platform.test", *http_port, *https_port, *h2_port),
            Self::NativeRust {
                http_port,
                https_port,
                ..
            } => ("localhost", *http_port, *https_port, None),
        };
        build_upstream_case_request_for_host(item, host, http_port, https_port, h2_port)
    }

    fn spawn_wptserve(wpt_root: &Path) -> Result<Self> {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("start_wptserve.py");
        if !script.is_file() {
            anyhow::bail!("missing {}", script.display());
        }
        let python = [
            "/opt/homebrew/bin/python3",
            "/usr/local/bin/python3",
            "python3",
        ]
        .into_iter()
        .find(|cand| {
            Command::new(cand)
                .args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)",
                ])
                .status()
                .is_ok_and(|s| s.success())
        })
        .unwrap_or("python3");

        let mut child = Command::new(python)
            .arg(&script)
            .arg("--wpt-root")
            .arg(wpt_root)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("failed to spawn {} {}", python, script.display()))?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("missing stdout from start_wptserve.py"))?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .context("failed reading readiness JSON from start_wptserve.py")?;
        if line.trim().is_empty() {
            let _ = child.kill();
            anyhow::bail!("start_wptserve.py exited before printing readiness JSON");
        }
        let info: WptserveReadyInfo = serde_json::from_str(line.trim())
            .with_context(|| format!("invalid wptserve readiness JSON: {}", line.trim()))?;
        // Keep draining stdout in a detached thread so pipe never blocks
        std::thread::spawn(move || {
            let mut sink = String::new();
            while reader.read_line(&mut sink).unwrap_or(0) > 0 {
                sink.clear();
            }
        });
        Ok(Self::Wptserve {
            child,
            http_port: info.http_port,
            https_port: info.https_port,
            h2_port: info.h2_port,
        })
    }

    async fn spawn_native_rust(wpt_root: &Path) -> Result<Self> {
        let handle = spawn_native_upstream(wpt_root).await?;
        Ok(Self::NativeRust {
            http_port: handle.http_port,
            https_port: handle.https_port,
            shutdown_txs: handle.shutdown_txs,
            tasks: handle.tasks,
        })
    }

    pub async fn shutdown(mut self) {
        match &mut self {
            Self::Wptserve { child, .. } => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::NativeRust {
                shutdown_txs,
                tasks,
                ..
            } => {
                while let Some(tx) = shutdown_txs.pop() {
                    let _ = tx.send(());
                }
                while let Some(t) = tasks.pop() {
                    let _ = t.await;
                }
            }
        }
    }
}

impl Drop for UpstreamServerHandle {
    fn drop(&mut self) {
        if let Self::Wptserve { child, .. } = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_upstream_case_request(
    item: &DiscoveredUpstreamCase,
    http_port: u16,
    https_port: u16,
    h2_port: Option<u16>,
) -> WptCaseRequest {
    build_upstream_case_request_for_host(item, "localhost", http_port, https_port, h2_port)
}

pub(crate) fn build_upstream_case_request_for_host(
    item: &DiscoveredUpstreamCase,
    browser_host: &str,
    http_port: u16,
    https_port: u16,
    h2_port: Option<u16>,
) -> WptCaseRequest {
    const INSECURE_HOST: &str = "0.0.0.0";
    let host_owned: String;
    let host = if !item.https
        && browser_host == "localhost"
        && item
            .url_path_and_query
            .starts_with("/WebCryptoAPI/historical.any.")
    {
        INSECURE_HOST
    } else if item.subdomain_www && browser_host == "web-platform.test" {
        host_owned = format!("www.{browser_host}");
        host_owned.as_str()
    } else {
        browser_host
    };
    let url = if item.h2 {
        let port = h2_port.unwrap_or(https_port);
        format!("https://{host}:{port}{}", item.url_path_and_query)
    } else if item.https {
        format!("https://{host}:{https_port}{}", item.url_path_and_query)
    } else {
        format!("http://{host}:{http_port}{}", item.url_path_and_query)
    };
    let (proxy_server, proxy_bypass_list) = match item.pac_proxy.as_ref() {
        Some(cfg) => {
            let srv = match cfg.kind {
                PacProxyKind::Http => format!("http://127.0.0.1:{http_port}"),
                PacProxyKind::Https => format!("https://127.0.0.1:{https_port}"),
            };
            (Some(srv), cfg.bypass_list.clone())
        }
        None => (None, None),
    };
    WptCaseRequest {
        url,
        wait_until: WptWaitUntil::Load,
        timeout: Duration::from_millis(item.plan.test.timeout_ms),
        actions: Vec::new(),
        proxy_server,
        proxy_bypass_list,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_excludes_non_testharness_with_honest_counts_and_routes_h2() {
        let tmp = std::env::temp_dir().join(format!(
            "diting_wpt_discovery_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let suite = tmp.join("dom");
        std::fs::create_dir_all(suite.join("crashtests")).unwrap();
        std::fs::create_dir_all(suite.join("reference")).unwrap();

        // Valid testharness HTML
        std::fs::write(
            suite.join("ok.html"),
            r#"<!doctype html><script src="/resources/testharness.js"></script><script>test(()=>{});</script>"#,
        )
        .unwrap();
        // Crashtest WITH testharness.js -> kept
        std::fs::write(
            suite.join("keep-crash.html"),
            r#"<!doctype html><script src="/resources/testharness.js"></script><script>test(()=>{});</script>"#,
        )
        .unwrap();
        // Pure reftest -> excluded
        std::fs::write(
            suite.join("visual-box.html"),
            r#"<!doctype html><link rel="match" href="visual-box-ref.html"><div></div>"#,
        )
        .unwrap();
        // Reference file -> excluded
        std::fs::write(
            suite.join("visual-box-ref.html"),
            "<!doctype html><div></div>",
        )
        .unwrap();
        std::fs::write(
            suite.join("reference/other.html"),
            "<!doctype html><div></div>",
        )
        .unwrap();
        // Print reftest -> excluded
        std::fs::write(suite.join("page-print.html"), "<!doctype html><div></div>").unwrap();
        // Crashtests without testharness -> excluded
        std::fs::write(
            suite.join("crashtests/oom.html"),
            "<!doctype html><div></div>",
        )
        .unwrap();
        std::fs::write(suite.join("bad-crash.html"), "<!doctype html><div></div>").unwrap();
        // Manual test -> excluded
        std::fs::write(
            suite.join("click-manual.html"),
            r#"<script src="/resources/testharness.js"></script>"#,
        )
        .unwrap();
        // Prose HTML -> excluded
        std::fs::write(suite.join("README.html"), "<p>Uses testharness.js</p>").unwrap();
        // .h2.any.js -> included with h2 = true and https = true
        std::fs::write(suite.join("status.h2.any.js"), "// META: global=window\n").unwrap();

        let res = discover_upstream_wpt_cases_with_stats(&UpstreamDiscoveryOptions {
            wpt_root: tmp.clone(),
            suites: vec!["dom".to_string()],
            case_substring_filter: None,
            max_per_suite: None,
            include_tentative: false,
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(&tmp);

        let ids: Vec<&str> = res.cases.iter().map(|c| c.plan.test.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "dom/keep-crash.html",
                "dom/ok.html",
                "dom/status.h2.any.html"
            ]
        );
        assert_eq!(res.stats.excluded_reftest, 1);
        assert_eq!(res.stats.excluded_crashtest, 2);
        assert_eq!(res.stats.excluded_print_or_ref, 3);
        assert_eq!(res.stats.excluded_manual_or_visual, 1);
        assert_eq!(res.stats.excluded_missing_testharness, 1);
        assert_eq!(res.stats.excluded_non_testharness, 8);

        let h2_case = res.cases.iter().find(|c| c.h2).unwrap();
        assert!(h2_case.https);
        let req_h2 = build_upstream_case_request(h2_case, 8000, 8443, Some(9000));
        assert_eq!(req_h2.url, "https://localhost:9000/dom/status.h2.any.html");
        let req_fallback = build_upstream_case_request(h2_case, 8000, 8443, None);
        assert_eq!(
            req_fallback.url,
            "https://localhost:8443/dom/status.h2.any.html"
        );
    }

    #[test]
    fn discovery_maps_worker_module_globals_to_wptserve_module_urls() {
        let tmp = std::env::temp_dir().join(format!(
            "diting_wpt_worker_module_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let suite = tmp.join("scripting");
        std::fs::create_dir_all(&suite).unwrap();

        std::fs::write(
            suite.join("eval-order.any.js"),
            "// META: global=dedicatedworker-module,sharedworker-module\nimport './x.js';\n",
        )
        .unwrap();
        std::fs::write(
            suite.join("import-meta.any.js"),
            "// META: global=dedicatedworker-module,sharedworker-module,serviceworker-module\n",
        )
        .unwrap();
        std::fs::write(
            suite.join("blob-url.any.js"),
            "// META: global=window,dedicatedworker,sharedworker,dedicatedworker-module,sharedworker-module\n",
        )
        .unwrap();

        let res = discover_upstream_wpt_cases_with_stats(&UpstreamDiscoveryOptions {
            wpt_root: tmp.clone(),
            suites: vec!["scripting".to_string()],
            case_substring_filter: None,
            max_per_suite: None,
            include_tentative: false,
        })
        .unwrap();

        let _ = std::fs::remove_dir_all(&tmp);

        let ids: Vec<&str> = res.cases.iter().map(|c| c.plan.test.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "scripting/blob-url.any.html",
                "scripting/blob-url.any.worker.html",
                "scripting/blob-url.any.sharedworker.html",
                "scripting/blob-url.any.worker-module.html",
                "scripting/blob-url.any.sharedworker-module.html",
                "scripting/eval-order.any.worker-module.html",
                "scripting/eval-order.any.sharedworker-module.html",
                "scripting/import-meta.any.worker-module.html",
                "scripting/import-meta.any.sharedworker-module.html",
                "scripting/import-meta.any.serviceworker-module.html",
            ]
        );
        let sw_mod = res
            .cases
            .iter()
            .find(|c| c.plan.test.id == "scripting/import-meta.any.serviceworker-module.html")
            .unwrap();
        assert!(sw_mod.https);
        let dw_mod = res
            .cases
            .iter()
            .find(|c| c.plan.test.id == "scripting/eval-order.any.worker-module.html")
            .unwrap();
        assert_eq!(dw_mod.plan.test.global, "worker");
        assert!(!dw_mod.https);
    }
}
