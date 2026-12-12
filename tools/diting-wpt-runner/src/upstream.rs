// Official upstream web-platform-tests (WPT) discovery & server backend for diting-wpt-runner.
// Supports both official Python `wptserve` (when `<wpt_root>/tools/wptserve` is present) and a
// self-contained Rust HTTP/HTTPS Axum fallback server, without modifying files in `<wpt_root>`.

use crate::manifest::{
    ExpectedStatus, WptExpectation, WptManifestOrigin, WptManifestSource, WptManifestSuite,
    WptManifestTest,
};
use crate::meta::extract_wpt_meta_script_references;
use crate::runner::{WptCasePlan, WptCaseRequest, WptWaitUntil};
use anyhow::{Context, Result, anyhow};
use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::{HeaderName, HeaderValue, StatusCode, Uri, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::any,
};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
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

const UPSTREAM_GENERATE_TESTS_SHIM: &str = r#"
;(function (global) {
  if (typeof global.generate_tests !== "function" && typeof global.test === "function") {
    global.generate_tests = function generate_tests(func, args, properties) {
      const isArray = Array.isArray(properties);
      Array.prototype.forEach.call(args, function (x, i) {
        global.test(
          function () {
            func.apply(this, x.slice(1));
          },
          x[0],
          isArray ? properties[i] : properties
        );
      });
    };
  }
})(typeof globalThis !== "undefined" ? globalThis : self);
"#;

const UPSTREAM_TESTHARNESSREPORT_JS: &str = r#"(function (global) {
  "use strict";
  if (typeof global.generate_tests !== "function" && typeof global.test === "function") {
    global.generate_tests = function generate_tests(func, args, properties) {
      const isArray = Array.isArray(properties);
      Array.prototype.forEach.call(args, function (x, i) {
        global.test(
          function () {
            func.apply(this, x.slice(1));
          },
          x[0],
          isArray ? properties[i] : properties
        );
      });
    };
  }
  const SUBTEST_STATUS = { 0: "PASS", 1: "FAIL", 2: "TIMEOUT", 3: "NOTRUN", 4: "PRECONDITION_FAILED" };
  const HARNESS_STATUS = { 0: "OK", 1: "ERROR", 2: "TIMEOUT", 3: "PRECONDITION_FAILED" };
  global.__moliWptReport = { complete: false, status: { status: "PENDING", message: "" }, tests: [] };
  function cleanStr(v) {
    const s = String(v == null ? "" : v);
    return typeof s.toWellFormed === "function" ? s.toWellFormed() : s;
  }
  function normSub(r) {
    return (typeof r === "number" && Object.prototype.hasOwnProperty.call(SUBTEST_STATUS, r))
      ? SUBTEST_STATUS[r]
      : cleanStr(r || "NOTRUN");
  }
  function normHar(r) {
    return (typeof r === "number" && Object.prototype.hasOwnProperty.call(HARNESS_STATUS, r))
      ? HARNESS_STATUS[r]
      : cleanStr(r || "ERROR");
  }
  function mapTest(t) {
    return { name: cleanStr(t && t.name), status: normSub(t && t.status), message: cleanStr(t && t.message) };
  }
  if (typeof global.add_result_callback === "function") {
    global.add_result_callback(function (t) { global.__moliWptReport.tests.push(mapTest(t)); });
  }
  if (typeof global.add_completion_callback === "function") {
    global.add_completion_callback(function (tests, status) {
      global.__moliWptReport.tests = Array.from(tests || [], mapTest);
      global.__moliWptReport.status = {
        status: normHar(status && status.status),
        message: cleanStr(status && status.message),
      };
      global.__moliWptReport.complete = true;
      if (global.document && global.document.documentElement) {
        global.document.documentElement.dataset.moliWptDone = "true";
      }
    });
  }
})(typeof window !== "undefined" ? window : globalThis);
"#;

const UPSTREAM_TESTDRIVER_VENDOR_JS: &str = r#"(function (global) {
  "use strict";
  if (!global.test_driver_internal) global.test_driver_internal = {};
  const internal = global.test_driver_internal;
  internal.in_automation = true;
  internal.click = async function (el) {
    if (!el) throw new Error("test_driver.click: missing element");
    if (typeof el.scrollIntoView === "function") el.scrollIntoView({ block: "center", inline: "center" });
    const r = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : { left: 0, top: 0, width: 10, height: 10 };
    const init = { bubbles: true, cancelable: true, composed: true, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2, button: 0, buttons: 1 };
    if (typeof PointerEvent === "function") el.dispatchEvent(new PointerEvent("pointerdown", init));
    el.dispatchEvent(new MouseEvent("mousedown", init));
    if (typeof el.focus === "function") el.focus();
    if (typeof PointerEvent === "function") el.dispatchEvent(new PointerEvent("pointerup", Object.assign({}, init, { buttons: 0 })));
    el.dispatchEvent(new MouseEvent("mouseup", Object.assign({}, init, { buttons: 0 })));
    if (typeof el.click === "function") el.click();
    else el.dispatchEvent(new MouseEvent("click", Object.assign({}, init, { buttons: 0, detail: 1 })));
  };
  internal.send_keys = async function (el, keys) {
    if (!el) throw new Error("test_driver.send_keys: missing element");
    if (typeof el.focus === "function") el.focus();
    for (const ch of String(keys == null ? "" : keys)) {
      const evInit = { key: ch, bubbles: true, cancelable: true, composed: true };
      const kd = el.dispatchEvent(new KeyboardEvent("keydown", evInit));
      el.dispatchEvent(new KeyboardEvent("keypress", evInit));
      if (kd && "value" in el) {
        el.value = String(el.value || "") + ch;
        el.dispatchEvent(new Event("input", { bubbles: true }));
      }
      el.dispatchEvent(new KeyboardEvent("keyup", evInit));
    }
    if ("value" in el) el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  internal.bless = async function (_intent, action) {
    if (global.document && global.document.body) {
      global.document.body.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    }
    return typeof action === "function" ? await action() : undefined;
  };
  internal.set_permission = async function () { return undefined; };
})(typeof window !== "undefined" ? window : globalThis);
"#;

#[derive(Debug, Clone)]
pub struct UpstreamDiscoveryOptions {
    pub wpt_root: PathBuf,
    pub suites: Vec<String>,
    pub case_substring_filter: Option<String>,
    pub max_per_suite: Option<usize>,
    pub include_tentative: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredUpstreamCase {
    pub plan: WptCasePlan,
    pub url_path_and_query: String,
    pub https: bool,
    pub suite_name: String,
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
            let expanded = expand_upstream_source_file(&file_path, &rel, suite, &commit)?;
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
    Ok((commit, all_cases))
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
                | "ref"
                | "references"
                | "crashtests"
                | "css21"
        )
}

fn is_skipped_file_name(name: &str) -> bool {
    name.starts_with('.')
        || name.starts_with('_')
        || name.contains("-manual.")
        || name.ends_with("-manual.html")
        || name.ends_with("-manual.htm")
        || name.contains("-ref.")
        || name.ends_with("-ref.html")
        || name.ends_with("-ref.htm")
        || name.ends_with("-ref.xhtml")
        || name.ends_with("-ref.svg")
        || name.contains("-notref.")
        || name.ends_with("-notref.html")
        || name.contains("-print.")
        || name.contains("-visual.")
        || name.contains("-crash.")
        || name.ends_with("-crash.html")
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

fn parse_js_meta(source: &str) -> (Vec<String>, Vec<String>, bool) {
    let mut globals_raw = Vec::new();
    let mut variants = Vec::new();
    let mut long_timeout = false;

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
        }
    }

    let resolved_globals = resolve_any_js_globals(&globals_raw);
    if variants.is_empty() {
        variants.push(String::new());
    }
    (resolved_globals, variants, long_timeout)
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
            "worker" | "dedicatedworker" => add("worker", &mut set),
            "sharedworker" => add("sharedworker", &mut set),
            "serviceworker" => add("serviceworker", &mut set),
            "dedicatedworker-module" => add("worker", &mut set),
            "sharedworker-module" => add("sharedworker", &mut set),
            "serviceworker-module" => add("serviceworker", &mut set),
            "!window" => remove("window", &mut set),
            "!worker" | "!dedicatedworker" => remove("worker", &mut set),
            "!sharedworker" => remove("sharedworker", &mut set),
            "!serviceworker" => remove("serviceworker", &mut set),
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

fn extract_html_attr(tag_attrs: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            break;
        }
        let name = &tag_attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = tag_attrs[vstart..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                    i += 1;
                }
                val = tag_attrs[vstart..i].to_string();
            }
        }
        if name.eq_ignore_ascii_case(attr_name) {
            return Some(val);
        }
    }
    None
}

fn is_html_reftest(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    lower.contains("rel=\"match\"")
        || lower.contains("rel='match'")
        || lower.contains("rel=match")
        || lower.contains("rel=\"mismatch\"")
        || lower.contains("rel='mismatch'")
        || lower.contains("rel=mismatch")
}

fn expand_upstream_source_file(
    fs_path: &Path,
    rel_path: &str,
    suite_name: &str,
    commit: &str,
) -> Result<Vec<DiscoveredUpstreamCase>> {
    let mut out = Vec::new();
    let file_https = rel_path.contains(".https.") || rel_path.contains(".h2.");

    if let Some(stem) = rel_path.strip_suffix(".any.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (globals, variants, long_timeout) = parse_js_meta(&source);
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for g in globals {
            let (html_path, global_label, force_https) = match g.as_str() {
                "window" => (format!("/{stem}.any.html"), "window", false),
                "worker" => (format!("/{stem}.any.worker.html"), "worker", false),
                "sharedworker" => (
                    format!("/{stem}.any.sharedworker.html"),
                    "sharedworker",
                    false,
                ),
                "serviceworker" => (format!("/{stem}.any.serviceworker.html"), "window", true),
                _ => continue,
            };
            for var in &variants {
                let url_path = format!("{html_path}{var}");
                out.push(make_discovered_case(
                    &url_path,
                    rel_path,
                    suite_name,
                    global_label,
                    timeout_ms,
                    file_https || force_https,
                    commit,
                ));
            }
        }
        return Ok(out);
    }

    if let Some(stem) = rel_path.strip_suffix(".window.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (_globals, variants, long_timeout) = parse_js_meta(&source);
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for var in &variants {
            let url_path = format!("/{stem}.window.html{var}");
            out.push(make_discovered_case(
                &url_path, rel_path, suite_name, "window", timeout_ms, file_https, commit,
            ));
        }
        return Ok(out);
    }

    if let Some(stem) = rel_path.strip_suffix(".worker.js") {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        let (_globals, variants, long_timeout) = parse_js_meta(&source);
        let timeout_ms = if long_timeout { 60_000 } else { 10_000 };
        for var in &variants {
            let url_path = format!("/{stem}.worker.html{var}");
            out.push(make_discovered_case(
                &url_path, rel_path, suite_name, "worker", timeout_ms, file_https, commit,
            ));
        }
        return Ok(out);
    }

    let is_html_like = rel_path.ends_with(".html")
        || rel_path.ends_with(".htm")
        || rel_path.ends_with(".xhtml")
        || rel_path.ends_with(".svg");
    if is_html_like {
        let Ok(source) = std::fs::read_to_string(fs_path) else {
            return Ok(out);
        };
        if !source.contains("testharness.js") || is_html_reftest(&source) {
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
                &url_path, rel_path, suite_name, "window", timeout_ms, file_https, commit,
            );
            item.plan.test.test_type = test_type.to_string();
            out.push(item);
        }
    }

    Ok(out)
}

fn make_discovered_case(
    url_path_and_query: &str,
    rel_source_path: &str,
    suite_name: &str,
    global_label: &str,
    timeout_ms: u64,
    https: bool,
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
        suite_name: suite_name.to_string(),
    }
}

#[derive(Deserialize)]
struct WptserveReadyInfo {
    http_port: u16,
    https_port: u16,
}

pub enum UpstreamServerHandle {
    Wptserve {
        child: Child,
        http_port: u16,
        https_port: u16,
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

    pub fn build_request(&self, item: &DiscoveredUpstreamCase) -> WptCaseRequest {
        const INSECURE_HOST: &str = "0.0.0.0";
        let (http_port, https_port) = match self {
            Self::Wptserve {
                http_port,
                https_port,
                ..
            }
            | Self::NativeRust {
                http_port,
                https_port,
                ..
            } => (*http_port, *https_port),
        };
        let host = if !item.https
            && item
                .url_path_and_query
                .starts_with("/WebCryptoAPI/historical.any.")
        {
            INSECURE_HOST
        } else {
            "localhost"
        };
        let url = if item.https {
            format!("https://{host}:{https_port}{}", item.url_path_and_query)
        } else {
            format!("http://{host}:{http_port}{}", item.url_path_and_query)
        };
        WptCaseRequest {
            url,
            wait_until: WptWaitUntil::Load,
            timeout: Duration::from_millis(item.plan.test.timeout_ms),
            actions: Vec::new(),
        }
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
        })
    }

    async fn spawn_native_rust(wpt_root: &Path) -> Result<Self> {
        let mut fallback_roots = Vec::new();
        if let Some(parent) = wpt_root.parent()
            && parent.join("resources/testharness.js").is_file()
        {
            fallback_roots.push(parent.to_path_buf());
        }
        let l_http1 = TcpListener::bind("127.0.0.1:0").await?;
        let p_http1 = l_http1.local_addr()?;
        let l_http2 = TcpListener::bind("127.0.0.1:0").await?;
        let p_http2 = l_http2.local_addr()?;
        let l_https1 = TcpListener::bind("127.0.0.1:0").await?;
        let p_https1 = l_https1.local_addr()?;
        let l_https2 = TcpListener::bind("127.0.0.1:0").await?;
        let p_https2 = l_https2.local_addr()?;

        let tls = build_self_signed_acceptor()?;
        let state = Arc::new(NativeUpstreamState {
            wpt_root: wpt_root.to_path_buf(),
            fallback_roots,
            http_primary: p_http1,
            http_alt: p_http2,
            https_primary: p_https1,
            https_alt: p_https2,
        });

        let app = Router::new()
            .route("/", any(serve_native_upstream))
            .route("/*path", any(serve_native_upstream))
            .with_state(state);

        let (tx1, rx1) = oneshot::channel();
        let (tx2, rx2) = oneshot::channel();
        let (tx3, rx3) = oneshot::channel();
        let (tx4, rx4) = oneshot::channel();

        let app1 = app.clone();
        let t1 = tokio::spawn(async move {
            let _ = axum::serve(l_http1, app1)
                .with_graceful_shutdown(async {
                    let _ = rx1.await;
                })
                .await;
        });
        let app2 = app.clone();
        let t2 = tokio::spawn(async move {
            let _ = axum::serve(l_http2, app2)
                .with_graceful_shutdown(async {
                    let _ = rx2.await;
                })
                .await;
        });
        let app3 = app.clone();
        let tls3 = tls.clone();
        let t3 = tokio::spawn(async move {
            serve_native_https(l_https1, tls3, app3, rx3).await;
        });
        let t4 = tokio::spawn(async move {
            serve_native_https(l_https2, tls, app, rx4).await;
        });

        Ok(Self::NativeRust {
            http_port: p_http1.port(),
            https_port: p_https1.port(),
            shutdown_txs: vec![tx1, tx2, tx3, tx4],
            tasks: vec![t1, t2, t3, t4],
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

struct NativeUpstreamState {
    wpt_root: PathBuf,
    fallback_roots: Vec<PathBuf>,
    http_primary: SocketAddr,
    http_alt: SocketAddr,
    https_primary: SocketAddr,
    https_alt: SocketAddr,
}

pub(crate) fn build_self_signed_acceptor() -> Result<Arc<btls::ssl::SslAcceptor>> {
    use btls::{
        asn1::Asn1Time,
        hash::MessageDigest,
        pkey::PKey,
        rsa::Rsa,
        ssl::{SslAcceptor, SslMethod},
        x509::{X509, X509NameBuilder, extension::SubjectAlternativeName},
    };
    let rsa = Rsa::generate(2048)?;
    let pkey = PKey::from_rsa(rsa)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("CN", "localhost")?;
    let name = name.build();

    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    cert.set_subject_name(&name)?;
    cert.set_issuer_name(&name)?;
    cert.set_pubkey(&pkey)?;
    let not_before = Asn1Time::days_from_now(0)?;
    let not_after = Asn1Time::days_from_now(7)?;
    cert.set_not_before(&not_before)?;
    cert.set_not_after(&not_after)?;
    let san = SubjectAlternativeName::new()
        .dns("localhost")
        .dns("localhost.")
        .ip("127.0.0.1")
        .build(&cert.x509v3_context(None, None))?;
    cert.append_extension(&san)?;
    cert.sign(&pkey, MessageDigest::sha256())?;
    let cert = cert.build();

    let mut b = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls())?;
    b.set_private_key(&pkey)?;
    b.set_certificate(&cert)?;
    b.set_alpn_protos(b"\x08http/1.1").ok();
    Ok(Arc::new(b.build()))
}

async fn serve_native_https(
    listener: TcpListener,
    acceptor: Arc<btls::ssl::SslAcceptor>,
    app: Router,
    mut shutdown_rx: oneshot::Receiver<()>,
) {
    use hyper::server::conn::http1;
    use hyper_util::rt::TokioIo;
    use hyper_util::service::TowerToHyperService;

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => break,
            accepted = listener.accept() => {
                let Ok((tcp, _)) = accepted else { continue };
                let acceptor = acceptor.clone();
                let svc = app.clone();
                tokio::spawn(async move {
                    let Ok(ssl) = btls::ssl::Ssl::new(acceptor.context()) else { return };
                    let Ok(mut tls_stream) = tokio_btls::SslStream::new(ssl, tcp) else { return };
                    if std::pin::Pin::new(&mut tls_stream).accept().await.is_err() { return }
                    let io = TokioIo::new(tls_stream);
                    let _ = http1::Builder::new()
                        .serve_connection(io, TowerToHyperService::new(svc))
                        .with_upgrades()
                        .await;
                });
            }
        }
    }
}

fn try_serve_native_py_handler(
    clean_rel: &str,
    query: &HashMap<String, String>,
) -> Option<Response> {
    match clean_rel {
        "common/redirect.py" | "workers/modules/resources/redirect.py" => {
            let loc = query.get("location")?;
            Some(axum::response::Redirect::temporary(loc).into_response())
        }
        "service-workers/service-worker/resources/redirect.py" => {
            let loc = query.get("Redirect")?;
            Some(axum::response::Redirect::temporary(loc).into_response())
        }
        "workers/support/nosiniff-error-worker.py" => {
            let mut r = typed_response(Vec::new(), "text/html");
            r.headers_mut().insert(
                HeaderName::from_static("x-content-type-options"),
                HeaderValue::from_static("nosniff"),
            );
            Some(r)
        }
        "workers/support/imported_script.py" => {
            let Some(mime) = query.get("mime") else {
                return Some((StatusCode::BAD_REQUEST, "missing mime query").into_response());
            };
            let Ok(hv) = HeaderValue::from_str(mime) else {
                return Some((StatusCode::BAD_REQUEST, "invalid mime query").into_response());
            };
            let mut r = Body::empty().into_response();
            r.headers_mut().insert(CONTENT_TYPE, hv);
            Some(r)
        }
        "workers/interfaces/WorkerGlobalScope/location/helper-redirect.py" => {
            Some(axum::response::Redirect::temporary("post-location-members.js?a").into_response())
        }
        "workers/modules/resources/export-on-load-script.py" => {
            let mut r = typed_response(
                b"export const importedModules = ['export-on-load-script.js'];".to_vec(),
                "text/javascript",
            );
            r.headers_mut().insert(
                HeaderName::from_static("access-control-allow-origin"),
                HeaderValue::from_static("*"),
            );
            r.headers_mut().insert(
                HeaderName::from_static("access-control-allow-headers"),
                HeaderValue::from_static("Service-Worker"),
            );
            Some(r)
        }
        "workers/baseurl/beta/import.py" => {
            Some(axum::response::Redirect::temporary("../gamma/import.js").into_response())
        }
        "workers/baseurl/beta/importScripts.py" => {
            Some(axum::response::Redirect::temporary("../gamma/importScripts.js").into_response())
        }
        "workers/baseurl/beta/sharedworker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/sharedworker.js").into_response())
        }
        "workers/baseurl/beta/worker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/worker.js").into_response())
        }
        "workers/baseurl/beta/xhr.py" => {
            Some(axum::response::Redirect::temporary("../gamma/xhr.js").into_response())
        }
        "workers/baseurl/beta/xhr-worker.py" => {
            Some(axum::response::Redirect::temporary("../gamma/xhr-worker.js").into_response())
        }
        _ => None,
    }
}

async fn serve_native_upstream(
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    State(state): State<Arc<NativeUpstreamState>>,
) -> Response {
    let raw_path = uri.path();
    if raw_path == "/resources/testharnessreport.js" {
        return typed_response(
            UPSTREAM_TESTHARNESSREPORT_JS.as_bytes().to_vec(),
            "application/javascript; charset=utf-8",
        );
    }
    if raw_path == "/resources/testdriver-vendor.js" {
        return typed_response(
            UPSTREAM_TESTDRIVER_VENDOR_JS.as_bytes().to_vec(),
            "application/javascript; charset=utf-8",
        );
    }
    if raw_path == "/common/blank.html" {
        return typed_response(
            b"<!doctype html><title></title>".to_vec(),
            "text/html; charset=utf-8",
        );
    }
    if raw_path == "/common/redirect.py"
        && let Some(loc) = query.get("location")
    {
        return axum::response::Redirect::temporary(loc).into_response();
    }

    let clean_rel = match sanitize_rel_path(raw_path) {
        Some(p) => p,
        None => return (StatusCode::BAD_REQUEST, "invalid path").into_response(),
    };
    if let Some(py_resp) = try_serve_native_py_handler(&clean_rel, &query) {
        return py_resp;
    }
    let raw_query = uri.query().unwrap_or("");

    // Multi-global WPT synthetic HTML/worker wrappers
    if let Some(resp) =
        try_serve_synthetic_multi_global(&clean_rel, raw_query, &query, &state).await
    {
        return resp;
    }

    let Some(fs_path) = resolve_fs_file(&state, &clean_rel) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };

    let ctype = guess_content_type(&fs_path, &clean_rel);
    let mut resp = if (ctype.starts_with("text/")
        && clean_rel != "workers/worker-url-encoding.html")
        || ctype.contains("javascript")
        || ctype.contains("json")
        || ctype.contains("xml")
        || clean_rel.contains(".sub.")
    {
        match tokio::fs::read_to_string(&fs_path).await {
            Ok(text) => {
                let mut text = if clean_rel.contains(".sub.")
                    || query
                        .get("pipe")
                        .is_some_and(|p| p.split('|').any(|s| s.trim() == "sub"))
                {
                    substitute_wpt_vars(&clean_rel, text, &state, &query)
                } else {
                    text
                };
                if clean_rel == "resources/testharness.js" {
                    text.push_str(UPSTREAM_GENERATE_TESTS_SHIM);
                }
                typed_response(text.into_bytes(), ctype)
            }
            Err(_) => match tokio::fs::read(&fs_path).await {
                Ok(bytes) => typed_response(bytes, ctype),
                Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
            },
        }
    } else {
        match tokio::fs::read(&fs_path).await {
            Ok(bytes) => typed_response(bytes, ctype),
            Err(_) => return (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    };

    apply_headers_sidecar(&mut resp, &fs_path).await;
    apply_pipe_query(&mut resp, &query);
    resp
}

async fn try_serve_synthetic_multi_global(
    clean_rel: &str,
    raw_query: &str,
    query: &HashMap<String, String>,
    state: &NativeUpstreamState,
) -> Option<Response> {
    let q_suffix = if raw_query.is_empty() {
        String::new()
    } else {
        format!("?{raw_query}")
    };

    if let Some(stem) = clean_rel.strip_suffix(".any.html") {
        let js_rel = format!("{stem}.any.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let scripts = build_meta_script_tags(&js_rel, &src);
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div>{scripts}<script src=\"/{js_rel}{q_suffix}\"></script>"
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel.strip_suffix(".window.html") {
        let js_rel = format!("{stem}.window.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let scripts = build_meta_script_tags(&js_rel, &src);
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div>{scripts}<script src=\"/{js_rel}{q_suffix}\"></script>"
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel.strip_suffix(".worker.html") {
        if let Some(any_stem) = stem.strip_suffix(".any") {
            let worker_url = format!("/{any_stem}.any.worker.js{q_suffix}");
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new Worker({}));</script>",
                serde_json::to_string(&worker_url).unwrap()
            );
            return Some(typed_response(
                html.into_bytes(),
                "text/html; charset=utf-8",
            ));
        }
        let js_rel = format!("{stem}.worker.js");
        if resolve_fs_file(state, &js_rel).is_some() {
            let worker_url = format!("/{js_rel}{q_suffix}");
            let html = format!(
                "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new Worker({}));</script>",
                serde_json::to_string(&worker_url).unwrap()
            );
            return Some(typed_response(
                html.into_bytes(),
                "text/html; charset=utf-8",
            ));
        }
    }
    if let Some(stem) = clean_rel.strip_suffix(".any.sharedworker.html") {
        let worker_url = format!("/{stem}.any.worker.js{q_suffix}");
        let html = format!(
            "<!doctype html><meta charset=\"utf-8\"><script src=\"/resources/testharness.js\"></script><script src=\"/resources/testharnessreport.js\"></script><body><div id=\"log\"></div><script>fetch_tests_from_worker(new SharedWorker({}));</script>",
            serde_json::to_string(&worker_url).unwrap()
        );
        return Some(typed_response(
            html.into_bytes(),
            "text/html; charset=utf-8",
        ));
    }
    if let Some(stem) = clean_rel
        .strip_suffix(".any.worker.js")
        .or_else(|| clean_rel.strip_suffix(".any.sharedworker.js"))
    {
        let js_rel = format!("{stem}.any.js");
        let fs_js = resolve_fs_file(state, &js_rel)?;
        let src = tokio::fs::read_to_string(&fs_js).await.ok()?;
        let src = if js_rel.contains(".sub.") {
            substitute_wpt_vars(&js_rel, src, state, query)
        } else {
            src
        };
        let mut body = String::from(
            "self.GLOBAL = { isWindow: () => false, isWorker: () => true, isShadowRealm: () => false };\nimportScripts(\"/resources/testharness.js\");\n",
        );
        for r in extract_wpt_meta_script_references(&src) {
            let resolved = resolve_script_ref(&js_rel, &r);
            body.push_str(&format!(
                "importScripts({});\n",
                serde_json::to_string(&resolved).unwrap()
            ));
        }
        body.push_str(&format!(
            "importScripts({});\n",
            serde_json::to_string(&format!("/{js_rel}{q_suffix}")).unwrap()
        ));
        return Some(typed_response(
            body.into_bytes(),
            "application/javascript; charset=utf-8",
        ));
    }
    None
}

fn build_meta_script_tags(js_rel: &str, src: &str) -> String {
    let mut tags = String::new();
    for r in extract_wpt_meta_script_references(src) {
        let resolved = resolve_script_ref(js_rel, &r);
        let escaped = resolved
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        tags.push_str(&format!("<script src=\"{escaped}\"></script>"));
    }
    tags
}

fn resolve_script_ref(base_js_rel: &str, reference: &str) -> String {
    if reference.starts_with('/')
        || reference.starts_with("http://")
        || reference.starts_with("https://")
    {
        return reference.to_string();
    }
    let parent = Path::new(base_js_rel)
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    if parent.is_empty() {
        format!("/{reference}")
    } else {
        format!("/{parent}/{reference}")
    }
}

fn resolve_fs_file(state: &NativeUpstreamState, clean_rel: &str) -> Option<PathBuf> {
    let primary = state.wpt_root.join(clean_rel);
    if primary.is_file() {
        return Some(primary);
    }
    for fb in &state.fallback_roots {
        let cand = fb.join(clean_rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn sanitize_rel_path(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for comp in Path::new(raw.trim_start_matches('/')).components() {
        match comp {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn substitute_wpt_vars(
    clean_rel: &str,
    source: String,
    state: &NativeUpstreamState,
    query: &HashMap<String, String>,
) -> String {
    let p_http1 = state.http_primary.port().to_string();
    let p_http2 = state.http_alt.port().to_string();
    let p_https1 = state.https_primary.port().to_string();
    let p_https2 = state.https_alt.port().to_string();

    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let tok = after[..end].trim();
        let rep = match tok {
            "host" | "browser_host" | "location[hostname]" => Some("localhost".to_string()),
            "location[scheme]" => Some("http".to_string()),
            "location[port]" | "ports[http][0]" => Some(p_http1.clone()),
            "ports[http][1]" => Some(p_http2.clone()),
            "ports[https][0]" => Some(p_https1.clone()),
            "ports[https][1]" => Some(p_https2.clone()),
            "location[host]" => Some(format!("localhost:{p_http1}")),
            "location[origin]" | "location[server]" => Some(format!("http://localhost:{p_http1}")),
            "location[path]" => Some(format!("/{clean_rel}")),
            _ if tok.starts_with("GET[") && tok.ends_with(']') => {
                let k = &tok[4..tok.len() - 1];
                Some(query.get(k).cloned().unwrap_or_default())
            }
            _ if tok.starts_with("domains[") || tok.starts_with("hosts[") => {
                if tok.contains("nonexistent") {
                    Some("nonexistent.localhost".to_string())
                } else if tok.contains("alt") && tok.contains("www2") {
                    Some("localhost.".to_string())
                } else if tok.contains("alt") || tok.contains("www1") {
                    Some("127.0.0.1".to_string())
                } else {
                    Some("localhost".to_string())
                }
            }
            _ => None,
        };
        if let Some(v) = rep {
            out.push_str(&v);
        } else {
            out.push_str("{{");
            out.push_str(&after[..end]);
            out.push_str("}}");
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

async fn apply_headers_sidecar(resp: &mut Response, fs_path: &Path) {
    let sidecar = PathBuf::from(format!("{}.headers", fs_path.display()));
    let Ok(text) = tokio::fs::read_to_string(&sidecar).await else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            )
        {
            resp.headers_mut().append(hn, hv);
        }
    }
}

fn apply_pipe_query(resp: &mut Response, query: &HashMap<String, String>) {
    let Some(pipe) = query.get("pipe") else {
        return;
    };
    for cmd in pipe.split('|').map(str::trim) {
        if let Some(inner) = cmd
            .strip_prefix("status(")
            .and_then(|s| s.strip_suffix(')'))
            && let Ok(code) = inner.trim().parse::<u16>()
            && let Ok(sc) = StatusCode::from_u16(code)
        {
            *resp.status_mut() = sc;
        } else if let Some(inner) = cmd
            .strip_prefix("header(")
            .and_then(|s| s.strip_suffix(')'))
            && let Some((k, v)) = inner.split_once(',')
            && let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.trim().as_bytes()),
                HeaderValue::from_str(v.trim()),
            )
        {
            resp.headers_mut().append(hn, hv);
        }
    }
}

fn is_extensionless_worker_script(clean_rel: &str) -> bool {
    matches!(
        clean_rel,
        "workers/constructors/Worker/1"
            | "workers/constructors/Worker/Infinity"
            | "workers/constructors/Worker/NaN"
            | "workers/constructors/Worker/null"
            | "workers/constructors/Worker/undefined"
            | "workers/constructors/SharedWorker/1"
            | "workers/constructors/SharedWorker/Infinity"
            | "workers/constructors/SharedWorker/NaN"
            | "workers/constructors/SharedWorker/null"
            | "workers/constructors/SharedWorker/undefined"
            | "workers/interfaces/WorkerUtils/importScripts/1"
            | "workers/interfaces/WorkerUtils/importScripts/Infinity"
            | "workers/interfaces/WorkerUtils/importScripts/NaN"
            | "workers/interfaces/WorkerUtils/importScripts/null"
            | "workers/interfaces/WorkerUtils/importScripts/undefined"
    )
}

fn guess_content_type(path: &Path, clean_rel: &str) -> &'static str {
    if clean_rel == "workers/worker-url-encoding.html" {
        return "text/html";
    }
    match path.extension().and_then(|e| e.to_str()) {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("xhtml") => "application/xhtml+xml; charset=utf-8",
        Some("svg") => "image/svg+xml; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("idl" | "txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        None if is_extensionless_worker_script(clean_rel) => "application/javascript",
        _ => "application/octet-stream",
    }
}

fn typed_response(bytes: Vec<u8>, content_type: &'static str) -> Response {
    let mut r = Body::from(bytes).into_response();
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    r
}
