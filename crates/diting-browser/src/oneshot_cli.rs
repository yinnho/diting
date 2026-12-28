//! Zero-server one-shot CLI subcommands for Diting.
//!
//! Runs directly against the in-process V8 + Stealth + GPU engine with zero
//! background daemon, printing clean output to stdout (or `-o <path>`) and
//! returning a standard POSIX exit code:
//!
//! - `diting html <url>`
//! - `diting markdown <url>` (alias `md`)
//! - `diting text <url>`
//! - `diting links <url>`
//! - `diting extract <url> --spec '<json>'`
//! - `diting eval <url> --script '<js>'`
//! - `diting screenshot <url> [-o screenshot.png] [--full-page]`
//! - `diting pdf <url> [-o page.pdf] [--landscape] [--format A4|Letter]`
//! - `diting search <query> [--engines ...] [--limit N] [--json]`

use std::collections::HashSet;
use std::io::Write as _;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::dom_query::{NodeId, attr, parse_html, text_joined};
#[cfg(feature = "screenshot")]
use crate::server;
use crate::server::{FetchWaitUntil, do_eval_async, do_fetch_async, do_search};
use crate::{EvalRequest, FetchRequest, FetchViewport, OutputFormat, RenderTier, SearchRequest};

const SUBCOMMANDS: &[&str] = &[
    "html",
    "markdown",
    "md",
    "text",
    "links",
    "extract",
    "eval",
    "screenshot",
    "pdf",
    "search",
];

pub(crate) fn is_subcommand(arg: &str) -> bool {
    SUBCOMMANDS.contains(&arg)
}

/// Normalize a user-supplied CLI target URL:
/// - Bare hostnames like `example.com` or `news.ycombinator.com/newest` become
///   `https://example.com`.
/// - Existing `http://`, `https://`, `file://`, and `data:` URLs stay intact.
/// - Existing local files on disk resolve to canonical `file://` URLs (caller
///   enables file access when explicitly requested or when reading local HTML).
pub(crate) fn normalize_cli_url(raw: &str) -> Result<(String, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty".to_string());
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("data:")
    {
        return Ok((trimmed.to_string(), false));
    }
    if trimmed.starts_with("file://") {
        return Ok((trimmed.to_string(), true));
    }
    let path = Path::new(trimmed);
    if path.exists() && path.is_file() {
        let canon = std::fs::canonicalize(path)
            .map_err(|e| format!("cannot resolve local file '{trimmed}': {e}"))?;
        let url = url::Url::from_file_path(&canon)
            .map_err(|_| format!("cannot convert path '{}' to file:// URL", canon.display()))?;
        return Ok((url.to_string(), true));
    }
    if trimmed.contains("://") {
        return Ok((trimmed.to_string(), false));
    }
    Ok((format!("https://{trimmed}"), false))
}

fn write_text_output(out_path: Option<&str>, text: &str) -> Result<(), String> {
    match out_path {
        Some(p) if p != "-" => {
            std::fs::write(p, text).map_err(|e| format!("failed to write '{p}': {e}"))
        }
        _ => {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(text.as_bytes())
                .map_err(|e| format!("stdout write failed: {e}"))?;
            if !text.ends_with('\n') {
                stdout
                    .write_all(b"\n")
                    .map_err(|e| format!("stdout write failed: {e}"))?;
            }
            Ok(())
        }
    }
}

#[cfg(feature = "screenshot")]
fn write_binary_output(out_path: &str, bytes: &[u8]) -> Result<(), String> {
    if out_path == "-" {
        let mut stdout = std::io::stdout().lock();
        stdout
            .write_all(bytes)
            .map_err(|e| format!("stdout write failed: {e}"))?;
        return Ok(());
    }
    std::fs::write(out_path, bytes).map_err(|e| format!("failed to write '{out_path}': {e}"))
}

fn next_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_wait_until(raw: &str) -> Result<FetchWaitUntil, String> {
    serde_json::from_value::<FetchWaitUntil>(Value::String(raw.to_string())).map_err(|_| {
        format!(
            "invalid --wait-until '{raw}' (expected domcontentloaded, load, networkidle, domstable, done)"
        )
    })
}

fn parse_render_tier(raw: &str) -> Result<RenderTier, String> {
    match raw.to_ascii_lowercase().as_str() {
        "auto" => Ok(RenderTier::Auto),
        "http" | "raw" => Ok(RenderTier::Http),
        "browser" | "js" => Ok(RenderTier::Browser),
        _ => Err(format!(
            "invalid --tier '{raw}' (expected auto, http, or browser)"
        )),
    }
}

fn apply_common_network_flags(allow_private: bool, allow_file: bool, allow_network: Option<&str>) {
    if allow_private {
        diting::diting_net::client::set_allow_private_network(true);
    }
    if allow_file {
        diting::diting_net::client::set_allow_file_access(true);
    }
    if let Some(spec) = allow_network {
        diting::diting_net::client::set_allow_network(Some(spec));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtractedLink {
    pub text: String,
    pub href: String,
}

/// Extract deduplicated resolved hyperlinks from an HTML document.
pub(crate) fn extract_links_from_html(html: &str, base_url: &str) -> Vec<ExtractedLink> {
    let base = url::Url::parse(base_url).ok();
    let doc = parse_html(html);
    let Ok(anchors) = doc.query_selector_all("a[href]") else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in anchors {
        let Some(raw_href) = attr(&doc, id, "href") else {
            continue;
        };
        let href_trim = raw_href.trim();
        if href_trim.is_empty()
            || href_trim.starts_with('#')
            || href_trim
                .get(..11)
                .is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
        {
            continue;
        }
        let resolved = match &base {
            Some(b) => b
                .join(href_trim)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| href_trim.to_string()),
            None => href_trim.to_string(),
        };
        if !seen.insert(resolved.clone()) {
            continue;
        }
        let text = text_joined(&doc, id, " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ExtractedLink {
            text,
            href: resolved,
        });
    }
    out
}

fn extract_node_value(
    doc: &crate::dom_query::DomTree,
    id: NodeId,
    attr_name: Option<&str>,
    as_html: bool,
    base: Option<&url::Url>,
) -> Value {
    if as_html {
        return Value::String(doc.outer_html(id));
    }
    if let Some(name) = attr_name {
        return match attr(doc, id, name) {
            Some(v) => {
                let val = if (name.eq_ignore_ascii_case("href") || name.eq_ignore_ascii_case("src"))
                    && let Some(b) = base
                {
                    b.join(v.trim())
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| v.trim().to_string())
                } else {
                    v.trim().to_string()
                };
                Value::String(val)
            }
            None => Value::Null,
        };
    }
    let txt = text_joined(doc, id, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Value::String(txt)
}

fn eval_extract_spec(
    doc: &crate::dom_query::DomTree,
    spec: &Value,
    base: Option<&url::Url>,
    depth: usize,
) -> Result<Value, String> {
    if depth > 16 {
        return Err("extract spec exceeds maximum nesting depth (16)".to_string());
    }
    match spec {
        Value::String(selector) => {
            let matches = doc
                .query_selector_all(selector)
                .map_err(|_| format!("invalid CSS selector: '{selector}'"))?;
            Ok(matches
                .first()
                .map(|&id| extract_node_value(doc, id, None, false, base))
                .unwrap_or(Value::Null))
        }
        Value::Array(arr) => {
            if arr.len() == 1
                && let Some(selector) = arr[0].as_str()
            {
                let matches = doc
                    .query_selector_all(selector)
                    .map_err(|_| format!("invalid CSS selector: '{selector}'"))?;
                return Ok(Value::Array(
                    matches
                        .into_iter()
                        .map(|id| extract_node_value(doc, id, None, false, base))
                        .collect(),
                ));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(eval_extract_spec(doc, item, base, depth + 1)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            if let Some(sel) = map.get("selector").and_then(Value::as_str) {
                let attr_name = map.get("attr").and_then(Value::as_str);
                let as_html = map.get("html").and_then(Value::as_bool).unwrap_or(false);
                let all = map.get("all").and_then(Value::as_bool).unwrap_or(false);
                let matches = doc
                    .query_selector_all(sel)
                    .map_err(|_| format!("invalid CSS selector: '{sel}'"))?;
                if all {
                    return Ok(Value::Array(
                        matches
                            .into_iter()
                            .map(|id| extract_node_value(doc, id, attr_name, as_html, base))
                            .collect(),
                    ));
                }
                return Ok(matches
                    .first()
                    .map(|&id| extract_node_value(doc, id, attr_name, as_html, base))
                    .unwrap_or(Value::Null));
            }
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), eval_extract_spec(doc, v, base, depth + 1)?);
            }
            Ok(Value::Object(out))
        }
        _ => Err(
            "extract spec values must be CSS selector strings, [\"selector\"] arrays, or objects"
                .to_string(),
        ),
    }
}

/// Evaluate a declarative JSON extraction spec against an HTML document.
pub(crate) fn extract_from_html(html: &str, base_url: &str, spec: &Value) -> Result<Value, String> {
    let base = url::Url::parse(base_url).ok();
    let doc = parse_html(html);
    eval_extract_spec(&doc, spec, base.as_ref(), 0)
}

fn subcommand_help(cmd: &str) -> &'static str {
    match cmd {
        "html" => {
            "Usage: diting html <URL> [OPTIONS]\n\n\
             Render a page (with V8 JS) and print its HTML.\n\n\
             Options:\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)\n  \
             --selector <CSS>          limit output to matching elements\n  \
             --tier <auto|http|browser> render tier (default: browser)\n  \
             --wait-until <COND>       domcontentloaded | load | networkidle | domstable\n  \
             --wait-ms <MS>            extra settle delay in milliseconds\n  \
             --timeout <MS>            navigation timeout in milliseconds\n  \
             --max-chars <N>           character limit (0 = unlimited, default: 0)\n  \
             --width <PX>              viewport width in CSS px (default: 1280)\n  \
             --height <PX>             viewport height in CSS px (default: 800)\n  \
             --disable-css             skip external stylesheet downloads\n  \
             --proxy                   route via configured proxy\n  \
             --json                    wrap response as full JSON\n  \
             --allow-private-network   permit private/loopback URLs\n  \
             --allow-file-access       permit file:// URLs"
        }
        "markdown" | "md" => {
            "Usage: diting markdown <URL> [OPTIONS]\n\n\
             Render a page and print clean Agent Markdown.\n\n\
             Options:\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)\n  \
             --citations               numbered reference-link Markdown\n  \
             --selector <CSS>          extract only matching elements\n  \
             --full-document           keep header/nav/footer landmarks\n  \
             --tier <auto|http|browser> render tier (default: auto)\n  \
             --wait-until <COND>       domcontentloaded | load | networkidle | domstable\n  \
             --wait-ms <MS>            extra settle delay in milliseconds\n  \
             --timeout <MS>            navigation timeout in milliseconds\n  \
             --max-chars <N>           character limit (0 = unlimited, default: 0)\n  \
             --width <PX>              viewport width in CSS px (default: 1280)\n  \
             --height <PX>             viewport height in CSS px (default: 800)\n  \
             --disable-css             skip external stylesheet downloads\n  \
             --raw                     keep unsanitized content\n  \
             --proxy                   route via configured proxy\n  \
             --json                    wrap response as full JSON\n  \
             --allow-private-network   permit private/loopback URLs\n  \
             --allow-file-access       permit file:// URLs"
        }
        "text" => {
            "Usage: diting text <URL> [OPTIONS]\n\n\
             Render a page and print plain text.\n\n\
             Options:\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)\n  \
             --selector <CSS>          extract only matching elements\n  \
             --tier <auto|http|browser> render tier (default: auto)\n  \
             --wait-until <COND>       domcontentloaded | load | networkidle | domstable\n  \
             --timeout <MS>            navigation timeout in milliseconds\n  \
             --max-chars <N>           character limit (0 = unlimited, default: 0)\n  \
             --width <PX>              viewport width in CSS px (default: 1280)\n  \
             --height <PX>             viewport height in CSS px (default: 800)\n  \
             --proxy                   route via configured proxy\n  \
             --json                    wrap response as full JSON"
        }
        "links" => {
            "Usage: diting links <URL> [OPTIONS]\n\n\
             Render a page and list deduplicated resolved links.\n\n\
             Options:\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)\n  \
             --json                    emit JSON array of {text, href} objects\n  \
             --tier <auto|http|browser> render tier (default: browser)\n  \
             --wait-until <COND>       domcontentloaded | load | networkidle | domstable\n  \
             --timeout <MS>            navigation timeout in milliseconds\n  \
             --disable-css             skip external stylesheet downloads\n  \
             --proxy                   route via configured proxy"
        }
        "extract" => {
            "Usage: diting extract <URL> --spec '<JSON>' [OPTIONS]\n\n\
             Extract structured JSON fields from a rendered page using CSS selectors.\n\n\
             Spec examples:\n  \
             '{\"title\":\"h1\",\"about\":\"p\"}'\n  \
             '{\"items\":[\"li.card\"],\"links\":{\"selector\":\"a\",\"attr\":\"href\",\"all\":true}}'\n\n\
             Options:\n  \
             --spec <JSON>             JSON extraction spec (or @path/to/spec.json)\n  \
             -o, --output <FILE>       write JSON output to file ('-' for stdout)\n  \
             --tier <auto|http|browser> render tier (default: browser)\n  \
             --wait-until <COND>       domcontentloaded | load | networkidle | domstable\n  \
             --timeout <MS>            navigation timeout in milliseconds\n  \
             --disable-css             skip external stylesheet downloads\n  \
             --proxy                   route via configured proxy"
        }
        "eval" => {
            "Usage: diting eval <URL> --script '<JS>' [OPTIONS]\n\n\
             Run a JavaScript expression on a rendered page and print JSON.\n\n\
             Options:\n  \
             -e, --script <JS>         JavaScript expression to evaluate\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)\n  \
             --wait-secs <N>           extra settle seconds after load\n  \
             --proxy                   route via configured proxy"
        }
        "screenshot" => {
            "Usage: diting screenshot <URL> [OPTIONS]\n\n\
             Render a page to PNG (uses hardware GPU automatically when built with --features gpu).\n\n\
             Options:\n  \
             -o, --output <FILE>       output PNG path (default: screenshot.png, '-' for stdout)\n  \
             --full-page               capture full scrolled document height\n  \
             --width <PX>              viewport width (default: 1280)\n  \
             --height <PX>             viewport height (default: 800)\n  \
             --scale, --dpr <F32>      device pixel ratio (default: 1.0)\n  \
             --selector <CSS>          crop screenshot to matching element\n  \
             --wait-secs <N>           extra settle seconds after load\n  \
             --proxy                   route via configured proxy"
        }
        "pdf" => {
            "Usage: diting pdf <URL> [OPTIONS]\n\n\
             Render a page to a paginated PDF document.\n\n\
             Options:\n  \
             -o, --output <FILE>       output PDF path (default: page.pdf, '-' for stdout)\n  \
             --format <A4|Letter>      paper preset (default: A4 = 794x1123)\n  \
             --landscape               swap page width and height\n  \
             --width <PX>              explicit page width in CSS px\n  \
             --height <PX>             explicit page height in CSS px\n  \
             --selector <CSS>          slides mode (one page per match)\n  \
             --max-pages <N>           maximum pages (default: 50)\n  \
             --proxy                   route via configured proxy"
        }
        "search" => {
            "Usage: diting search <QUERY> [OPTIONS]\n\n\
             Run Diting's 21-engine meta-search directly from the terminal.\n\n\
             Options:\n  \
             --engines <A,B>           comma-separated search engine filter\n  \
             --categories <CAT>        general | news | tech | academic | social | images | ...\n  \
             --limit <N>               max results (default: 10)\n  \
             --lang <TAG>              language hint (default: en-US)\n  \
             --fetch-top <N>           fetch and attach Markdown for top N results\n  \
             --time-range <WIN>        day | week | month | year\n  \
             --proxy                   route via configured proxy\n  \
             --json                    emit structured JSON\n  \
             -o, --output <FILE>       write output to file ('-' for stdout)"
        }
        _ => "Run `diting --help` for usage.",
    }
}

/// Entrypoint for all zero-server one-shot CLI subcommands.
/// Returns a POSIX process exit code (`0` = ok, `1` = runtime error, `2` = usage).
pub(crate) async fn run(cmd: &str, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", subcommand_help(cmd));
        return 0;
    }
    let res = match cmd {
        "html" => run_fetch_like(cmd, OutputFormat::Html, RenderTier::Browser, args).await,
        "markdown" | "md" => {
            run_fetch_like(cmd, OutputFormat::Markdown, RenderTier::Auto, args).await
        }
        "text" => run_fetch_like(cmd, OutputFormat::Text, RenderTier::Auto, args).await,
        "links" => run_links(args).await,
        "extract" => run_extract(args).await,
        "eval" => run_eval(args).await,
        "screenshot" => run_screenshot(args).await,
        "pdf" => run_pdf(args).await,
        "search" => run_search(args).await,
        _ => Err((2, format!("unknown subcommand '{cmd}'"))),
    };
    match res {
        Ok(()) => 0,
        Err((code, msg)) => {
            eprintln!("diting {cmd}: {msg}");
            code
        }
    }
}

async fn run_fetch_like(
    cmd: &str,
    default_fmt: OutputFormat,
    default_tier: RenderTier,
    args: &[String],
) -> Result<(), (i32, String)> {
    let mut url_arg: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut format = default_fmt;
    let mut tier = default_tier;
    let mut selector: Option<String> = None;
    let mut wait_until: Option<FetchWaitUntil> = None;
    let mut wait_ms: Option<u64> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut max_chars: usize = 0;
    let mut disable_css = false;
    let mut full_document = false;
    let mut sanitize = true;
    let mut use_proxy = false;
    let mut as_json = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-o" | "--output" => {
                out_path = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--selector" => {
                selector = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--tier" => {
                tier = parse_render_tier(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                    .map_err(|e| (2, e))?;
            }
            "--wait-until" => {
                wait_until = Some(
                    parse_wait_until(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                        .map_err(|e| (2, e))?,
                );
            }
            "--wait-ms" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                wait_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --wait-ms '{raw}'")))?,
                );
            }
            "--timeout" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                timeout_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --timeout '{raw}'")))?,
                );
            }
            "--max-chars" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                max_chars = raw
                    .parse::<usize>()
                    .map_err(|_| (2, format!("invalid --max-chars '{raw}'")))?;
            }
            "--width" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                width = Some(
                    raw.parse::<u32>()
                        .map_err(|_| (2, format!("invalid --width '{raw}'")))?,
                );
            }
            "--height" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                height = Some(
                    raw.parse::<u32>()
                        .map_err(|_| (2, format!("invalid --height '{raw}'")))?,
                );
            }
            "--citations" => format = OutputFormat::Citations,
            "--disable-css" => disable_css = true,
            "--full-document" => full_document = true,
            "--raw" => sanitize = false,
            "--proxy" => use_proxy = true,
            "--json" => as_json = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((2, format!("unknown flag '{a}' (see `diting {cmd} --help`)")));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    let raw_url =
        url_arg.ok_or_else(|| (2, format!("missing <URL> (see `diting {cmd} --help`)")))?;
    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let viewport = match (width, height) {
        (Some(w), Some(h)) => Some(FetchViewport {
            width: w,
            height: h,
        }),
        (Some(w), None) => Some(FetchViewport {
            width: w,
            height: 800,
        }),
        (None, Some(h)) => Some(FetchViewport {
            width: 1280,
            height: h,
        }),
        (None, None) => None,
    };

    let req = FetchRequest {
        url,
        format,
        selector,
        wait_ms,
        wait_until,
        timeout_ms,
        use_proxy,
        max_chars,
        render_tier: tier,
        sanitize,
        full_document,
        viewport,
        disable_css,
        ..Default::default()
    };

    let resp = do_fetch_async(req).await.map_err(|e| (1, format!("{e}")))?;

    let rendered = if as_json {
        serde_json::to_string_pretty(&resp).map_err(|e| (1, e.to_string()))?
    } else {
        resp.content
    };
    write_text_output(out_path.as_deref(), &rendered).map_err(|e| (1, e))
}

async fn run_links(args: &[String]) -> Result<(), (i32, String)> {
    let mut url_arg: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut tier = RenderTier::Browser;
    let mut wait_until: Option<FetchWaitUntil> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut disable_css = true;
    let mut use_proxy = false;
    let mut as_json = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-o" | "--output" => {
                out_path = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--tier" => {
                tier = parse_render_tier(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                    .map_err(|e| (2, e))?;
            }
            "--wait-until" => {
                wait_until = Some(
                    parse_wait_until(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                        .map_err(|e| (2, e))?,
                );
            }
            "--timeout" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                timeout_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --timeout '{raw}'")))?,
                );
            }
            "--disable-css" => disable_css = true,
            "--with-css" => disable_css = false,
            "--proxy" => use_proxy = true,
            "--json" => as_json = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((2, format!("unknown flag '{a}' (see `diting links --help`)")));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    let raw_url = url_arg.ok_or_else(|| (2, "missing <URL> (see `diting links --help`)".into()))?;
    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let req = FetchRequest {
        url,
        format: OutputFormat::Html,
        wait_until,
        timeout_ms,
        use_proxy,
        max_chars: 0,
        render_tier: tier,
        sanitize: false,
        full_document: true,
        disable_css,
        ..Default::default()
    };
    let resp = do_fetch_async(req).await.map_err(|e| (1, format!("{e}")))?;
    let links = extract_links_from_html(&resp.content, &resp.url);

    let out = if as_json {
        let items: Vec<Value> = links
            .into_iter()
            .map(|l| json!({ "text": l.text, "href": l.href }))
            .collect();
        serde_json::to_string_pretty(&items).map_err(|e| (1, e.to_string()))?
    } else {
        links
            .into_iter()
            .map(|l| l.href)
            .collect::<Vec<_>>()
            .join("\n")
    };
    write_text_output(out_path.as_deref(), &out).map_err(|e| (1, e))
}

async fn run_extract(args: &[String]) -> Result<(), (i32, String)> {
    let mut url_arg: Option<String> = None;
    let mut spec_raw: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut tier = RenderTier::Browser;
    let mut wait_until: Option<FetchWaitUntil> = None;
    let mut timeout_ms: Option<u64> = None;
    let mut disable_css = true;
    let mut use_proxy = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--spec" | "-s" => {
                spec_raw = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "-o" | "--output" => {
                out_path = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--tier" => {
                tier = parse_render_tier(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                    .map_err(|e| (2, e))?;
            }
            "--wait-until" => {
                wait_until = Some(
                    parse_wait_until(next_val(args, &mut i, a).map_err(|e| (2, e))?)
                        .map_err(|e| (2, e))?,
                );
            }
            "--timeout" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                timeout_ms = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --timeout '{raw}'")))?,
                );
            }
            "--disable-css" => disable_css = true,
            "--with-css" => disable_css = false,
            "--proxy" => use_proxy = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((
                    2,
                    format!("unknown flag '{a}' (see `diting extract --help`)"),
                ));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    let raw_url =
        url_arg.ok_or_else(|| (2, "missing <URL> (see `diting extract --help`)".into()))?;
    let spec_str = spec_raw.ok_or_else(|| {
        (
            2,
            "missing --spec '<JSON>' (see `diting extract --help`)".into(),
        )
    })?;
    let spec_body = if let Some(path) = spec_str.strip_prefix('@') {
        std::fs::read_to_string(path)
            .map_err(|e| (2, format!("cannot read spec file '{path}': {e}")))?
    } else {
        spec_str
    };
    let spec_val: Value =
        serde_json::from_str(&spec_body).map_err(|e| (2, format!("invalid --spec JSON: {e}")))?;

    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let req = FetchRequest {
        url,
        format: OutputFormat::Html,
        wait_until,
        timeout_ms,
        use_proxy,
        max_chars: 0,
        render_tier: tier,
        sanitize: false,
        full_document: true,
        disable_css,
        ..Default::default()
    };
    let resp = do_fetch_async(req).await.map_err(|e| (1, format!("{e}")))?;
    let extracted = extract_from_html(&resp.content, &resp.url, &spec_val).map_err(|e| (2, e))?;
    let out = serde_json::to_string_pretty(&extracted).map_err(|e| (1, e.to_string()))?;
    write_text_output(out_path.as_deref(), &out).map_err(|e| (1, e))
}

async fn run_eval(args: &[String]) -> Result<(), (i32, String)> {
    let mut url_arg: Option<String> = None;
    let mut script_arg: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut wait_secs: Option<u64> = None;
    let mut use_proxy = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--script" | "-e" => {
                script_arg = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "-o" | "--output" => {
                out_path = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--wait-secs" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                wait_secs = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --wait-secs '{raw}'")))?,
                );
            }
            "--proxy" => use_proxy = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((2, format!("unknown flag '{a}' (see `diting eval --help`)")));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else if script_arg.is_none() {
                    script_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    let raw_url = url_arg.ok_or_else(|| (2, "missing <URL> (see `diting eval --help`)".into()))?;
    let script = script_arg.ok_or_else(|| {
        (
            2,
            "missing --script '<JS>' (see `diting eval --help`)".into(),
        )
    })?;
    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let req = EvalRequest {
        url,
        script,
        wait_secs,
        use_proxy,
        cookies: Vec::new(),
        tls_fingerprint: None,
    };
    let resp = do_eval_async(req).await.map_err(|e| (1, format!("{e}")))?;
    let out = match &resp.result {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).map_err(|e| (1, e.to_string()))?,
    };
    write_text_output(out_path.as_deref(), &out).map_err(|e| (1, e))
}

#[cfg(feature = "screenshot")]
async fn run_screenshot(args: &[String]) -> Result<(), (i32, String)> {
    use base64::Engine as _;

    let mut url_arg: Option<String> = None;
    let mut out_path = "screenshot.png".to_string();
    let mut width: u32 = 1280;
    let mut height: u32 = 800;
    let mut scale: f32 = 1.0;
    let mut full_page = false;
    let mut selector: Option<String> = None;
    let mut wait_secs: Option<u64> = None;
    let mut use_proxy = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-o" | "--output" => {
                out_path = next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string();
            }
            "--width" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                width = raw
                    .parse::<u32>()
                    .map_err(|_| (2, format!("invalid --width '{raw}'")))?;
            }
            "--height" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                height = raw
                    .parse::<u32>()
                    .map_err(|_| (2, format!("invalid --height '{raw}'")))?;
            }
            "--scale" | "--dpr" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                scale = raw
                    .parse::<f32>()
                    .map_err(|_| (2, format!("invalid {a} '{raw}'")))?;
            }
            "--full-page" => full_page = true,
            "--selector" => {
                selector = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--wait-secs" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                wait_secs = Some(
                    raw.parse::<u64>()
                        .map_err(|_| (2, format!("invalid --wait-secs '{raw}'")))?,
                );
            }
            "--proxy" => use_proxy = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((
                    2,
                    format!("unknown flag '{a}' (see `diting screenshot --help`)"),
                ));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    let raw_url =
        url_arg.ok_or_else(|| (2, "missing <URL> (see `diting screenshot --help`)".into()))?;
    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let req = crate::ScreenshotRequest {
        html: None,
        url,
        width: width.clamp(1, 16384),
        height: height.clamp(1, 16384),
        scale: if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.1, 8.0)
        } else {
            1.0
        },
        full_page,
        wait_secs: wait_secs.map(|w| w.min(120)),
        selector,
        selector_all: false,
        diting_rects: false,
        engine: None,
        use_proxy,
        cookies: Vec::new(),
        tls_fingerprint: None,
    };

    let resp = server::do_screenshot_async(req)
        .await
        .map_err(|e| (1, format!("{e}")))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&resp.image_base64)
        .map_err(|e| (1, format!("failed to decode PNG payload: {e}")))?;
    write_binary_output(&out_path, &bytes).map_err(|e| (1, e))?;
    if out_path != "-" {
        eprintln!(
            "saved {out_path} ({}x{}, {} bytes)",
            resp.width,
            resp.height,
            bytes.len()
        );
    }
    Ok(())
}

#[cfg(not(feature = "screenshot"))]
async fn run_screenshot(_args: &[String]) -> Result<(), (i32, String)> {
    Err((
        1,
        "this binary was built without `--features screenshot`".to_string(),
    ))
}

#[cfg(all(feature = "screenshot", feature = "authoring"))]
async fn run_pdf(args: &[String]) -> Result<(), (i32, String)> {
    use base64::Engine as _;

    let mut url_arg: Option<String> = None;
    let mut out_path = "page.pdf".to_string();
    let mut width: u32 = 794;
    let mut height: u32 = 1123;
    let mut landscape = false;
    let mut selector: Option<String> = None;
    let mut max_pages: usize = 50;
    let mut use_proxy = false;
    let mut allow_private = false;
    let mut allow_file = false;
    let mut allow_network: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-o" | "--output" => {
                out_path = next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string();
            }
            "--format" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                match raw.to_ascii_lowercase().as_str() {
                    "a4" => {
                        width = 794;
                        height = 1123;
                    }
                    "letter" => {
                        width = 816;
                        height = 1056;
                    }
                    _ => {
                        return Err((
                            2,
                            format!("invalid --format '{raw}' (expected A4 or Letter)"),
                        ));
                    }
                }
            }
            "--landscape" => landscape = true,
            "--width" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                width = raw
                    .parse::<u32>()
                    .map_err(|_| (2, format!("invalid --width '{raw}'")))?;
            }
            "--height" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                height = raw
                    .parse::<u32>()
                    .map_err(|_| (2, format!("invalid --height '{raw}'")))?;
            }
            "--selector" => {
                selector = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--max-pages" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                max_pages = raw
                    .parse::<usize>()
                    .map_err(|_| (2, format!("invalid --max-pages '{raw}'")))?;
            }
            "--proxy" => use_proxy = true,
            "--allow-private-network" => allow_private = true,
            "--allow-file-access" => allow_file = true,
            "--allow-network" => {
                allow_network = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((2, format!("unknown flag '{a}' (see `diting pdf --help`)")));
            }
            _ => {
                if url_arg.is_none() {
                    url_arg = Some(a.to_string());
                } else {
                    return Err((2, format!("unexpected extra argument '{a}'")));
                }
            }
        }
        i += 1;
    }

    if landscape && width < height {
        std::mem::swap(&mut width, &mut height);
    }

    let raw_url = url_arg.ok_or_else(|| (2, "missing <URL> (see `diting pdf --help`)".into()))?;
    let (url, is_local_file) = normalize_cli_url(&raw_url).map_err(|e| (2, e))?;
    apply_common_network_flags(
        allow_private,
        allow_file || is_local_file,
        allow_network.as_deref(),
    );

    let req = crate::PdfRequest {
        url,
        format: "pdf".to_string(),
        width: width.clamp(1, 16384),
        height: height.clamp(1, 16384),
        selector,
        max_pages: max_pages.clamp(1, 1000),
        jpeg_quality: 90,
        use_proxy,
        cookies: Vec::new(),
        tls_fingerprint: None,
    };

    let resp = server::do_pdf_async(req)
        .await
        .map_err(|e| (1, format!("{e}")))?;
    let b64 = resp
        .pdf_base64
        .ok_or_else(|| (1, "PDF encoder returned no bytes".to_string()))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| (1, format!("failed to decode PDF payload: {e}")))?;
    write_binary_output(&out_path, &bytes).map_err(|e| (1, e))?;
    if out_path != "-" {
        eprintln!(
            "saved {out_path} ({} page(s), {} bytes)",
            resp.pages,
            bytes.len()
        );
    }
    Ok(())
}

#[cfg(not(all(feature = "screenshot", feature = "authoring")))]
async fn run_pdf(_args: &[String]) -> Result<(), (i32, String)> {
    Err((
        1,
        "this binary was built without `--features screenshot,authoring`".to_string(),
    ))
}

async fn run_search(args: &[String]) -> Result<(), (i32, String)> {
    let mut query_parts: Vec<String> = Vec::new();
    let mut engines: Vec<String> = Vec::new();
    let mut categories = "general".to_string();
    let mut language = "en-US".to_string();
    let mut max_results: usize = 10;
    let mut fetch_top: usize = 0;
    let mut time_range: Option<String> = None;
    let mut use_proxy = false;
    let mut as_json = false;
    let mut out_path: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--engines" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                engines.extend(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
            }
            "--categories" | "--category" => {
                categories = next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string();
            }
            "--lang" | "--language" => {
                language = next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string();
            }
            "--limit" | "-n" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                max_results = raw
                    .parse::<usize>()
                    .map_err(|_| (2, format!("invalid {a} '{raw}'")))?;
            }
            "--fetch-top" => {
                let raw = next_val(args, &mut i, a).map_err(|e| (2, e))?;
                fetch_top = raw
                    .parse::<usize>()
                    .map_err(|_| (2, format!("invalid --fetch-top '{raw}'")))?;
            }
            "--time-range" => {
                time_range = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            "--proxy" => use_proxy = true,
            "--json" => as_json = true,
            "-o" | "--output" => {
                out_path = Some(next_val(args, &mut i, a).map_err(|e| (2, e))?.to_string());
            }
            _ if a.starts_with('-') => {
                return Err((
                    2,
                    format!("unknown flag '{a}' (see `diting search --help`)"),
                ));
            }
            _ => query_parts.push(a.to_string()),
        }
        i += 1;
    }

    let q = query_parts.join(" ");
    if q.trim().is_empty() {
        return Err((2, "missing <QUERY> (see `diting search --help`)".into()));
    }

    let req = SearchRequest {
        q,
        fetch_top,
        categories,
        language,
        max_results: max_results.clamp(1, 50),
        max_chars_per: 4000,
        wait_secs: 3,
        use_proxy,
        engines,
        time_range,
    };

    let resp = do_search(req).await.map_err(|e| (1, format!("{e:?}")))?;
    let out = if as_json {
        serde_json::to_string_pretty(&resp).map_err(|e| (1, e.to_string()))?
    } else {
        let mut lines = Vec::new();
        for (idx, item) in resp.results.iter().enumerate() {
            lines.push(format!("{}. {}\n   {}", idx + 1, item.title, item.url));
            if !item.snippet.is_empty() {
                lines.push(format!("   {}", item.snippet));
            }
            if let Some(content) = item.content.as_deref()
                && !content.is_empty()
            {
                lines.push(format!("   ---\n   {content}"));
            }
        }
        lines.join("\n")
    };
    write_text_output(out_path.as_deref(), &out).map_err(|e| (1, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_cli_url_prepends_https_and_preserves_schemes() {
        assert_eq!(
            normalize_cli_url("example.com").unwrap(),
            ("https://example.com".to_string(), false)
        );
        assert_eq!(
            normalize_cli_url("http://127.0.0.1:8080/a").unwrap(),
            ("http://127.0.0.1:8080/a".to_string(), false)
        );
        assert_eq!(
            normalize_cli_url("data:text/html,<h1>hi</h1>").unwrap(),
            ("data:text/html,<h1>hi</h1>".to_string(), false)
        );
        assert!(normalize_cli_url("   ").is_err());
    }

    #[test]
    fn extract_links_resolves_relative_dedups_and_skips_javascript() {
        let html = r##"
            <html><body>
                <a href="/docs">  Docs <b>Guide</b> </a>
                <a href="https://example.com/docs">Dup</a>
                <a href="#top">Jump</a>
                <a href="javascript:void(0)">Noop</a>
                <a href="https://other.test/x">Other</a>
            </body></html>
        "##;
        let links = extract_links_from_html(html, "https://example.com/home");
        assert_eq!(
            links,
            vec![
                ExtractedLink {
                    text: "Docs Guide".to_string(),
                    href: "https://example.com/docs".to_string(),
                },
                ExtractedLink {
                    text: "Other".to_string(),
                    href: "https://other.test/x".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extract_from_html_supports_string_array_object_and_nested_specs() {
        let html = r#"
            <html><body>
                <h1>Hello <span>Diting</span></h1>
                <p class="lead">Fast browser.</p>
                <ul><li class="k">One</li><li class="k">Two</li></ul>
                <nav><a href="/a">A</a><a href="/b">B</a></nav>
            </body></html>
        "#;
        let spec = json!({
            "title": "h1",
            "missing": ".does-not-exist",
            "items": ["li.k"],
            "meta": {
                "lead": "p.lead",
                "hrefs": { "selector": "nav a", "attr": "href", "all": true }
            }
        });
        let got = extract_from_html(html, "https://diting.aginx.net/", &spec).unwrap();
        assert_eq!(
            got,
            json!({
                "title": "Hello Diting",
                "missing": null,
                "items": ["One", "Two"],
                "meta": {
                    "lead": "Fast browser.",
                    "hrefs": ["https://diting.aginx.net/a", "https://diting.aginx.net/b"]
                }
            })
        );
    }

    #[test]
    fn subcommand_registry_covers_all_oneshot_verbs() {
        for verb in [
            "html",
            "markdown",
            "md",
            "text",
            "links",
            "extract",
            "eval",
            "screenshot",
            "pdf",
            "search",
        ] {
            assert!(is_subcommand(verb), "missing verb {verb}");
        }
        assert!(!is_subcommand("serve"));
        assert!(!is_subcommand("mcp"));
        assert!(!is_subcommand("--help"));
    }

    #[test]
    fn fetch_like_help_documents_viewport_flags() {
        for verb in ["html", "markdown", "md", "text"] {
            let help = subcommand_help(verb);
            assert!(help.contains("--width"), "{verb} help missing --width");
            assert!(help.contains("--height"), "{verb} help missing --height");
        }
    }
}
