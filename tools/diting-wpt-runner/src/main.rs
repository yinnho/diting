use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::net::TcpListener as StdTcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use diting_wpt_runner::{
    WPT_REPORT_COMPLETE_EXPRESSION, WptActualStatus, WptCasePlan, WptCasePlanAction,
    WptCaseRequest, WptCaseRun, WptFixtureServer, WptManifestAction, WptPageReport,
    WptReportRunInfo, WptRunCategory, WptSuiteReport, WptWaitUntil,
    bridge::{
        WPT_BRIDGE_BINDING_NAME, cdp_cookie_to_webdriver, extract_attached_popup_target_session,
        extract_bridge_binding_payload,
    },
    build_wptreport, case_request, collect_wpt_report_snapshot_expression,
    completed_case_plan_from_report, decode_page_report_value, host_wpt_os,
    load_all_case_plans_including_excluded, load_selected_case_plans, prepare_case_plan,
    upstream::{
        UpstreamDiscoveryOptions, UpstreamServerHandle, discover_upstream_wpt_cases_with_stats,
    },
    upstream_filter::UpstreamDiscoveryStats,
    write_wptreport,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Clone, Debug)]
struct CliArgs {
    binary: PathBuf,
    out_dir: PathBuf,
    jobs: usize,
    include_excluded: bool,
    recycle_every: usize,
    hard_timeout_cap_ms: u64,
    upstream_wpt_dir: Option<PathBuf>,
    upstream_suites: Vec<String>,
    upstream_filter: Option<String>,
    max_per_suite: Option<usize>,
    include_tentative: bool,
    native_server: bool,
    wptreport_path: Option<PathBuf>,
}

fn parse_args() -> Result<CliArgs> {
    let mut binary = std::env::var("DITING_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/diting_target/release/diting"));
    let mut out_dir = PathBuf::from("/tmp/wpt_baseline_diting");
    let mut jobs: usize = 12;
    let mut include_excluded = false;
    let mut recycle_every: usize = 100;
    let mut hard_timeout_cap_ms: u64 = 15_000;
    let mut upstream_wpt_dir = std::env::var("DITING_UPSTREAM_WPT_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let mut upstream_suites: Vec<String> = Vec::new();
    let mut upstream_filter: Option<String> = None;
    let mut max_per_suite: Option<usize> = None;
    let mut include_tentative = false;
    let mut native_server = false;
    let mut wptreport_path: Option<PathBuf> = None;

    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--binary" => {
                binary = PathBuf::from(it.next().ok_or_else(|| anyhow!("--binary needs path"))?);
            }
            "--out" => {
                out_dir = PathBuf::from(it.next().ok_or_else(|| anyhow!("--out needs path"))?);
            }
            "--jobs" => {
                jobs = it
                    .next()
                    .ok_or_else(|| anyhow!("--jobs needs integer"))?
                    .parse()?;
            }
            "--suite" => {
                let v = it.next().ok_or_else(|| anyhow!("--suite needs value"))?;
                // SAFETY: set once during single-threaded CLI startup before tokio tasks spawn.
                unsafe { std::env::set_var("MOLI_WPT_COMPAT", v) };
            }
            "--tag" => {
                let v = it.next().ok_or_else(|| anyhow!("--tag needs value"))?;
                unsafe { std::env::set_var("MOLI_WPT_TAG", v) };
            }
            "--case" => {
                let v = it.next().ok_or_else(|| anyhow!("--case needs value"))?;
                upstream_filter = Some(v.clone());
                unsafe { std::env::set_var("MOLI_WPT_CASE", v) };
            }
            "--fixtures-dir" => {
                let v = it
                    .next()
                    .ok_or_else(|| anyhow!("--fixtures-dir needs path"))?;
                unsafe { std::env::set_var("DITING_WPT_FIXTURES_DIR", v) };
            }
            "--upstream-wpt" => {
                upstream_wpt_dir =
                    Some(PathBuf::from(it.next().ok_or_else(|| {
                        anyhow!("--upstream-wpt needs directory path")
                    })?));
            }
            "--upstream-suites" => {
                let raw = it
                    .next()
                    .ok_or_else(|| anyhow!("--upstream-suites needs comma-separated list"))?;
                upstream_suites = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "--filter" => {
                upstream_filter = Some(
                    it.next()
                        .ok_or_else(|| anyhow!("--filter needs substring"))?,
                );
            }
            "--max-per-suite" => {
                max_per_suite = Some(
                    it.next()
                        .ok_or_else(|| anyhow!("--max-per-suite needs integer"))?
                        .parse()?,
                );
            }
            "--include-tentative" => {
                include_tentative = true;
            }
            "--native-server" => {
                native_server = true;
            }
            "--include-excluded" => {
                include_excluded = true;
            }
            "--recycle-every" => {
                recycle_every = it
                    .next()
                    .ok_or_else(|| anyhow!("--recycle-every needs integer"))?
                    .parse()?;
            }
            "--hard-timeout-cap-ms" => {
                hard_timeout_cap_ms = it
                    .next()
                    .ok_or_else(|| anyhow!("--hard-timeout-cap-ms needs integer"))?
                    .parse()?;
            }
            "--wptreport" | "--log-wptreport" => {
                wptreport_path = Some(PathBuf::from(
                    it.next()
                        .ok_or_else(|| anyhow!("--wptreport needs file path"))?,
                ));
            }
            other if other.starts_with("--wptreport=") || other.starts_with("--log-wptreport=") => {
                let (_, path) = other.split_once('=').unwrap_or(("", ""));
                if path.trim().is_empty() {
                    anyhow::bail!("{other} needs non-empty path");
                }
                wptreport_path = Some(PathBuf::from(path));
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    Ok(CliArgs {
        binary,
        out_dir,
        jobs: jobs.max(1),
        include_excluded,
        recycle_every: recycle_every.max(1),
        hard_timeout_cap_ms: hard_timeout_cap_ms.max(2_000),
        upstream_wpt_dir,
        upstream_suites,
        upstream_filter,
        max_per_suite,
        include_tentative,
        native_server,
        wptreport_path,
    })
}

fn free_port() -> Result<u16> {
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

struct DitingWorker {
    binary: PathBuf,
    child: Option<Child>,
    ws: Option<WsStream>,
    next_id: u64,
    cases_run_since_spawn: usize,
    recycle_every: usize,
    pending_bridge_calls: VecDeque<(Option<String>, String)>,
    pending_popup_sessions: VecDeque<(String, String)>,
    attached_targets: HashSet<String>,
    handled_bridge_calls: HashSet<(String, u64)>,
}

impl DitingWorker {
    fn new(binary: PathBuf, recycle_every: usize) -> Self {
        Self {
            binary,
            child: None,
            ws: None,
            next_id: 1,
            cases_run_since_spawn: 0,
            recycle_every,
            pending_bridge_calls: VecDeque::new(),
            pending_popup_sessions: VecDeque::new(),
            attached_targets: HashSet::new(),
            handled_bridge_calls: HashSet::new(),
        }
    }

    fn kill_child(&mut self) {
        self.ws = None;
        self.pending_bridge_calls.clear();
        self.pending_popup_sessions.clear();
        self.attached_targets.clear();
        self.handled_bridge_calls.clear();
        if let Some(mut child) = self.child.take() {
            let pid = child.id() as i32;
            if pid > 0 {
                unsafe {
                    libc_kill(-pid, 9);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        self.cases_run_since_spawn = 0;
    }

    async fn ensure_started(&mut self) -> Result<()> {
        if self.ws.is_some()
            && self.cases_run_since_spawn < self.recycle_every
            && let Some(child) = self.child.as_mut()
            && child.try_wait()?.is_none()
        {
            return Ok(());
        }
        self.kill_child();

        let port = free_port()?;
        let mut cmd = Command::new(&self.binary);
        cmd.env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy")
            .env("NO_PROXY", "*")
            .env("no_proxy", "*")
            .env("DITING_BIND", format!("127.0.0.1:{port}"))
            .env("DITING_EPHEMERAL", "1")
            .env("DITING_ALLOW_PRIVATE_NETWORK", "1")
            .env(
                "DITING_HOST_MAP",
                "!nonexistent.web-platform.test,!nonexistent.not-web-platform.test,web-platform.test=127.0.0.1,*.web-platform.test=127.0.0.1,not-web-platform.test=127.0.0.1,*.not-web-platform.test=127.0.0.1",
            )
            .env("DITING_STEALTH", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", self.binary.display()))?;

        let deadline = Instant::now() + Duration::from_secs(10);
        let ws_url = loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("diting exited immediately with {status}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                anyhow::bail!("timed out waiting for diting /json/version on port {port}");
            }
            if let Ok(url) = probe_ws_url(port).await {
                break url;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        };

        let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .with_context(|| format!("failed to connect CDP WebSocket {ws_url}"))?;
        self.child = Some(child);
        self.ws = Some(ws);
        self.next_id = 1;
        self.cases_run_since_spawn = 0;
        Ok(())
    }

    async fn cdp_call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        let ws = self
            .ws
            .as_mut()
            .ok_or_else(|| anyhow!("CDP socket not connected"))?;
        ws.send(Message::Text(msg.to_string())).await?;

        let pending_bridge = &mut self.pending_bridge_calls;
        let pending_popups = &mut self.pending_popup_sessions;
        let fut = async {
            loop {
                let Some(frame) = ws.next().await else {
                    anyhow::bail!("CDP WebSocket closed while awaiting {method}");
                };
                let frame = frame?;
                let Message::Text(txt) = frame else {
                    continue;
                };
                let val: Value = serde_json::from_str(&txt)?;
                if val.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = val.get("error") {
                        anyhow::bail!("CDP {method} error: {err}");
                    }
                    return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                }
                if let Some(item) = extract_bridge_binding_payload(&val) {
                    pending_bridge.push_back(item);
                }
                if let Some(popup) = extract_attached_popup_target_session(&val) {
                    pending_popups.push_back(popup);
                }
            }
        };
        tokio::time::timeout(timeout, fut)
            .await
            .with_context(|| format!("CDP {method} timed out after {:?}", timeout))?
    }

    async fn drain_ws_events(&mut self, wait: Duration) {
        let Some(ws) = self.ws.as_mut() else {
            tokio::time::sleep(wait).await;
            return;
        };
        let deadline = Instant::now() + wait;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, ws.next()).await {
                Ok(Some(Ok(Message::Text(txt)))) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        let mut woke = false;
                        if let Some(item) = extract_bridge_binding_payload(&val) {
                            self.pending_bridge_calls.push_back(item);
                            woke = true;
                        }
                        if let Some(popup) = extract_attached_popup_target_session(&val) {
                            self.pending_popup_sessions.push_back(popup);
                            woke = true;
                        }
                        if woke {
                            break;
                        }
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
            }
        }
    }

    async fn process_bridge_calls(&mut self, session_id: &str) {
        let call_timeout = Duration::from_secs(5);
        while let Some((popup_tid, popup_sid)) = self.pending_popup_sessions.pop_front() {
            if popup_sid == session_id {
                continue;
            }
            if !popup_tid.is_empty() && !self.attached_targets.insert(popup_tid) {
                let _ = self
                    .cdp_call(
                        "Runtime.runIfWaitingForDebugger",
                        json!({}),
                        Some(&popup_sid),
                        call_timeout,
                    )
                    .await;
                continue;
            }
            let _ = self
                .cdp_call("Runtime.enable", json!({}), Some(&popup_sid), call_timeout)
                .await;
            let _ = self
                .cdp_call(
                    "Runtime.addBinding",
                    json!({ "name": WPT_BRIDGE_BINDING_NAME }),
                    Some(&popup_sid),
                    call_timeout,
                )
                .await;
            let _ = self
                .cdp_call(
                    "Security.setIgnoreCertificateErrors",
                    json!({ "ignore": true }),
                    Some(&popup_sid),
                    call_timeout,
                )
                .await;
            let _ = self
                .cdp_call(
                    "Runtime.runIfWaitingForDebugger",
                    json!({}),
                    Some(&popup_sid),
                    call_timeout,
                )
                .await;
        }
        while let Some((call_sid_opt, raw_payload)) = self.pending_bridge_calls.pop_front() {
            let active_sid = call_sid_opt.as_deref().unwrap_or(session_id);
            let Ok(req) = serde_json::from_str::<Value>(&raw_payload) else {
                continue;
            };
            let Some(req_id) = req.get("id").and_then(Value::as_u64) else {
                continue;
            };
            if !self
                .handled_bridge_calls
                .insert((active_sid.to_string(), req_id))
            {
                continue;
            }
            let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
            let outcome: Result<Value> = match cmd {
                "delete_all_cookies" => self
                    .cdp_call(
                        "Network.clearBrowserCookies",
                        json!({}),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| json!(true)),
                "get_all_cookies" => {
                    let url = req
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let res = if let Some(u) = url {
                        self.cdp_call(
                            "Network.getCookies",
                            json!({ "urls": [u] }),
                            Some(active_sid),
                            call_timeout,
                        )
                        .await
                    } else {
                        self.cdp_call(
                            "Network.getAllCookies",
                            json!({}),
                            Some(active_sid),
                            call_timeout,
                        )
                        .await
                    };
                    res.map(|v| {
                        let mapped: Vec<Value> = v
                            .get("cookies")
                            .and_then(Value::as_array)
                            .map(|arr| arr.iter().map(cdp_cookie_to_webdriver).collect())
                            .unwrap_or_default();
                        Value::Array(mapped)
                    })
                }
                "get_named_cookie" => {
                    let target_name = req.get("name").and_then(Value::as_str).unwrap_or("");
                    let url = req
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let res = if let Some(u) = url {
                        self.cdp_call(
                            "Network.getCookies",
                            json!({ "urls": [u] }),
                            Some(active_sid),
                            call_timeout,
                        )
                        .await
                    } else {
                        self.cdp_call(
                            "Network.getAllCookies",
                            json!({}),
                            Some(active_sid),
                            call_timeout,
                        )
                        .await
                    };
                    res.map(|v| {
                        v.get("cookies")
                            .and_then(Value::as_array)
                            .and_then(|arr| {
                                arr.iter()
                                    .find(|c| {
                                        c.get("name").and_then(Value::as_str) == Some(target_name)
                                    })
                                    .map(cdp_cookie_to_webdriver)
                            })
                            .unwrap_or(Value::Null)
                    })
                }
                "has_non_passive_listener" => {
                    let ev_type = req.get("type").and_then(Value::as_str).unwrap_or("");
                    self.check_has_non_passive_listener(active_sid, ev_type, call_timeout)
                        .await
                        .map(|b| json!(b))
                }
                "read_file_inputs" => {
                    let mut out = Vec::new();
                    if let Some(paths) = req.get("paths").and_then(Value::as_array) {
                        for pv in paths {
                            let Some(raw) = pv.as_str() else {
                                continue;
                            };
                            let p = Path::new(raw);
                            if let Ok(bytes) = std::fs::read(p) {
                                let name = p
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("file")
                                    .to_string();
                                let ext = p
                                    .extension()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                let mime = match ext.as_str() {
                                    "txt" => "text/plain",
                                    "html" | "htm" => "text/html",
                                    "json" => "application/json",
                                    "png" => "image/png",
                                    "jpg" | "jpeg" => "image/jpeg",
                                    _ => "",
                                };
                                let mtime_ms = std::fs::metadata(p)
                                    .ok()
                                    .and_then(|m| m.modified().ok())
                                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                    .map(|d| d.as_millis() as i64)
                                    .unwrap_or(0);
                                let b64 = encode_base64_simple(&bytes);
                                out.push(json!({
                                    "name": name,
                                    "type": mime,
                                    "lastModified": mtime_ms,
                                    "b64": b64,
                                }));
                            }
                        }
                    }
                    Ok(Value::Array(out))
                }
                "dispatch_mouse_down" => {
                    let x = req.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = req.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let btn_num = req.get("button").and_then(Value::as_i64).unwrap_or(0);
                    let button = match btn_num {
                        1 => "middle",
                        2 => "right",
                        _ => "left",
                    };
                    let buttons = match btn_num {
                        1 => 4,
                        2 => 2,
                        _ => 1,
                    };
                    let click_count = req.get("clickCount").and_then(Value::as_i64).unwrap_or(1);
                    let modifiers = req.get("modifiers").and_then(Value::as_i64).unwrap_or(0);
                    let _ = self
                        .cdp_call(
                            "Input.dispatchMouseEvent",
                            json!({ "type": "mouseMoved", "x": x, "y": y, "modifiers": modifiers }),
                            Some(active_sid),
                            call_timeout,
                        )
                        .await;
                    self.cdp_call(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mousePressed",
                            "x": x,
                            "y": y,
                            "button": button,
                            "buttons": buttons,
                            "clickCount": click_count,
                            "modifiers": modifiers
                        }),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                "dispatch_mouse_up" => {
                    let x = req.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = req.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let btn_num = req.get("button").and_then(Value::as_i64).unwrap_or(0);
                    let button = match btn_num {
                        1 => "middle",
                        2 => "right",
                        _ => "left",
                    };
                    let click_count = req.get("clickCount").and_then(Value::as_i64).unwrap_or(1);
                    let modifiers = req.get("modifiers").and_then(Value::as_i64).unwrap_or(0);
                    self.cdp_call(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseReleased",
                            "x": x,
                            "y": y,
                            "button": button,
                            "buttons": 0,
                            "clickCount": click_count,
                            "modifiers": modifiers
                        }),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                "dispatch_mouse_move" => {
                    let x = req.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = req.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let buttons = req.get("buttons").and_then(Value::as_i64).unwrap_or(0);
                    let modifiers = req.get("modifiers").and_then(Value::as_i64).unwrap_or(0);
                    self.cdp_call(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved",
                            "x": x,
                            "y": y,
                            "buttons": buttons,
                            "modifiers": modifiers
                        }),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                "dispatch_touch" => {
                    let kind = req
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("touchStart");
                    let points = if let Some(arr) = req.get("points").and_then(Value::as_array) {
                        Value::Array(arr.clone())
                    } else if kind == "touchEnd" || kind == "touchCancel" {
                        json!([])
                    } else {
                        let x = req.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                        let y = req.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                        let id = req.get("pointerId").and_then(Value::as_i64).unwrap_or(1);
                        json!([{ "x": x, "y": y, "id": id }])
                    };
                    self.cdp_call(
                        "Input.dispatchTouchEvent",
                        json!({
                            "type": kind,
                            "touchPoints": points
                        }),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                "dispatch_wheel" => {
                    let x = req.get("x").and_then(Value::as_f64).unwrap_or(0.0);
                    let y = req.get("y").and_then(Value::as_f64).unwrap_or(0.0);
                    let dx = req.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0);
                    let dy = req.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0);
                    self.cdp_call(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": x,
                            "y": y,
                            "deltaX": dx,
                            "deltaY": dy
                        }),
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                "dispatch_key_down" | "dispatch_key_up" => {
                    let key = req.get("key").and_then(Value::as_str).unwrap_or("");
                    let code = req.get("code").and_then(Value::as_str).unwrap_or("");
                    let text = req.get("text").and_then(Value::as_str).unwrap_or("");
                    let vk = req.get("keyCode").and_then(Value::as_i64).unwrap_or(0);
                    let modifiers = req.get("modifiers").and_then(Value::as_i64).unwrap_or(0);
                    let kind = if cmd == "dispatch_key_down" {
                        if !text.is_empty() {
                            "keyDown"
                        } else {
                            "rawKeyDown"
                        }
                    } else {
                        "keyUp"
                    };
                    let mut params = json!({
                        "type": kind,
                        "key": key,
                        "code": code,
                        "windowsVirtualKeyCode": vk,
                        "modifiers": modifiers
                    });
                    if !text.is_empty() && cmd == "dispatch_key_down" {
                        params["text"] = json!(text);
                    }
                    self.cdp_call(
                        "Input.dispatchKeyEvent",
                        params,
                        Some(active_sid),
                        call_timeout,
                    )
                    .await
                    .map(|_| Value::Bool(true))
                }
                other => Err(anyhow!("unsupported WPT bridge command: {other}")),
            };
            let (err_lit, val_lit) = match outcome {
                Ok(val) => (
                    "null".to_string(),
                    serde_json::to_string(&val).unwrap_or_else(|_| "null".to_string()),
                ),
                Err(err) => (
                    serde_json::to_string(&err.to_string()).unwrap_or_else(|_| "\"error\"".into()),
                    "null".to_string(),
                ),
            };
            let resolve_expr = format!(
                "window.__ditingWptBridgeResolve && window.__ditingWptBridgeResolve({req_id}, {err_lit}, {val_lit})"
            );
            let _ = self
                .cdp_call(
                    "Runtime.evaluate",
                    json!({ "expression": resolve_expr }),
                    Some(active_sid),
                    call_timeout,
                )
                .await;
        }
    }

    async fn check_has_non_passive_listener(
        &mut self,
        session_id: &str,
        ev_type: &str,
        timeout: Duration,
    ) -> Result<bool> {
        let type_lit = serde_json::to_string(ev_type).unwrap_or_else(|_| "\"\"".to_string());
        // Collect propagation path (element -> ancestors -> shadow hosts -> document -> window)
        // and check inline `on<type>` attributes in one eval, returning path length.
        let prep_expr = format!(
            "(function(){{\
                var t = window.__ditingWptHnpTarget;\
                if (!t) return -1;\
                var ty = {type_lit};\
                var onAttr = 'on' + ty;\
                var path = [];\
                var cur = t;\
                for (var i = 0; i < 256 && cur; i++) {{\
                    path.push(cur);\
                    if (cur.nodeType === 1 && cur.getAttribute && cur.getAttribute(onAttr) !== null) return -2;\
                    if (cur === window) break;\
                    if (cur === document) {{ cur = window; }}\
                    else if (cur.parentNode) {{ cur = cur.parentNode; }}\
                    else if (cur.host) {{ cur = cur.host; }}\
                    else {{ break; }}\
                }}\
                window.__ditingWptHnpPath = path;\
                return path.length;\
            }})()"
        );
        let prep_res = self
            .cdp_call(
                "Runtime.evaluate",
                json!({ "expression": prep_expr, "returnByValue": true }),
                Some(session_id),
                timeout,
            )
            .await?;
        let count = prep_res
            .pointer("/result/value")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        if count == -2 {
            return Ok(true);
        }
        if count <= 0 {
            return Ok(false);
        }
        let mut found = false;
        let mut scan_err: Option<anyhow::Error> = None;
        for idx in 0..(count as usize).min(256) {
            let obj_res = match self
                .cdp_call(
                    "Runtime.evaluate",
                    json!({
                        "expression": format!("window.__ditingWptHnpPath && window.__ditingWptHnpPath[{idx}]"),
                        "returnByValue": false,
                    }),
                    Some(session_id),
                    timeout,
                )
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    scan_err = Some(e);
                    break;
                }
            };
            let Some(oid) = obj_res.pointer("/result/objectId").and_then(Value::as_str) else {
                continue;
            };
            let listeners_res = self
                .cdp_call(
                    "DOMDebugger.getEventListeners",
                    json!({ "objectId": oid }),
                    Some(session_id),
                    timeout,
                )
                .await;
            let _ = self
                .cdp_call(
                    "Runtime.releaseObject",
                    json!({ "objectId": oid }),
                    Some(session_id),
                    timeout,
                )
                .await;
            if let Ok(lv) = listeners_res
                && let Some(arr) = lv.get("listeners").and_then(Value::as_array)
                && arr.iter().any(|l| {
                    l.get("type").and_then(Value::as_str) == Some(ev_type)
                        && !l.get("passive").and_then(Value::as_bool).unwrap_or(false)
                })
            {
                found = true;
                break;
            }
        }
        let _ = self
            .cdp_call(
                "Runtime.evaluate",
                json!({ "expression": "delete window.__ditingWptHnpPath", "returnByValue": true }),
                Some(session_id),
                timeout,
            )
            .await;
        if let Some(err) = scan_err {
            return Err(err);
        }
        Ok(found)
    }

    async fn run_one_case(
        &mut self,
        plan: WptCasePlan,
        request: WptCaseRequest,
        hard_cap_ms: u64,
    ) -> WptCaseRun {
        let case_started = Instant::now();
        if let Err(err) = self.ensure_started().await {
            self.kill_child();
            let mut run = failed_harness_run(plan, format!("worker startup failed: {err:#}"));
            run.duration_ms = case_started.elapsed().as_millis() as u64;
            return run;
        }
        self.cases_run_since_spawn += 1;

        let eff_cap_ms = hard_cap_ms.max(request.timeout.as_millis() as u64);
        let poll_slice = request.timeout.min(Duration::from_millis(eff_cap_ms));
        let mut capped_req = request;
        capped_req.timeout = poll_slice;
        let case_cap = Duration::from_millis(eff_cap_ms.saturating_mul(3) + 4_000);
        let mut run =
            match tokio::time::timeout(case_cap, self.run_one_case_inner(plan.clone(), capped_req))
                .await
            {
                Ok(Ok(run)) => run,
                Ok(Err(err)) => {
                    self.kill_child();
                    failed_harness_run(plan, format!("{err:#}"))
                }
                Err(_) => {
                    self.kill_child();
                    failed_harness_run(
                        plan,
                        format!("case exceeded hard cap of {}ms", case_cap.as_millis()),
                    )
                }
            };
        run.duration_ms = case_started.elapsed().as_millis() as u64;
        run
    }

    async fn run_one_case_inner(
        &mut self,
        plan: WptCasePlan,
        request: WptCaseRequest,
    ) -> Result<WptCaseRun> {
        let cmd_timeout = Duration::from_secs(10);
        let ctx_params = match (
            request.proxy_server.as_deref(),
            request.proxy_bypass_list.as_deref(),
        ) {
            (Some(proxy), Some(bypass)) => json!({
                "proxyServer": proxy,
                "proxyBypassList": bypass,
            }),
            (Some(proxy), None) => json!({ "proxyServer": proxy }),
            (None, _) => json!({}),
        };
        let ctx_res = self
            .cdp_call("Target.createBrowserContext", ctx_params, None, cmd_timeout)
            .await?;
        let ctx_id = ctx_res
            .get("browserContextId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("missing browserContextId"))?
            .to_string();

        let outcome = self.execute_in_context(&ctx_id, &plan, &request).await;

        let _ = self
            .cdp_call(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": ctx_id }),
                None,
                Duration::from_secs(3),
            )
            .await;

        outcome
    }

    async fn execute_in_context(
        &mut self,
        ctx_id: &str,
        plan: &WptCasePlan,
        request: &WptCaseRequest,
    ) -> Result<WptCaseRun> {
        let cmd_timeout = Duration::from_secs(10);
        let target_res = self
            .cdp_call(
                "Target.createTarget",
                json!({
                    "url": "about:blank",
                    "browserContextId": ctx_id,
                }),
                None,
                cmd_timeout,
            )
            .await?;
        let target_id = target_res
            .get("targetId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("missing targetId"))?
            .to_string();

        let attach_res = self
            .cdp_call(
                "Target.attachToTarget",
                json!({
                    "targetId": target_id,
                    "flatten": true,
                }),
                None,
                cmd_timeout,
            )
            .await?;
        let session_id = attach_res
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("missing sessionId"))?
            .to_string();

        self.pending_bridge_calls.clear();
        self.pending_popup_sessions.clear();
        self.attached_targets.clear();
        self.attached_targets.insert(target_id.clone());
        self.handled_bridge_calls.clear();
        let _ = self
            .cdp_call(
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                }),
                None,
                cmd_timeout,
            )
            .await;
        self.cdp_call("Page.enable", json!({}), Some(&session_id), cmd_timeout)
            .await?;
        self.cdp_call("Runtime.enable", json!({}), Some(&session_id), cmd_timeout)
            .await?;
        let _ = self
            .cdp_call(
                "Runtime.addBinding",
                json!({ "name": WPT_BRIDGE_BINDING_NAME }),
                Some(&session_id),
                cmd_timeout,
            )
            .await;
        self.cdp_call(
            "Security.setIgnoreCertificateErrors",
            json!({ "ignore": true }),
            Some(&session_id),
            cmd_timeout,
        )
        .await?;
        self.cdp_call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": 800,
                "height": 600,
                "deviceScaleFactor": 1,
                "mobile": false,
            }),
            Some(&session_id),
            cmd_timeout,
        )
        .await?;

        let nav_timeout = request.timeout + Duration::from_secs(5);
        let nav_res = self
            .cdp_call(
                "Page.navigate",
                json!({ "url": request.url }),
                Some(&session_id),
                nav_timeout,
            )
            .await?;

        let mut script_failures = Vec::new();
        if let Some(err_text) = nav_res
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            script_failures.push(format!("Page.navigate failed: {err_text}"));
            let empty_report = WptPageReport {
                complete: false,
                status: Default::default(),
                tests: Vec::new(),
            };
            return Ok(completed_case_plan_from_report(
                plan.clone(),
                &empty_report,
                script_failures,
            ));
        }

        if !request.actions.is_empty()
            && let Err(err) = self
                .wait_for_navigation_target(&session_id, request.wait_until, request.timeout)
                .await
        {
            script_failures.push(format!("WPT wait_until failed: {err:#}"));
        }

        let mut action_failures = self
            .apply_actions(&session_id, &request.actions, request.timeout)
            .await?;
        script_failures.append(&mut action_failures);

        let page_report = match self.collect_page_report(&session_id, request.timeout).await {
            Ok(rep) => rep,
            Err(err) => {
                script_failures.push(format!("{err:#}"));
                WptPageReport {
                    complete: false,
                    status: Default::default(),
                    tests: Vec::new(),
                }
            }
        };

        Ok(completed_case_plan_from_report(
            plan.clone(),
            &page_report,
            script_failures,
        ))
    }

    async fn wait_for_navigation_target(
        &mut self,
        session_id: &str,
        wait_until: WptWaitUntil,
        timeout: Duration,
    ) -> Result<()> {
        let expr = match wait_until {
            WptWaitUntil::DomContentLoaded => {
                "document.readyState === 'interactive' || document.readyState === 'complete'"
            }
            WptWaitUntil::Load
            | WptWaitUntil::NetworkIdle
            | WptWaitUntil::DomStable
            | WptWaitUntil::Done => "document.readyState === 'complete'",
        };
        let deadline = Instant::now() + timeout.max(Duration::from_secs(5));
        while Instant::now() < deadline {
            self.process_bridge_calls(session_id).await;
            let res = self
                .cdp_call(
                    "Runtime.evaluate",
                    json!({
                        "expression": expr,
                        "returnByValue": true,
                    }),
                    Some(session_id),
                    Duration::from_secs(5),
                )
                .await;
            if let Ok(v) = res
                && v.pointer("/result/value").and_then(Value::as_bool) == Some(true)
            {
                return Ok(());
            }
            self.drain_ws_events(Duration::from_millis(20)).await;
        }
        anyhow::bail!("timed out waiting for {:?}", wait_until)
    }

    async fn apply_actions(
        &mut self,
        session_id: &str,
        actions: &[WptManifestAction],
        timeout: Duration,
    ) -> Result<Vec<String>> {
        let mut failures = Vec::new();
        let eval_timeout = timeout.max(Duration::from_secs(5));
        for (index, action) in actions.iter().enumerate() {
            match action {
                WptManifestAction::Evaluate { expression } => {
                    match self
                        .cdp_call(
                            "Runtime.evaluate",
                            json!({
                                "expression": expression,
                                "awaitPromise": true,
                                "returnByValue": true,
                            }),
                            Some(session_id),
                            eval_timeout,
                        )
                        .await
                    {
                        Ok(res) => {
                            if let Some(exc) = res.get("exceptionDetails") {
                                let text = exc
                                    .pointer("/exception/description")
                                    .and_then(Value::as_str)
                                    .or_else(|| exc.get("text").and_then(Value::as_str))
                                    .unwrap_or("Runtime exception");
                                failures
                                    .push(format!("WPT action {index} evaluate failed: {text}"));
                            }
                        }
                        Err(err) => {
                            let msg = format!("{err:#}");
                            if !msg.contains("context") && !msg.contains("destroyed") {
                                failures.push(format!("WPT action {index} evaluate error: {msg}"));
                            }
                        }
                    }
                }
                WptManifestAction::Delay { ms } => {
                    tokio::time::sleep(Duration::from_millis(*ms)).await;
                }
                WptManifestAction::InsertText { text } => {
                    if let Err(err) = self
                        .cdp_call(
                            "Input.insertText",
                            json!({ "text": text }),
                            Some(session_id),
                            Duration::from_secs(5),
                        )
                        .await
                    {
                        failures.push(format!("WPT action {index} insert-text failed: {err:#}"));
                    }
                }
                WptManifestAction::DispatchDrag {
                    event,
                    x,
                    y,
                    modifiers,
                    items,
                    files,
                    directories,
                    drag_operations_mask,
                } => {
                    let cdp_items: Vec<Value> = items
                        .iter()
                        .map(|it| {
                            let mut obj = json!({
                                "mimeType": it.mime_type,
                                "data": it.data,
                            });
                            if let Some(t) = &it.title {
                                obj["title"] = json!(t);
                            }
                            if let Some(b) = &it.base_url {
                                obj["baseURL"] = json!(b);
                            }
                            obj
                        })
                        .collect();
                    fn serialize_drag_file(
                        f: &diting_wpt_runner::manifest::WptManifestDragFile,
                    ) -> Value {
                        json!({
                            "name": f.name,
                            "mimeType": f.mime_type,
                            "text": f.text,
                            "lastModified": f.last_modified,
                        })
                    }
                    fn serialize_drag_dir(
                        d: &diting_wpt_runner::manifest::WptManifestDragDirectory,
                    ) -> Value {
                        let mut dir_files: Vec<Value> =
                            d.files.iter().map(serialize_drag_file).collect();
                        if let Some(gf) = &d.generated_files {
                            let width = gf.count.to_string().len();
                            for idx in 1..=gf.count {
                                dir_files.push(json!({
                                    "name": format!("{}{:0width$}{}", gf.name_prefix, idx, gf.extension, width = width),
                                    "mimeType": gf.mime_type,
                                    "text": format!("{}{}", gf.text_prefix, idx),
                                    "lastModified": gf.last_modified_start + (idx as f64 - 1.0),
                                }));
                            }
                        }
                        let subdirs: Vec<Value> =
                            d.directories.iter().map(serialize_drag_dir).collect();
                        json!({
                            "name": d.name,
                            "files": dir_files,
                            "directories": subdirs,
                        })
                    }
                    let cdp_files: Vec<Value> = files.iter().map(serialize_drag_file).collect();
                    let cdp_dirs: Vec<Value> = directories.iter().map(serialize_drag_dir).collect();
                    if let Err(err) = self
                        .cdp_call(
                            "Input.dispatchDragEvent",
                            json!({
                                "type": event,
                                "x": x,
                                "y": y,
                                "modifiers": modifiers,
                                "data": {
                                    "items": cdp_items,
                                    "files": cdp_files,
                                    "directories": cdp_dirs,
                                    "dragOperationsMask": drag_operations_mask,
                                }
                            }),
                            Some(session_id),
                            Duration::from_secs(5),
                        )
                        .await
                    {
                        failures.push(format!("WPT action {index} dispatch-drag failed: {err:#}"));
                    }
                }
            }
        }
        Ok(failures)
    }

    async fn eval_report_complete(&mut self, session_id: &str) -> Result<bool> {
        let res = self
            .cdp_call(
                "Runtime.evaluate",
                json!({
                    "expression": format!("Boolean({})", WPT_REPORT_COMPLETE_EXPRESSION),
                    "returnByValue": true,
                }),
                Some(session_id),
                Duration::from_secs(5),
            )
            .await?;
        Ok(res
            .pointer("/result/value")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    async fn current_snapshot(&mut self, session_id: &str) -> Option<WptPageReport> {
        let res = self
            .cdp_call(
                "Runtime.evaluate",
                json!({
                    "expression": collect_wpt_report_snapshot_expression(),
                    "returnByValue": true,
                }),
                Some(session_id),
                Duration::from_secs(5),
            )
            .await
            .ok()?;
        let result_obj = res.get("result")?;
        decode_page_report_value(result_obj).ok()
    }

    async fn collect_page_report(
        &mut self,
        session_id: &str,
        timeout: Duration,
    ) -> Result<WptPageReport> {
        let mut last_progress = self
            .current_snapshot(session_id)
            .await
            .map(|r| progress_key(&r));
        let mut extensions = 0usize;

        loop {
            let deadline = Instant::now() + timeout;
            let mut completed = false;
            while Instant::now() < deadline {
                self.process_bridge_calls(session_id).await;
                if self.eval_report_complete(session_id).await.unwrap_or(false) {
                    completed = true;
                    break;
                }
                self.drain_ws_events(Duration::from_millis(20)).await;
            }
            if completed {
                if let Some(rep) = self.current_snapshot(session_id).await {
                    return Ok(rep);
                }
                anyhow::bail!("WPT report marked complete but snapshot decode failed");
            }
            if let Some(rep) = self.current_snapshot(session_id).await {
                if rep.complete && (!rep.tests.is_empty() || rep.status.status != "OK") {
                    return Ok(rep);
                }
                let key = progress_key(&rep);
                if last_progress.as_ref() != Some(&key) && extensions < 5 {
                    last_progress = Some(key);
                    extensions += 1;
                    continue;
                }
                anyhow::bail!(
                    "timed out waiting for WPT completion (complete={}, status={} {:?}, subtests={})",
                    rep.complete,
                    rep.status.status,
                    rep.status.message,
                    rep.tests.len()
                );
            }
            anyhow::bail!(
                "timed out waiting for WPT completion (window.__moliWptReport unavailable)"
            );
        }
    }
}

impl Drop for DitingWorker {
    fn drop(&mut self) {
        self.kill_child();
    }
}

fn progress_key(report: &WptPageReport) -> (bool, String, usize) {
    (
        report.complete,
        report.status.status.clone(),
        report.tests.len(),
    )
}

fn failed_harness_run(plan: WptCasePlan, message: String) -> WptCaseRun {
    let lower = message.to_ascii_lowercase();
    let harness_status = if lower.contains("timed out") || lower.contains("hard cap") {
        "TIMEOUT".to_owned()
    } else if lower.contains("exited")
        || lower.contains("crashed")
        || lower.contains("broken pipe")
        || lower.contains("connection reset")
    {
        "CRASH".to_owned()
    } else {
        "ERROR".to_owned()
    };
    WptCaseRun {
        id: plan.test.id,
        upstream: plan.test.upstream,
        upstream_commit: plan.test.upstream_commit,
        local_path: plan.test.local_path,
        tags: plan.test.tags,
        expected: plan.expected.status,
        expected_reason: plan.expected.reason,
        actual: WptActualStatus::Fail,
        subtests_passed: 0,
        subtests_total: 0,
        harness_status,
        harness_message: Some(message.clone()),
        duration_ms: 0,
        subtests: Vec::new(),
        failures: vec![message],
    }
}

fn unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn detect_browser_version(binary: &Path) -> String {
    Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.split_whitespace().last().map(str::to_owned))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn detect_wpt_revision(upstream_dir: Option<&Path>, runs: &[WptCaseRun]) -> String {
    if let Some(dir) = upstream_dir
        && let Ok(out) = Command::new("git")
            .args(["-C", &dir.to_string_lossy(), "rev-parse", "HEAD"])
            .output()
        && out.status.success()
        && let Ok(sha) = String::from_utf8(out.stdout)
    {
        let trimmed = sha.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    runs.iter()
        .find_map(|r| {
            let c = r.upstream_commit.trim();
            if c.is_empty() {
                None
            } else {
                Some(c.to_owned())
            }
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

async fn probe_ws_url(port: u16) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await?;
    let text = String::from_utf8_lossy(&buf);
    let (_, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("invalid HTTP response"))?;
    let val: Value = serde_json::from_str(body.trim())?;
    val.get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("missing webSocketDebuggerUrl"))
}

unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

fn primary_module_of(run: &WptCaseRun, is_upstream_mode: bool) -> String {
    if is_upstream_mode && let Some(first_tag) = run.tags.first() {
        return first_tag.clone();
    }
    let parts: Vec<&str> = run.local_path.trim_start_matches('/').split('/').collect();
    if parts.len() >= 2 && (parts[0] == "ported" || parts[0] == "upstream") {
        format!("{}/{}", parts[0], parts[1])
    } else if !parts.is_empty() {
        parts[0].to_string()
    } else {
        "unknown".to_string()
    }
}

enum ActiveServer {
    Compat(WptFixtureServer),
    Upstream(UpstreamServerHandle),
}

impl ActiveServer {
    async fn shutdown(self) {
        match self {
            Self::Compat(s) => s.shutdown().await,
            Self::Upstream(s) => s.shutdown().await,
        }
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 12)]
async fn main() -> Result<()> {
    let args = parse_args()?;
    if !args.binary.exists() {
        anyhow::bail!("diting binary not found at {}", args.binary.display());
    }

    let is_upstream_mode = args.upstream_wpt_dir.is_some();
    let mut discovery_stats: Option<UpstreamDiscoveryStats> = None;
    let (active_server, total_plans, mut final_runs, work_queue, mode_banner) =
        if let Some(wpt_dir) = &args.upstream_wpt_dir {
            let discovered = discover_upstream_wpt_cases_with_stats(&UpstreamDiscoveryOptions {
                wpt_root: wpt_dir.clone(),
                suites: args.upstream_suites.clone(),
                case_substring_filter: args.upstream_filter.clone(),
                max_per_suite: args.max_per_suite,
                include_tentative: args.include_tentative,
            })?;
            discovery_stats = Some(discovered.stats);
            let server = UpstreamServerHandle::spawn(wpt_dir, args.native_server)
                .await
                .context("failed to spawn upstream WPT server")?;
            let backend = server.backend_name();
            let h2_label = match server.h2_port() {
                Some(p) => format!("h2={p}"),
                None => "h2=off".to_string(),
            };
            let total = discovered.cases.len();
            let runs = vec![None; total];
            let mut q = Vec::with_capacity(total);
            for (idx, item) in discovered.cases.into_iter().enumerate() {
                let req = server.build_request(&item);
                q.push((idx, item.plan, req));
            }
            let banner = format!(
                "official upstream WPT @ {} ({}, backend={}, {})",
                discovered.commit,
                wpt_dir.display(),
                backend,
                h2_label
            );
            (ActiveServer::Upstream(server), total, runs, q, banner)
        } else {
            let plans = if args.include_excluded {
                load_all_case_plans_including_excluded()?
            } else {
                load_selected_case_plans()?
            };
            let total = plans.len();
            let server = WptFixtureServer::spawn()
                .await
                .context("failed to spawn WptFixtureServer")?;
            let mut runs = vec![None; total];
            let mut q = Vec::new();
            for (index, plan) in plans.into_iter().enumerate() {
                match prepare_case_plan(plan)? {
                    WptCasePlanAction::Skip(run) => runs[index] = Some(*run),
                    WptCasePlanAction::Execute(plan) => {
                        let req = case_request(&server, &plan.test)?;
                        q.push((index, *plan, req));
                    }
                }
            }
            (
                ActiveServer::Compat(server),
                total,
                runs,
                q,
                "moli-wpt-compat".to_string(),
            )
        };

    let exec_total = work_queue.len();
    if let Some(st) = discovery_stats {
        println!(
            "Starting {} on {} (total={} executable={} excluded_non_testharness={} [reftest={}, crashtest={}, print_or_ref={}, manual_or_visual={}, no_testharness={}] jobs={})...",
            mode_banner,
            args.binary.display(),
            total_plans,
            exec_total,
            st.excluded_non_testharness,
            st.excluded_reftest,
            st.excluded_crashtest,
            st.excluded_print_or_ref,
            st.excluded_manual_or_visual,
            st.excluded_missing_testharness,
            args.jobs
        );
    } else {
        println!(
            "Starting {} on {} (total={} executable={} jobs={})...",
            mode_banner,
            args.binary.display(),
            total_plans,
            exec_total,
            args.jobs
        );
    }

    let time_start_ms = unix_epoch_ms();
    let started = Instant::now();
    let cursor = Arc::new(AtomicUsize::new(0));
    let done_count = Arc::new(AtomicUsize::new(0));
    let actual_pass_count = Arc::new(AtomicUsize::new(0));
    let actual_fail_count = Arc::new(AtomicUsize::new(0));
    let subtest_pass_count = Arc::new(AtomicUsize::new(0));
    let subtest_total_count = Arc::new(AtomicUsize::new(0));
    let queue = Arc::new(work_queue);
    let results_mutex = Arc::new(Mutex::new(std::mem::take(&mut final_runs)));

    let mut handles = Vec::with_capacity(args.jobs);
    for _ in 0..args.jobs {
        let binary = args.binary.clone();
        let recycle_every = args.recycle_every;
        let hard_cap_ms = args.hard_timeout_cap_ms;
        let cursor = cursor.clone();
        let done_count = done_count.clone();
        let actual_pass_count = actual_pass_count.clone();
        let actual_fail_count = actual_fail_count.clone();
        let subtest_pass_count = subtest_pass_count.clone();
        let subtest_total_count = subtest_total_count.clone();
        let queue = queue.clone();
        let results_mutex = results_mutex.clone();

        handles.push(tokio::spawn(async move {
            let mut worker = DitingWorker::new(binary, recycle_every);
            loop {
                let pos = cursor.fetch_add(1, Ordering::Relaxed);
                if pos >= queue.len() {
                    break;
                }
                let (orig_idx, plan, req) = queue[pos].clone();
                let run = worker.run_one_case(plan, req, hard_cap_ms).await;
                if run.actual == WptActualStatus::Pass {
                    actual_pass_count.fetch_add(1, Ordering::Relaxed);
                } else if run.actual == WptActualStatus::Fail {
                    actual_fail_count.fetch_add(1, Ordering::Relaxed);
                }
                subtest_pass_count.fetch_add(run.subtests_passed, Ordering::Relaxed);
                subtest_total_count.fetch_add(run.subtests_total, Ordering::Relaxed);
                {
                    let mut guard = results_mutex.lock().await;
                    guard[orig_idx] = Some(run);
                }
                let done = done_count.fetch_add(1, Ordering::Relaxed) + 1;
                if done.is_multiple_of(50) || done == exec_total {
                    println!(
                        "[{:4}/{:4}] cases_pass={} cases_fail={} subtests={}/{} elapsed={:.1}s",
                        done,
                        exec_total,
                        actual_pass_count.load(Ordering::Relaxed),
                        actual_fail_count.load(Ordering::Relaxed),
                        subtest_pass_count.load(Ordering::Relaxed),
                        subtest_total_count.load(Ordering::Relaxed),
                        started.elapsed().as_secs_f64()
                    );
                    let _ = std::io::stdout().flush();
                }
            }
            worker.kill_child();
        }));
    }

    for h in handles {
        let _ = h.await;
    }
    active_server.shutdown().await;

    let elapsed_secs = started.elapsed().as_secs_f64();
    let time_end_ms = unix_epoch_ms();
    let completed_runs: Vec<WptCaseRun> = results_mutex
        .lock()
        .await
        .drain(..)
        .map(|r| r.expect("every case must have a WptCaseRun"))
        .collect();

    let report = WptSuiteReport::new(completed_runs);
    report.write_reports_to_dir(&args.out_dir)?;

    let wptreport_doc = build_wptreport(
        &report,
        WptReportRunInfo {
            product: "diting".to_owned(),
            browser_version: detect_browser_version(&args.binary),
            revision: detect_wpt_revision(args.upstream_wpt_dir.as_deref(), report.runs()),
            os: host_wpt_os().to_owned(),
            processor: std::env::consts::ARCH.to_owned(),
            bits: usize::BITS,
            debug: false,
        },
        time_start_ms,
        time_end_ms,
    );
    let default_wptreport = args.out_dir.join("wptreport.json");
    write_wptreport(&default_wptreport, &wptreport_doc)?;
    if let Some(custom_path) = &args.wptreport_path
        && custom_path != &default_wptreport
    {
        write_wptreport(custom_path, &wptreport_doc)?;
    }

    let summary = report.summary();
    let mut raw_pass = 0usize;
    let mut raw_fail = 0usize;
    let mut raw_skip = 0usize;
    let mut total_sub_pass = 0usize;
    let mut total_sub_all = 0usize;
    // (cases_total, cases_pass, cases_fail, subtests_pass, subtests_total)
    let mut by_module: BTreeMap<String, (usize, usize, usize, usize, usize)> = BTreeMap::new();
    let mut failure_samples: BTreeMap<String, Vec<Value>> = BTreeMap::new();

    for r in report.runs() {
        let module = primary_module_of(r, is_upstream_mode);
        let entry = by_module.entry(module.clone()).or_insert((0, 0, 0, 0, 0));
        entry.0 += 1;
        entry.3 += r.subtests_passed;
        entry.4 += r.subtests_total;
        total_sub_pass += r.subtests_passed;
        total_sub_all += r.subtests_total;
        match r.actual {
            WptActualStatus::Pass => {
                raw_pass += 1;
                entry.1 += 1;
            }
            WptActualStatus::Fail => {
                raw_fail += 1;
                entry.2 += 1;
                let samples = failure_samples.entry(module).or_default();
                if samples.len() < 15 {
                    samples.push(json!({
                        "id": r.id,
                        "local_path": r.local_path,
                        "expected": r.expected.as_report_str(),
                        "category": r.category().as_report_str(),
                        "tags": r.tags,
                        "subtests_passed": r.subtests_passed,
                        "subtests_total": r.subtests_total,
                        "first_failure": r.failures.first().cloned().unwrap_or_default(),
                        "failure_count": r.failures.len(),
                    }));
                }
            }
            WptActualStatus::Skipped => {
                raw_skip += 1;
            }
        }
    }

    let module_rows: Vec<Value> = by_module
        .iter()
        .map(|(m, (tot, p, f, sp, st))| {
            let rate = if *tot > 0 {
                (*p as f64 / *tot as f64) * 100.0
            } else {
                0.0
            };
            let sub_rate = if *st > 0 {
                (*sp as f64 / *st as f64) * 100.0
            } else {
                0.0
            };
            json!({
                "module": m,
                "total": tot,
                "actual_pass": p,
                "actual_fail": f,
                "pass_rate_percent": (rate * 100.0).round() / 100.0,
                "subtests_passed": sp,
                "subtests_total": st,
                "subtest_pass_rate_percent": (sub_rate * 100.0).round() / 100.0,
            })
        })
        .collect();

    let mut csv_lines = vec![
        "tag,total,pass,known_fail,unexpected_fail,unexpected_pass,skip,effective_pass,effective_pass_rate".to_string()
    ];
    for (tag, ts) in &summary.by_tag {
        let eff_pass = ts.pass + ts.unexpected_pass;
        let rate = if ts.total > 0 {
            (eff_pass as f64 / ts.total as f64) * 100.0
        } else {
            0.0
        };
        csv_lines.push(format!(
            "{},{},{},{},{},{},{},{},{:.2}",
            tag,
            ts.total,
            ts.pass,
            ts.known_fail,
            ts.unexpected_fail,
            ts.unexpected_pass,
            ts.skip,
            eff_pass,
            rate
        ));
    }
    std::fs::write(args.out_dir.join("by-tag.csv"), csv_lines.join("\n") + "\n")?;

    let sub_pass_rate = if total_sub_all > 0 {
        ((total_sub_pass as f64 / total_sub_all as f64) * 10000.0).round() / 100.0
    } else {
        0.0
    };
    let mut summary_json = json!({
        "mode": mode_banner,
        "binary": args.binary.display().to_string(),
        "include_excluded": args.include_excluded,
        "elapsed_seconds": (elapsed_secs * 100.0).round() / 100.0,
        "total_cases": summary.total,
        "raw_actual": {
            "pass": raw_pass,
            "fail": raw_fail,
            "skip": raw_skip,
            "executable": raw_pass + raw_fail,
            "raw_pass_rate_percent": if raw_pass + raw_fail > 0 {
                ((raw_pass as f64 / (raw_pass + raw_fail) as f64) * 10000.0).round() / 100.0
            } else {
                0.0
            },
            "subtests_passed": total_sub_pass,
            "subtests_total": total_sub_all,
            "subtest_pass_rate_percent": sub_pass_rate,
        },
        "moli_expectation_categories": {
            "pass": summary.pass,
            "known_fail": summary.known_fail,
            "unexpected_fail": summary.unexpected_fail,
            "unexpected_pass": summary.unexpected_pass,
            "skip": summary.skip,
        },
        "by_module": module_rows,
        "failure_samples_by_module": failure_samples,
    });
    if let (Some(st), Some(map)) = (discovery_stats, summary_json.as_object_mut()) {
        map.insert("discovery_exclusions".to_string(), json!(st));
    }
    std::fs::write(
        args.out_dir.join("summary.json"),
        serde_json::to_string_pretty(&summary_json)? + "\n",
    )?;

    let _ = WptRunCategory::Pass;
    let _ = HashMap::<String, String>::new();

    println!(
        "\n=== WPT RUN COMPLETE ({}) in {:.2}s ===",
        mode_banner, elapsed_secs
    );
    println!(
        "Cases:    {} / {} ({:.2}%) | Fail: {} | Skipped: {}",
        raw_pass,
        raw_pass + raw_fail,
        if raw_pass + raw_fail > 0 {
            (raw_pass as f64 / (raw_pass + raw_fail) as f64) * 100.0
        } else {
            0.0
        },
        raw_fail,
        raw_skip
    );
    println!(
        "Subtests: {} / {} ({:.2}%)",
        total_sub_pass, total_sub_all, sub_pass_rate
    );
    if let Some(st) = discovery_stats {
        println!(
            "Excluded non-testharness: {} (reftest={}, crashtest={}, print_or_ref={}, manual_or_visual={}, no_testharness={})",
            st.excluded_non_testharness,
            st.excluded_reftest,
            st.excluded_crashtest,
            st.excluded_print_or_ref,
            st.excluded_manual_or_visual,
            st.excluded_missing_testharness,
        );
    }
    println!("Reports written to: {}", args.out_dir.display());
    Ok(())
}

fn encode_base64_simple(bytes: &[u8]) -> String {
    const LUT: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(LUT[((triple >> 18) & 0x3f) as usize] as char);
        out.push(LUT[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            LUT[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            LUT[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}
