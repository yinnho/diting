//! Headless UI quality gate (`diting ui-check`).
//!
//! Loads a local HTML/CSS/JS bundle inside an isolated offline sandbox (with
//! canonical `file://` path-jail, strict V8 heap cap, and strict script/event
//! watchdogs), renders the viewport frame, optionally replays touch taps and
//! captures a PNG preview, and emits pure JSON on `stdout`. All diagnostics
//! and CLI usage text go strictly to `stderr`.

use std::path::PathBuf;

#[cfg(feature = "screenshot")]
use std::collections::HashSet;
#[cfg(feature = "screenshot")]
use std::collections::hash_map::DefaultHasher;
#[cfg(feature = "screenshot")]
use std::hash::Hasher;
#[cfg(feature = "screenshot")]
use std::path::Path;
#[cfg(feature = "screenshot")]
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};

const DEFAULT_WIDTH: u32 = 1080;
const DEFAULT_HEIGHT: u32 = 2252;
const MAX_VIEWPORT_PX: u32 = 8192;
const DEFAULT_LOAD_TIMEOUT_MS: u64 = 500;
const DEFAULT_TAP_TIMEOUT_MS: u64 = 50;
const MAX_TIMEOUT_MS: u64 = 600_000;
const DEFAULT_HEAP_CAP_MB: usize = 48;
const MAX_HEAP_CAP_MB: usize = 4096;
#[cfg(feature = "screenshot")]
const MIN_DISTINCT_COLORS: usize = 3;

const UI_CHECK_HELP: &str = "\
diting ui-check — headless UI quality gate for local HTML/CSS/JS bundles

USAGE:
    diting ui-check <path/to/index.html> [OPTIONS]

OPTIONS:
    --width <PX>              viewport width in CSS px (default: 1080, range 1..=8192)
    --height <PX>             viewport height in CSS px (default: 2252, range 1..=8192)
    --json                    emit JSON report on stdout (always enabled; accepted for CI/scripts)
    --sandbox                 enable offline sandbox + app-root path jail (default: on)
    --no-sandbox              disable offline network blocking (keeps local file path jail)
    --app-root <DIR>          path jail root directory (default: parent dir of entry file)
    --tap <X,Y>               simulate a touch tap at (x, y) (repeatable; also accepts --tap=X,Y)
    --screenshot <PNG_PATH>   write final rendered RGBA frame as PNG (also accepts --screenshot=PATH)
    --out <PNG_PATH>          alias for --screenshot; write final rendered RGBA frame as PNG
    --font-dir <DIR>          extra font fallback directory or path list (same as DITING_FONT_DIR)
    --theme <JSON>            JSON object of CSS variables to inject on :root
    --load-timeout-ms <MS>    load script watchdog limit in ms (default: 500)
    --tap-timeout-ms <MS>     per-tap JS callback watchdog limit in ms (default: 50)
    --heap-cap-mb <MB>        per-session strict V8 heap limit in MiB (default: 48)
    --help, -h                print usage to stderr and exit 0";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UiCheckOpts {
    pub entry: PathBuf,
    pub width: u32,
    pub height: u32,
    pub json: bool,
    pub sandbox: bool,
    pub app_root: Option<PathBuf>,
    pub taps: Vec<(u32, u32)>,
    pub out: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub font_dir: Option<String>,
    pub theme: Option<Map<String, Value>>,
    pub load_timeout_ms: u64,
    pub tap_timeout_ms: u64,
    pub heap_cap_mb: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ParseOutcome {
    Help,
    Run(Box<UiCheckOpts>),
}

#[cfg(feature = "screenshot")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TapResult {
    pub x: u32,
    pub y: u32,
    pub hit_selector: Option<String>,
    pub dom_mutated: bool,
    pub redraw_ms: u64,
}

#[cfg(feature = "screenshot")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct UiCheckReport {
    pub ok: bool,
    pub render_ms: u64,
    pub js_errors: Vec<String>,
    pub console_errors: Vec<String>,
    pub blank_frame: bool,
    pub distinct_colors: usize,
    pub tap_results: Vec<TapResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taps_executed: Option<usize>,
    pub png_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
}

#[cfg(not(feature = "screenshot"))]
#[derive(Debug, Serialize)]
struct MissingFeatureError {
    ok: bool,
    error: &'static str,
}

fn take_opt_value<'a>(
    args: &'a [String],
    idx: &mut usize,
    inline_val: Option<&'a str>,
    flag: &str,
) -> Result<&'a str, String> {
    let val = match inline_val {
        Some(v) => v,
        None => {
            *idx += 1;
            args.get(*idx)
                .map(String::as_str)
                .ok_or_else(|| format!("{flag} requires a value"))?
        }
    };
    if val.is_empty() {
        return Err(format!("{flag} value must not be empty"));
    }
    Ok(val)
}

fn parse_viewport_px(raw: &str, flag: &str) -> Result<u32, String> {
    let px: u32 = raw.parse().map_err(|_| {
        format!("invalid {flag} value {raw:?} (expected integer 1..={MAX_VIEWPORT_PX})")
    })?;
    if px == 0 || px > MAX_VIEWPORT_PX {
        return Err(format!(
            "{flag} value {px} out of range (expected 1..={MAX_VIEWPORT_PX})"
        ));
    }
    Ok(px)
}

fn parse_tap_coords(raw: &str) -> Result<(u32, u32), String> {
    let mut parts = raw.split(',');
    let x_str = parts
        .next()
        .ok_or_else(|| format!("invalid --tap coordinates {raw:?} (expected X,Y)"))?;
    let y_str = parts
        .next()
        .ok_or_else(|| format!("invalid --tap coordinates {raw:?} (expected X,Y)"))?;
    if parts.next().is_some() {
        return Err(format!("invalid --tap coordinates {raw:?} (expected X,Y)"));
    }
    let x: u32 = x_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid --tap x coordinate {x_str:?} in {raw:?}"))?;
    let y: u32 = y_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid --tap y coordinate {y_str:?} in {raw:?}"))?;
    Ok((x, y))
}

fn parse_timeout_ms(raw: &str, flag: &str) -> Result<u64, String> {
    let ms: u64 = raw.parse().map_err(|_| {
        format!("invalid {flag} value {raw:?} (expected integer 1..={MAX_TIMEOUT_MS})")
    })?;
    if ms == 0 || ms > MAX_TIMEOUT_MS {
        return Err(format!(
            "{flag} value {ms} out of range (expected 1..={MAX_TIMEOUT_MS})"
        ));
    }
    Ok(ms)
}

fn parse_heap_cap_mb(raw: &str) -> Result<usize, String> {
    let mb: usize = raw.parse().map_err(|_| {
        format!("invalid --heap-cap-mb value {raw:?} (expected integer 1..={MAX_HEAP_CAP_MB})")
    })?;
    if mb == 0 || mb > MAX_HEAP_CAP_MB {
        return Err(format!(
            "--heap-cap-mb value {mb} out of range (expected 1..={MAX_HEAP_CAP_MB})"
        ));
    }
    Ok(mb)
}

fn parse_theme_json(raw: &str) -> Result<Map<String, Value>, String> {
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid --theme JSON: {e}"))?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err("--theme must be a JSON object mapping variable names to values".to_string()),
    }
}

pub(crate) fn parse_args(args: &[String]) -> Result<ParseOutcome, String> {
    let mut entry: Option<PathBuf> = None;
    let mut width = DEFAULT_WIDTH;
    let mut height = DEFAULT_HEIGHT;
    let mut json = false;
    let mut sandbox = true;
    let mut app_root: Option<PathBuf> = None;
    let mut taps: Vec<(u32, u32)> = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut screenshot: Option<PathBuf> = None;
    let mut font_dir: Option<String> = None;
    let mut theme: Option<Map<String, Value>> = None;
    let mut load_timeout_ms = DEFAULT_LOAD_TIMEOUT_MS;
    let mut tap_timeout_ms = DEFAULT_TAP_TIMEOUT_MS;
    let mut heap_cap_mb = DEFAULT_HEAP_CAP_MB;
    let mut positional_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if !positional_only && arg == "--" {
            positional_only = true;
            i += 1;
            continue;
        }
        if !positional_only && (arg == "--help" || arg == "-h") {
            return Ok(ParseOutcome::Help);
        }
        if !positional_only && arg.starts_with('-') && arg != "-" {
            let (flag, inline_val) = match arg.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (arg, None),
            };
            match flag {
                "--json" if inline_val.is_none() => json = true,
                "--sandbox" if inline_val.is_none() => sandbox = true,
                "--no-sandbox" if inline_val.is_none() => sandbox = false,
                "--width" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--width")?;
                    width = parse_viewport_px(v, "--width")?;
                }
                "--height" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--height")?;
                    height = parse_viewport_px(v, "--height")?;
                }
                "--app-root" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--app-root")?;
                    app_root = Some(PathBuf::from(v));
                }
                "--tap" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--tap")?;
                    taps.push(parse_tap_coords(v)?);
                }
                "--out" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--out")?;
                    out = Some(PathBuf::from(v));
                }
                "--screenshot" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--screenshot")?;
                    screenshot = Some(PathBuf::from(v));
                }
                "--font-dir" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--font-dir")?;
                    font_dir = Some(v.to_string());
                }
                "--theme" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--theme")?;
                    theme = Some(parse_theme_json(v)?);
                }
                "--load-timeout-ms" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--load-timeout-ms")?;
                    load_timeout_ms = parse_timeout_ms(v, "--load-timeout-ms")?;
                }
                "--tap-timeout-ms" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--tap-timeout-ms")?;
                    tap_timeout_ms = parse_timeout_ms(v, "--tap-timeout-ms")?;
                }
                "--heap-cap-mb" => {
                    let v = take_opt_value(args, &mut i, inline_val, "--heap-cap-mb")?;
                    heap_cap_mb = parse_heap_cap_mb(v)?;
                }
                _ => {
                    return Err(format!(
                        "unrecognized option {arg:?} (run `diting ui-check --help`)"
                    ));
                }
            }
            i += 1;
            continue;
        }

        if entry.is_some() {
            return Err(format!(
                "unexpected extra argument {arg:?} (expected a single HTML entry path)"
            ));
        }
        entry = Some(PathBuf::from(arg));
        i += 1;
    }

    let Some(entry) = entry else {
        return Err(
            "missing required <path/to/index.html> argument (run `diting ui-check --help`)"
                .to_string(),
        );
    };

    Ok(ParseOutcome::Run(Box::new(UiCheckOpts {
        entry,
        width,
        height,
        json,
        sandbox,
        app_root,
        taps,
        out,
        screenshot,
        font_dir,
        theme,
        load_timeout_ms,
        tap_timeout_ms,
        heap_cap_mb,
    })))
}

#[cfg(feature = "screenshot")]
fn escape_js_json(json: String) -> String {
    json.replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[cfg(feature = "screenshot")]
fn build_theme_preload_script(theme: &Map<String, Value>) -> String {
    let mut vars: Vec<(String, String)> = Vec::new();
    let mut mode: Option<String> = None;
    for (k, v) in theme {
        let Some(val) = (match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }) else {
            continue;
        };
        let key = k.trim_start_matches("--");
        if key.is_empty() {
            continue;
        }
        if key == "mode" {
            mode = Some(val.clone());
        }
        vars.push((format!("--{key}"), val.clone()));
        if key.contains('_') {
            vars.push((format!("--{}", key.replace('_', "-")), val));
        }
    }
    let vars_json = escape_js_json(serde_json::to_string(&vars).unwrap_or_else(|_| "[]".into()));
    let mode_json = escape_js_json(serde_json::to_string(&mode).unwrap_or_else(|_| "null".into()));
    format!(
        "(function(){{\
            var vars={vars_json};\
            var mode={mode_json};\
            function apply(){{\
                var root=document&&document.documentElement;\
                if(!root||!root.style)return;\
                for(var i=0;i<vars.length;i++){{\
                    root.style.setProperty(vars[i][0],vars[i][1]);\
                }}\
                if(mode!==null)root.setAttribute('data-theme',mode);\
            }}\
            apply();\
            if(typeof document!=='undefined'&&document.addEventListener){{\
                document.addEventListener('DOMContentLoaded',apply,{{once:true}});\
            }}\
        }})();"
    )
}

#[cfg(feature = "screenshot")]
#[derive(Default)]
struct DiagnosticSink {
    js_errors: Vec<String>,
    console_errors: Vec<String>,
}

#[cfg(feature = "screenshot")]
impl DiagnosticSink {
    fn push_js_error(&mut self, msg: String) {
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.js_errors.iter().any(|existing| existing == trimmed) {
            self.js_errors.push(trimmed.to_string());
        }
    }

    fn push_console_error(&mut self, msg: String) {
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return;
        }
        self.console_errors.push(trimmed.to_string());
    }
}

#[cfg(feature = "screenshot")]
fn extract_runtime_exception(json_payload: &str) -> Option<(String, String, String)> {
    let val: Value = serde_json::from_str(json_payload).ok()?;
    if val.get("method").and_then(Value::as_str) != Some("Runtime.exceptionThrown") {
        return None;
    }
    let details = val.get("params")?.get("exceptionDetails")?;
    let text = details
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let desc = details
        .get("exception")
        .and_then(|e| e.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let text_core = text.strip_prefix("Uncaught ").unwrap_or(&text);
    let chosen = if !desc.is_empty() && (desc.contains('\n') || desc.len() > text_core.len()) {
        desc.clone()
    } else if !text.is_empty() {
        text.clone()
    } else if !desc.is_empty() {
        desc.clone()
    } else {
        "Uncaught exception".to_string()
    };
    Some((chosen, text, desc))
}

#[cfg(feature = "screenshot")]
fn is_exception_console_echo(msg: &str, text: &str, desc: &str) -> bool {
    let m = msg.trim();
    if m.is_empty() {
        return false;
    }
    let t = text.trim();
    let d = desc.trim();
    if (!t.is_empty() && m == t) || (!d.is_empty() && m == d) {
        return true;
    }
    let t_core = t.strip_prefix("Uncaught ").unwrap_or(t);
    let m_core = m.strip_prefix("Uncaught ").unwrap_or(m);
    if !t_core.is_empty() && m_core == t_core {
        return true;
    }
    let m_first = m_core.lines().next().unwrap_or("");
    let d_first = d
        .strip_prefix("Uncaught ")
        .unwrap_or(d)
        .lines()
        .next()
        .unwrap_or("");
    (!m_first.is_empty() && m_first == t_core) || (!d_first.is_empty() && m_first == d_first)
}

#[cfg(feature = "screenshot")]
fn absorb_console_calls(calls: Vec<(String, String, String)>, sink: &mut DiagnosticSink) {
    const CDP_EV_PREFIX: &str = "\0__diting_cdp_ev__:";
    let mut pending_exc_echo: Option<(String, String)> = None;

    for (level, msg, _url) in calls {
        if level == "debug" {
            if let Some(payload) = msg.strip_prefix(CDP_EV_PREFIX)
                && let Some((chosen, text, desc)) = extract_runtime_exception(payload)
            {
                sink.push_js_error(chosen);
                pending_exc_echo = Some((text, desc));
            }
            continue;
        }
        if msg.starts_with('\0') {
            continue;
        }
        if level != "error" {
            continue;
        }
        if msg.contains("JS_TIMEOUT") {
            sink.push_js_error(msg);
            continue;
        }
        if msg.starts_with("Uncaught (in promise)") {
            sink.push_js_error(msg);
            continue;
        }
        if let Some((exc_text, exc_desc)) = pending_exc_echo.take()
            && is_exception_console_echo(&msg, &exc_text, &exc_desc)
        {
            continue;
        }
        sink.push_console_error(msg);
    }
}

#[cfg(feature = "screenshot")]
fn drain_page_diagnostics(
    page: &mut diting::diting_browser::Page,
    heap_cap_bytes: usize,
    sink: &mut DiagnosticSink,
) {
    if let Some(err) = page.take_script_timeout_error() {
        sink.push_js_error(err);
    }
    for violation in page.take_sandbox_violations() {
        sink.push_js_error(violation);
    }
    let calls = page.take_pending_console_calls();
    absorb_console_calls(calls, sink);

    let strikes = page.heap_guard_strikes();
    let used = page.heap_used_plus_external_bytes();
    if strikes > 0 || used > heap_cap_bytes {
        sink.push_js_error(format!(
            "JS_OOM: heap limit exceeded (used={used} bytes, cap={heap_cap_bytes} bytes, strikes={strikes})"
        ));
    }
}

#[cfg(feature = "screenshot")]
async fn pump_event_loop_bounded(
    page: &mut diting::diting_browser::Page,
    budget: Duration,
    sink: &mut DiagnosticSink,
) {
    let deadline = Instant::now() + budget;
    for turn in 0..8 {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        match page.pump_due_event_loop_once(rem).await {
            Ok(did_work) => {
                if !page.has_pending_async_ops() && (!did_work || turn >= 1) {
                    break;
                }
                if page.has_pending_async_ops() {
                    let wait_rem = deadline.saturating_duration_since(Instant::now());
                    if wait_rem.is_zero() {
                        break;
                    }
                    let _ = tokio::time::timeout(
                        wait_rem.min(Duration::from_millis(50)),
                        page.wait_for_async_op_ready(),
                    )
                    .await;
                }
            }
            Err(err) => {
                sink.push_js_error(err);
                break;
            }
        }
    }
}

#[cfg(feature = "screenshot")]
async fn render_viewport_frame(
    page: &mut diting::diting_browser::Page,
    width: u32,
    height: u32,
    load_css_resources: bool,
) -> Option<diting::diting_js::ops::BandFrame> {
    if load_css_resources {
        page.load_demanded_css_background_images().await;
        page.load_demanded_css_resources().await;
    }
    page.sync_canvas_bitmaps();
    let vp = (width as f32, height as f32);
    let (frame, missing) = page.viewport_band_frame(0.0, 0.0, vp)?;
    if missing.is_empty() {
        return Some(frame);
    }
    page.fetch_band_images(missing).await;
    page.viewport_band_frame(0.0, 0.0, vp)
        .map(|(f, _)| f)
        .or(Some(frame))
}

#[cfg(feature = "screenshot")]
fn count_distinct_colors(rgba: &[u8]) -> usize {
    let mut colors = HashSet::new();
    let mut prev = u32::MAX;
    for px in rgba.as_chunks::<4>().0 {
        let rgb = (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
        if rgb != prev {
            prev = rgb;
            colors.insert(rgb);
        }
    }
    colors.len()
}

#[cfg(feature = "screenshot")]
fn hash_rgba(rgba: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(rgba);
    hasher.finish()
}

#[cfg(feature = "screenshot")]
fn write_png_file(path: &Path, frame: &diting::diting_js::ops::BandFrame) -> Result<(), String> {
    let png = diting::diting_layout::image::encode_png_rgba(
        frame.width.max(1),
        frame.height.max(1),
        &frame.rgba,
    )
    .map_err(|e| format!("failed to encode PNG: {e}"))?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }
    std::fs::write(path, png).map_err(|e| format!("failed to write {}: {e}", path.display()))
}

#[cfg(feature = "screenshot")]
fn failed_report(render_ms: u64, js_errors: Vec<String>) -> (UiCheckReport, i32) {
    (
        UiCheckReport {
            ok: false,
            render_ms,
            js_errors,
            console_errors: Vec::new(),
            blank_frame: true,
            distinct_colors: 0,
            tap_results: Vec::new(),
            taps_executed: None,
            png_path: None,
            screenshot: None,
        },
        1,
    )
}

#[cfg(feature = "screenshot")]
pub(crate) async fn run_check(opts: &UiCheckOpts) -> (UiCheckReport, i32) {
    let canon_entry = match std::fs::canonicalize(&opts.entry) {
        Ok(p) => p,
        Err(e) => {
            return failed_report(
                0,
                vec![format!("entry '{}' not found: {e}", opts.entry.display())],
            );
        }
    };
    if !canon_entry.is_file() {
        return failed_report(
            0,
            vec![format!("entry '{}' is not a file", canon_entry.display())],
        );
    }

    let raw_root = opts.app_root.clone().unwrap_or_else(|| {
        canon_entry
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    });
    let canon_root = match std::fs::canonicalize(&raw_root) {
        Ok(p) if p.is_dir() => p,
        Ok(p) => {
            return failed_report(
                0,
                vec![format!(
                    "sandbox: app_root '{}' is not a directory",
                    p.display()
                )],
            );
        }
        Err(e) => {
            return failed_report(
                0,
                vec![format!(
                    "sandbox: invalid app_root '{}': {e}",
                    raw_root.display()
                )],
            );
        }
    };
    if !canon_entry.starts_with(&canon_root) {
        return failed_report(0, vec!["sandbox: entry escapes app_root".to_string()]);
    }

    if let Some(ref dir) = opts.font_dir {
        diting::diting_fonts::set_font_dir(Some(dir.as_str()));
    }

    let browser = match crate::browser::Browser::builder().build() {
        Ok(b) => b,
        Err(e) => return failed_report(0, vec![format!("browser init failed: {e}")]),
    };
    let mut page = match browser.new_page().await {
        Ok(p) => p,
        Err(e) => return failed_report(0, vec![format!("page init failed: {e}")]),
    };

    page.inner
        .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
    page.inner
        .set_viewport_override(opts.width as f32, opts.height as f32, true, None);
    page.inner.set_raf_frame_ms(Some(16));

    let heap_cap_bytes = opts.heap_cap_mb.saturating_mul(1024 * 1024);
    if opts.sandbox {
        if let Err(e) = page.inner.enable_offline_sandbox(
            canon_root.clone(),
            heap_cap_bytes,
            opts.load_timeout_ms,
            opts.tap_timeout_ms,
        ) {
            return failed_report(0, vec![e]);
        }
    } else {
        if let Err(e) = page
            .inner
            .http_client
            .set_file_jail_root(canon_root.clone())
        {
            return failed_report(0, vec![e.to_string()]);
        }
        page.inner.http_client.set_offline(false);
        page.inner.set_script_timeout_ms(Some(opts.load_timeout_ms));
        page.inner.set_strict_script_timeout(true);
        page.inner
            .set_strict_pump_task_watchdog_ms(Some(opts.tap_timeout_ms));
        page.inner.set_strict_heap_cap_bytes(Some(heap_cap_bytes));
    }

    if let Some(ref theme) = opts.theme {
        page.inner
            .add_preload_script(build_theme_preload_script(theme));
    }

    let entry_url = match url::Url::from_file_path(&canon_entry) {
        Ok(u) => u.to_string(),
        Err(()) => {
            return failed_report(
                0,
                vec![format!(
                    "cannot convert entry path '{}' to file:// URL",
                    canon_entry.display()
                )],
            );
        }
    };

    let mut sink = DiagnosticSink::default();
    let t_load = Instant::now();
    if let Err(e) = page.goto(&entry_url).await {
        sink.push_js_error(e.to_string());
        drain_page_diagnostics(&mut page.inner, heap_cap_bytes, &mut sink);
        return (
            UiCheckReport {
                ok: false,
                render_ms: t_load.elapsed().as_millis() as u64,
                js_errors: sink.js_errors,
                console_errors: sink.console_errors,
                blank_frame: true,
                distinct_colors: 0,
                tap_results: Vec::new(),
                taps_executed: (!opts.taps.is_empty()).then_some(0),
                png_path: None,
                screenshot: None,
            },
            1,
        );
    }

    let load_timed_out = if let Some(err) = page.inner.take_script_timeout_error() {
        sink.push_js_error(err);
        true
    } else {
        false
    };
    if !load_timed_out {
        pump_event_loop_bounded(
            &mut page.inner,
            Duration::from_millis(opts.load_timeout_ms),
            &mut sink,
        )
        .await;
    }
    drain_page_diagnostics(&mut page.inner, heap_cap_bytes, &mut sink);

    let can_demand_css = !load_timed_out && page.inner.heap_guard_strikes() == 0;
    let mut last_frame =
        render_viewport_frame(&mut page.inner, opts.width, opts.height, can_demand_css).await;
    let render_ms = t_load.elapsed().as_millis() as u64;
    drain_page_diagnostics(&mut page.inner, heap_cap_bytes, &mut sink);

    let mut distinct_colors = last_frame
        .as_ref()
        .map_or(0, |f| count_distinct_colors(&f.rgba));
    let mut blank_frame = distinct_colors < MIN_DISTINCT_COLORS;

    let tap_timeout = Duration::from_millis(opts.tap_timeout_ms);
    let mut tap_results = Vec::with_capacity(opts.taps.len());
    for &(x, y) in &opts.taps {
        let before_epoch = page.inner.dom_epoch();
        let before_rev = page.inner.layout_rev();
        let before_scroll = page.inner.scroll_gen();
        let before_offset = page.inner.scroll_offset();
        let before_hash = last_frame.as_ref().map(|f| hash_rgba(&f.rgba)).unwrap_or(0);

        let t_tap = Instant::now();
        let hit_selector =
            match page
                .inner
                .hit_test_selector(f64::from(x), f64::from(y), tap_timeout)
            {
                Ok(sel) => sel,
                Err(e) => {
                    sink.push_js_error(format_tap_error(x, y, &e));
                    None
                }
            };

        let pt = diting::diting_js::NativeTouchPoint {
            id: 0,
            x: f64::from(x),
            y: f64::from(y),
            radius_x: 12.0,
            radius_y: 12.0,
            rotation_angle: 0.0,
            force: 1.0,
        };
        let start = diting::diting_js::NativeInputOp::Touch {
            kind: diting::diting_js::NativeTouchKind::Start,
            points: vec![pt],
        };
        let start_ok = match page.inner.dispatch_native_input(&start, tap_timeout) {
            Ok(_) => true,
            Err(e) => {
                sink.push_js_error(format_tap_error(x, y, &e));
                false
            }
        };
        if start_ok {
            let end = diting::diting_js::NativeInputOp::Touch {
                kind: diting::diting_js::NativeTouchKind::End,
                points: vec![diting::diting_js::NativeTouchPoint { force: 0.0, ..pt }],
            };
            if let Err(e) = page.inner.dispatch_native_input(&end, tap_timeout) {
                sink.push_js_error(format_tap_error(x, y, &e));
            }
        }

        pump_event_loop_bounded(&mut page.inner, tap_timeout, &mut sink).await;
        drain_page_diagnostics(&mut page.inner, heap_cap_bytes, &mut sink);

        if let Some(frame) =
            render_viewport_frame(&mut page.inner, opts.width, opts.height, false).await
        {
            distinct_colors = count_distinct_colors(&frame.rgba);
            blank_frame = distinct_colors < MIN_DISTINCT_COLORS;
            last_frame = Some(frame);
        }
        drain_page_diagnostics(&mut page.inner, heap_cap_bytes, &mut sink);

        let redraw_ms = t_tap.elapsed().as_millis() as u64;
        let after_hash = last_frame.as_ref().map(|f| hash_rgba(&f.rgba)).unwrap_or(0);
        let dom_mutated = page.inner.dom_epoch() != before_epoch
            || page.inner.layout_rev() != before_rev
            || page.inner.scroll_gen() != before_scroll
            || page.inner.scroll_offset() != before_offset
            || after_hash != before_hash;

        tap_results.push(TapResult {
            x,
            y,
            hit_selector,
            dom_mutated,
            redraw_ms,
        });
    }

    let mut png_path = None;
    let mut screenshot = None;
    if opts.out.is_some() || opts.screenshot.is_some() {
        match last_frame.as_ref() {
            Some(frame) => {
                if let Some(out_path) = opts.out.as_deref() {
                    match write_png_file(out_path, frame) {
                        Ok(()) => png_path = Some(out_path.display().to_string()),
                        Err(e) => sink.push_js_error(e),
                    }
                }
                if let Some(shot_path) = opts.screenshot.as_deref() {
                    if opts.out.as_deref() == Some(shot_path) {
                        if png_path.is_some() {
                            screenshot = Some(shot_path.display().to_string());
                        }
                    } else {
                        match write_png_file(shot_path, frame) {
                            Ok(()) => {
                                let display = shot_path.display().to_string();
                                if opts.out.is_none() {
                                    png_path = Some(display.clone());
                                }
                                screenshot = Some(display);
                            }
                            Err(e) => sink.push_js_error(e),
                        }
                    }
                }
            }
            None => {
                let target = opts
                    .screenshot
                    .as_deref()
                    .or(opts.out.as_deref())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                sink.push_js_error(format!(
                    "failed to write {target}: no rendered viewport frame available"
                ));
            }
        }
    }

    let ok = sink.js_errors.is_empty()
        && !blank_frame
        && tap_results.iter().all(|t| t.hit_selector.is_some());
    let exit_code = if ok { 0 } else { 1 };
    let taps_executed = (!opts.taps.is_empty()).then_some(tap_results.len());
    let report = UiCheckReport {
        ok,
        render_ms,
        js_errors: sink.js_errors,
        console_errors: sink.console_errors,
        blank_frame,
        distinct_colors,
        tap_results,
        taps_executed,
        png_path,
        screenshot,
    };
    (report, exit_code)
}

#[cfg(feature = "screenshot")]
fn format_tap_error(x: u32, y: u32, err: &str) -> String {
    if err.contains("JS_TIMEOUT") {
        err.to_string()
    } else if err.to_ascii_lowercase().contains("timed out") {
        format!("JS_TIMEOUT: tap ({x},{y}) {err}")
    } else {
        format!("tap ({x},{y}): {err}")
    }
}

/// Entrypoint for `diting ui-check ...`. Writes pure JSON to `stdout` and
/// returns the process exit code (`0` pass, `1` check failure, `2` usage error).
pub async fn run(args: &[String]) -> i32 {
    let opts = match parse_args(args) {
        Ok(ParseOutcome::Help) => {
            eprintln!("{UI_CHECK_HELP}");
            return 0;
        }
        Ok(ParseOutcome::Run(o)) => o,
        Err(e) => {
            eprintln!("diting ui-check: {e}");
            return 2;
        }
    };

    #[cfg(feature = "screenshot")]
    {
        // Output is always pure JSON on stdout; `--json` is accepted explicitly
        // for CI/host script compatibility.
        let _ = opts.json;
        let (report, exit_code) = run_check(&opts).await;
        match serde_json::to_string(&report) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("diting ui-check: failed to serialize report: {e}");
                return 1;
            }
        }
        exit_code
    }

    #[cfg(not(feature = "screenshot"))]
    {
        let _ = opts;
        let payload = MissingFeatureError {
            ok: false,
            error: "ui-check requires screenshot feature",
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            println!("{json}");
        }
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parse_args_handles_flags_repeatable_taps_and_rejects_bad_input() {
        let ParseOutcome::Run(defaults) = parse_args(&s(&["app/index.html"])).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(defaults.entry, PathBuf::from("app/index.html"));
        assert_eq!(defaults.width, 1080);
        assert_eq!(defaults.height, 2252);
        assert!(!defaults.json);
        assert!(defaults.sandbox);
        assert_eq!(defaults.app_root, None);
        assert!(defaults.taps.is_empty());
        assert_eq!(defaults.out, None);
        assert_eq!(defaults.screenshot, None);
        assert_eq!(defaults.font_dir, None);
        assert_eq!(defaults.theme, None);
        assert_eq!(defaults.load_timeout_ms, 500);
        assert_eq!(defaults.tap_timeout_ms, 50);
        assert_eq!(defaults.heap_cap_mb, 48);

        let ParseOutcome::Run(full) = parse_args(&s(&[
            "ui/index.html",
            "--width=400",
            "--height",
            "800",
            "--no-sandbox",
            "--app-root=/tmp/app",
            "--tap",
            "100,200",
            "--tap=540,720",
            "--out=/tmp/preview.png",
            "--font-dir",
            "/usr/share/fonts",
            "--theme={\"bg\":\"#0a0d0c\",\"accent\":\"#38bdf8\",\"mode\":\"dark\"}",
            "--load-timeout-ms=350",
            "--tap-timeout-ms",
            "40",
            "--heap-cap-mb=64",
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(full.entry, PathBuf::from("ui/index.html"));
        assert_eq!(full.width, 400);
        assert_eq!(full.height, 800);
        assert!(!full.sandbox);
        assert_eq!(full.app_root, Some(PathBuf::from("/tmp/app")));
        assert_eq!(full.taps, vec![(100, 200), (540, 720)]);
        assert_eq!(full.out, Some(PathBuf::from("/tmp/preview.png")));
        assert_eq!(full.font_dir.as_deref(), Some("/usr/share/fonts"));
        assert_eq!(
            full.theme.as_ref().and_then(|m| m.get("accent")),
            Some(&Value::String("#38bdf8".to_string()))
        );
        assert_eq!(full.load_timeout_ms, 350);
        assert_eq!(full.tap_timeout_ms, 40);
        assert_eq!(full.heap_cap_mb, 64);

        assert_eq!(parse_args(&s(&["--help"])).unwrap(), ParseOutcome::Help);
        assert_eq!(parse_args(&s(&["-h"])).unwrap(), ParseOutcome::Help);
        assert_eq!(run(&s(&["--help"])).await, 0);

        let invalid_cases: &[&[&str]] = &[
            &[],
            &["--width", "800"],
            &["a.html", "b.html"],
            &["a.html", "--width", "0"],
            &["a.html", "--width=8193"],
            &["a.html", "--height", "abc"],
            &["a.html", "--tap", "540"],
            &["a.html", "--tap=540,720,1"],
            &["a.html", "--tap=-1,10"],
            &["a.html", "--tap=x,10"],
            &["a.html", "--theme", "{broken"],
            &["a.html", "--theme=[1,2,3]"],
            &["a.html", "--load-timeout-ms", "0"],
            &["a.html", "--tap-timeout-ms=0"],
            &["a.html", "--heap-cap-mb", "0"],
            &["a.html", "--unknown"],
            &["a.html", "--sandbox=true"],
            &["a.html", "--width"],
        ];
        for case in invalid_cases {
            assert!(
                parse_args(&s(case)).is_err(),
                "expected parse error for {case:?}"
            );
            assert_eq!(run(&s(case)).await, 2, "expected exit code 2 for {case:?}");
        }
    }

    #[cfg(feature = "screenshot")]
    fn base_opts(entry: PathBuf) -> UiCheckOpts {
        UiCheckOpts {
            entry,
            width: 320,
            height: 480,
            json: false,
            sandbox: true,
            app_root: None,
            taps: Vec::new(),
            out: None,
            screenshot: None,
            font_dir: None,
            theme: None,
            load_timeout_ms: 500,
            tap_timeout_ms: 50,
            heap_cap_mb: 48,
        }
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_passes_interactive_page_with_tap_mutation_and_png_output() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("index.html");
        let out_png = dir.path().join("out").join("preview.png");
        std::fs::write(
            &entry,
            r#"<!doctype html>
<html>
<head>
<style>
  html, body {
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    background: var(--bg, #111111);
    color: #f8fafc;
    font-family: sans-serif;
  }
  .banner {
    height: 56px;
    background: var(--panel-bg, #1e293b);
    padding: 12px;
    box-sizing: border-box;
  }
  .cell {
    position: fixed;
    left: 40px;
    top: 90px;
    width: 140px;
    height: 80px;
    border: 2px solid #f59e0b;
    background: var(--accent, #38bdf8);
    color: #020617;
    font-size: 20px;
  }
  .badge {
    position: fixed;
    left: 40px;
    top: 200px;
    width: 180px;
    height: 48px;
    background: #10b981;
  }
</style>
</head>
<body>
  <div class="banner">Interactive Demo</div>
  <button class="cell" data-idx="40">Tap Me</button>
  <div class="badge" id="status">idle</div>
  <script>
    const btn = document.querySelector('.cell');
    const st = document.getElementById('status');
    btn.addEventListener('click', () => {
      btn.style.background = '#ef4444';
      btn.textContent = 'Clicked';
      st.textContent = 'mode:' + document.documentElement.getAttribute('data-theme');
      const dot = document.createElement('div');
      dot.style.cssText = 'position:fixed;left:40px;top:270px;width:60px;height:60px;background:#a855f7';
      document.body.appendChild(dot);
    });
  </script>
</body>
</html>"#,
        )
        .unwrap();

        let mut opts = base_opts(entry);
        opts.taps = vec![(100, 130)];
        opts.out = Some(out_png.clone());
        opts.theme = Some(
            parse_theme_json(
                r##"{"bg":"#0a0d0c","accent":"#38bdf8","panel_bg":"#1e293b","mode":"dark"}"##,
            )
            .unwrap(),
        );

        let (report, code) = run_check(&opts).await;
        assert_eq!(code, 0, "report={report:?}");
        assert!(report.ok, "report={report:?}");
        assert!(
            report.js_errors.is_empty(),
            "js_errors={:?}",
            report.js_errors
        );
        assert!(
            report.console_errors.is_empty(),
            "console_errors={:?}",
            report.console_errors
        );
        assert!(
            !report.blank_frame,
            "distinct_colors={}",
            report.distinct_colors
        );
        assert!(
            report.distinct_colors >= 3,
            "distinct_colors={}",
            report.distinct_colors
        );
        assert_eq!(report.tap_results.len(), 1);
        assert_eq!(report.tap_results[0].x, 100);
        assert_eq!(report.tap_results[0].y, 130);
        assert_eq!(
            report.tap_results[0].hit_selector.as_deref(),
            Some(".cell[data-idx='40']")
        );
        assert!(report.tap_results[0].dom_mutated);
        assert_eq!(
            report.png_path.as_deref(),
            Some(out_png.to_string_lossy().as_ref())
        );

        let png_bytes = std::fs::read(&out_png).expect("PNG file must exist");
        assert!(
            png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "invalid PNG header"
        );
        assert!(png_bytes.len() > 100);

        let serialized: Value = serde_json::to_value(&report).unwrap();
        assert_eq!(serialized["ok"], Value::Bool(true));
        assert!(serialized["render_ms"].is_u64());
        assert_eq!(
            serialized["tap_results"][0]["dom_mutated"],
            Value::Bool(true)
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_fails_on_uncaught_js_error_and_syntax_error() {
        let dir = tempfile::tempdir().unwrap();

        let runtime_html = dir.path().join("runtime_err.html");
        std::fs::write(
            &runtime_html,
            r#"<!doctype html>
<html><body style="margin:0;background:#111827">
  <div style="width:120px;height:60px;background:#ef4444"></div>
  <div style="width:120px;height:60px;background:#22c55e"></div>
  <script>
    console.error('explicit-console-err');
    throw new Error('boom-runtime');
  </script>
</body></html>"#,
        )
        .unwrap();
        let (report, code) = run_check(&base_opts(runtime_html)).await;
        assert_eq!(code, 1, "report={report:?}");
        assert!(!report.ok);
        assert!(
            report.js_errors.iter().any(|e| e.contains("boom-runtime")),
            "js_errors={:?}",
            report.js_errors
        );
        assert!(
            report
                .console_errors
                .iter()
                .any(|e| e.contains("explicit-console-err")),
            "console_errors={:?}",
            report.console_errors
        );
        assert!(
            !report
                .console_errors
                .iter()
                .any(|e| e.contains("boom-runtime")),
            "uncaught exception must not double-count in console_errors: {:?}",
            report.console_errors
        );

        let syntax_html = dir.path().join("syntax_err.html");
        std::fs::write(
            &syntax_html,
            r#"<!doctype html>
<html><body style="margin:0;background:#111827">
  <div style="width:120px;height:60px;background:#ef4444"></div>
  <div style="width:120px;height:60px;background:#22c55e"></div>
  <script>const broken = (;</script>
</body></html>"#,
        )
        .unwrap();
        let (syn_report, syn_code) = run_check(&base_opts(syntax_html)).await;
        assert_eq!(syn_code, 1, "report={syn_report:?}");
        assert!(!syn_report.ok);
        assert!(
            syn_report
                .js_errors
                .iter()
                .any(|e| e.contains("SyntaxError")),
            "expected SyntaxError in js_errors, got {:?}",
            syn_report.js_errors
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_fails_fast_with_js_timeout_on_infinite_loop() {
        let dir = tempfile::tempdir().unwrap();
        let spin_html = dir.path().join("spin.html");
        std::fs::write(
            &spin_html,
            r#"<!doctype html>
<html><body style="margin:0;background:#111827">
  <div style="width:120px;height:60px;background:#ef4444"></div>
  <div style="width:120px;height:60px;background:#22c55e"></div>
  <script>while(true){}</script>
</body></html>"#,
        )
        .unwrap();
        let mut opts = base_opts(spin_html);
        opts.load_timeout_ms = 150;

        let t0 = Instant::now();
        let (report, code) = run_check(&opts).await;
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "infinite loop must abort fast, took {:?}",
            t0.elapsed()
        );
        assert_eq!(code, 1, "report={report:?}");
        assert!(!report.ok);
        assert!(
            report.js_errors.iter().any(|e| e.contains("JS_TIMEOUT")),
            "expected JS_TIMEOUT in js_errors, got {:?}",
            report.js_errors
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_fails_on_sandbox_outbound_fetch_and_path_escape() {
        let dir = tempfile::tempdir().unwrap();
        let app_root = dir.path().join("app");
        std::fs::create_dir_all(&app_root).unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "secret-data").unwrap();

        let outbound_html = app_root.join("outbound.html");
        std::fs::write(
            &outbound_html,
            r#"<!doctype html>
<html><body style="margin:0;background:#111827">
  <div style="width:120px;height:60px;background:#ef4444"></div>
  <div style="width:120px;height:60px;background:#22c55e"></div>
  <script>fetch('https://example.com/').catch(() => {});</script>
</body></html>"#,
        )
        .unwrap();
        let (net_report, net_code) = run_check(&base_opts(outbound_html)).await;
        assert_eq!(net_code, 1, "report={net_report:?}");
        assert!(!net_report.ok);
        assert!(
            !net_report.js_errors.is_empty(),
            "outbound fetch must fail sandbox check: {net_report:?}"
        );

        let escape_html = app_root.join("escape.html");
        std::fs::write(
            &escape_html,
            r#"<!doctype html>
<html><body style="margin:0;background:#111827">
  <div style="width:120px;height:60px;background:#ef4444"></div>
  <div style="width:120px;height:60px;background:#22c55e"></div>
  <script>fetch('../secret.txt').catch(() => {});</script>
</body></html>"#,
        )
        .unwrap();
        let (esc_report, esc_code) = run_check(&base_opts(escape_html)).await;
        assert_eq!(esc_code, 1, "report={esc_report:?}");
        assert!(!esc_report.ok);
        assert!(
            !esc_report.js_errors.is_empty(),
            "relative file:// path escape must fail sandbox check: {esc_report:?}"
        );

        let outside_html = dir.path().join("outside.html");
        std::fs::write(&outside_html, "<!doctype html><html><body>hi</body></html>").unwrap();
        let mut outside_opts = base_opts(outside_html);
        outside_opts.app_root = Some(app_root);
        let (root_report, root_code) = run_check(&outside_opts).await;
        assert_eq!(root_code, 1, "report={root_report:?}");
        assert!(!root_report.ok);
        assert!(
            root_report
                .js_errors
                .iter()
                .any(|e| e.contains("sandbox: entry escapes app_root")),
            "expected entry escape error, got {:?}",
            root_report.js_errors
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_fails_on_solid_blank_frame() {
        let dir = tempfile::tempdir().unwrap();
        let blank_html = dir.path().join("blank.html");
        std::fs::write(
            &blank_html,
            r#"<!doctype html>
<html><body style="margin:0;width:100vw;height:100vh;background:#000000"></body></html>"#,
        )
        .unwrap();
        let mut opts = base_opts(blank_html);
        opts.width = 200;
        opts.height = 200;

        let (report, code) = run_check(&opts).await;
        assert_eq!(code, 1, "report={report:?}");
        assert!(!report.ok);
        assert!(report.blank_frame, "report={report:?}");
        assert!(
            report.distinct_colors < MIN_DISTINCT_COLORS,
            "distinct_colors={}",
            report.distinct_colors
        );
        assert!(
            report.js_errors.is_empty(),
            "js_errors={:?}",
            report.js_errors
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn parse_args_supports_json_screenshot_tap_and_help_docs() {
        assert!(UI_CHECK_HELP.contains("--json"));
        assert!(UI_CHECK_HELP.contains("--tap"));
        assert!(UI_CHECK_HELP.contains("--screenshot"));

        let ParseOutcome::Run(opts) = parse_args(&s(&[
            "--json",
            "app/index.html",
            "--tap",
            "540,1200",
            "--tap=300,800",
            "--tap",
            " 0 , 0 ",
            "--screenshot",
            "/tmp/shot.png",
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(opts.entry, PathBuf::from("app/index.html"));
        assert!(opts.json);
        assert_eq!(opts.taps, vec![(540, 1200), (300, 800), (0, 0)]);
        assert_eq!(opts.screenshot, Some(PathBuf::from("/tmp/shot.png")));
        assert_eq!(opts.out, None);

        let ParseOutcome::Run(inline) = parse_args(&s(&[
            "app/index.html",
            "--json",
            "--screenshot=/tmp/inline.png",
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        assert!(inline.json);
        assert_eq!(inline.screenshot, Some(PathBuf::from("/tmp/inline.png")));

        let invalid_cases: &[&[&str]] = &[
            &["a.html", "--json=true"],
            &["a.html", "--screenshot"],
            &["a.html", "--screenshot="],
            &["a.html", "--tap"],
            &["a.html", "--tap="],
            &["a.html", "--tap", "10,-5"],
            &["a.html", "--tap=NaN,10"],
            &["a.html", "--tap=inf,10"],
            &["a.html", "--tap=10,Infinity"],
            &["a.html", "--tap=1.5,2"],
            &["a.html", "--tap=,10"],
            &["a.html", "--tap=10,"],
        ];
        for case in invalid_cases {
            assert!(
                parse_args(&s(case)).is_err(),
                "expected parse error for {case:?}"
            );
            assert_eq!(run(&s(case)).await, 2, "expected exit code 2 for {case:?}");
        }
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_e2e_json_tap_and_screenshot_mutates_dom_and_writes_png() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("index.html");
        let before_png = dir.path().join("nested").join("before.png");
        let after_png = dir.path().join("nested").join("after.png");
        std::fs::write(
            &entry,
            r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #0f172a; }
  #btn {
    position: fixed;
    left: 20px;
    top: 20px;
    width: 100px;
    height: 80px;
    border: 0;
    background: #2563eb;
    color: #ffffff;
  }
  #btn2 {
    position: fixed;
    left: 140px;
    top: 20px;
    width: 80px;
    height: 80px;
    border: 0;
    background: #10b981;
    color: #020617;
  }
</style>
</head>
<body>
  <button id="btn">Go</button>
  <button id="btn2">Two</button>
  <script>
    const btn = document.getElementById('btn');
    const btn2 = document.getElementById('btn2');
    btn.addEventListener('click', () => {
      btn.style.background = '#ef4444';
      const swatch = document.createElement('div');
      swatch.id = 'sw1';
      swatch.style.cssText = 'position:fixed;left:20px;top:120px;width:80px;height:80px;background:#eab308';
      document.body.appendChild(swatch);
    });
    btn2.addEventListener('click', () => {
      btn2.style.background = '#a855f7';
    });
  </script>
</body>
</html>"#,
        )
        .unwrap();

        let entry_s = entry.to_string_lossy().to_string();
        let before_s = before_png.to_string_lossy().to_string();
        let after_s = after_png.to_string_lossy().to_string();

        // Baseline run without --tap: `taps_executed` is omitted, `screenshot` is present.
        let ParseOutcome::Run(base_cli) = parse_args(&s(&[
            &entry_s,
            "--width",
            "240",
            "--height",
            "240",
            "--json",
            "--screenshot",
            &before_s,
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        let (base_report, base_code) = run_check(&base_cli).await;
        assert_eq!(base_code, 0, "base_report={base_report:?}");
        assert!(base_report.ok);
        assert_eq!(base_report.taps_executed, None);
        assert_eq!(base_report.screenshot.as_deref(), Some(before_s.as_str()));
        assert_eq!(base_report.png_path.as_deref(), Some(before_s.as_str()));
        let base_json: Value = serde_json::to_value(&base_report).unwrap();
        assert!(base_json.get("taps_executed").is_none());
        assert_eq!(base_json["screenshot"], Value::String(before_s.clone()));
        let before_bytes = std::fs::read(&before_png).expect("before PNG must exist");
        assert!(before_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Interactive run with --json --tap 60,60 --screenshot <after.png>.
        let ParseOutcome::Run(tap_cli) = parse_args(&s(&[
            &entry_s,
            "--width=240",
            "--height=240",
            "--json",
            "--tap",
            "60,60",
            "--screenshot",
            &after_s,
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        assert!(tap_cli.json);
        let (report, code) = run_check(&tap_cli).await;
        assert_eq!(code, 0, "report={report:?}");
        assert!(report.ok, "report={report:?}");
        assert!(report.js_errors.is_empty());
        assert!(report.console_errors.is_empty());
        assert!(!report.blank_frame);
        assert_eq!(report.taps_executed, Some(1));
        assert_eq!(report.tap_results.len(), 1);
        assert_eq!(report.tap_results[0].x, 60);
        assert_eq!(report.tap_results[0].y, 60);
        assert!(report.tap_results[0].hit_selector.is_some());
        assert!(report.tap_results[0].dom_mutated);
        assert_eq!(report.screenshot.as_deref(), Some(after_s.as_str()));
        assert_eq!(report.png_path.as_deref(), Some(after_s.as_str()));

        let after_bytes = std::fs::read(&after_png).expect("after PNG must exist");
        assert!(after_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(after_bytes.len() > 100);
        assert_ne!(
            before_bytes, after_bytes,
            "tap mutation must visibly change rendered PNG"
        );

        let json: Value = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ok"], Value::Bool(true));
        assert_eq!(json["taps_executed"], Value::from(1));
        assert_eq!(json["screenshot"], Value::String(after_s));
        assert_eq!(json["tap_results"][0]["dom_mutated"], Value::Bool(true));

        // Multi-tap sequence executes each tap in order and reports taps_executed = 2.
        let ParseOutcome::Run(multi_cli) = parse_args(&s(&[
            &entry_s,
            "--width",
            "240",
            "--height",
            "240",
            "--json",
            "--tap",
            "60,60",
            "--tap=180,60",
        ]))
        .unwrap() else {
            panic!("expected Run");
        };
        let (multi_report, multi_code) = run_check(&multi_cli).await;
        assert_eq!(multi_code, 0, "multi_report={multi_report:?}");
        assert_eq!(multi_report.taps_executed, Some(2));
        assert_eq!(multi_report.tap_results.len(), 2);
        assert!(multi_report.tap_results[0].dom_mutated);
        assert!(multi_report.tap_results[1].dom_mutated);
        let multi_json: Value = serde_json::to_value(&multi_report).unwrap();
        assert!(multi_json.get("screenshot").is_none());
        assert_eq!(multi_json["taps_executed"], Value::from(2));
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn ui_check_reports_tap_js_errors_and_screenshot_write_failures() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("err_tap.html");
        std::fs::write(
            &entry,
            r#"<!doctype html>
<html>
<body style="margin:0;background:#111827">
  <button id="boom" style="position:fixed;left:20px;top:20px;width:100px;height:80px;background:#ef4444">Err</button>
  <div style="position:fixed;left:20px;top:120px;width:100px;height:40px;background:#22c55e"></div>
  <script>
    document.getElementById('boom').addEventListener('click', () => {
      console.error('tap-console-fail');
      throw new Error('tap-boom');
    });
  </script>
</body>
</html>"#,
        )
        .unwrap();

        let mut opts = base_opts(entry);
        opts.width = 240;
        opts.height = 240;
        opts.taps = vec![(60, 60)];
        // Pointing --screenshot at an existing directory must produce a clear write error.
        opts.screenshot = Some(dir.path().to_path_buf());

        let (report, code) = run_check(&opts).await;
        assert_eq!(code, 1, "report={report:?}");
        assert!(!report.ok);
        assert_eq!(report.taps_executed, Some(1));
        assert_eq!(report.screenshot, None);
        assert!(
            report.js_errors.iter().any(|e| e.contains("tap-boom")),
            "expected tap JS exception in js_errors, got {:?}",
            report.js_errors
        );
        assert!(
            report
                .console_errors
                .iter()
                .any(|e| e.contains("tap-console-fail")),
            "expected console error from tap, got {:?}",
            report.console_errors
        );
        assert!(
            report
                .js_errors
                .iter()
                .any(|e| e.contains("failed to write")),
            "expected clear PNG write error in js_errors, got {:?}",
            report.js_errors
        );
    }
}
