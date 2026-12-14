//! Out-of-process plugin lifecycle supervisor: eager/on-demand spawning,
//! health polling, idle reaping, crash backoff, and graceful shutdown.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper::Request;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::manifest::{
    default_plugin_data_root, route_matches, ActivationMode, LoadedPluginSpec, PluginRoute,
    PROTOCOL_VERSION,
};

pub const HDR_PLUGIN_TOKEN: &str = "x-diting-plugin-token";
pub const HDR_HOST_TOKEN: &str = "x-diting-host-token";
pub const HDR_BYPASS_PLUGIN: &str = "x-diting-bypass-plugin";

pub(super) const SAFE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "USER",
    "LOGNAME",
    "SYSTEMROOT",
    "COMSPEC",
    "WINDIR",
    "RUST_LOG",
    "NO_COLOR",
];

const MAX_RESTARTS_WINDOW_SECS: u64 = 60;
const MAX_RESTARTS_IN_WINDOW: usize = 3;

pub enum SlotState {
    Idle,
    Running {
        port: u16,
        child: Child,
        last_used: Instant,
    },
    Degraded {
        reason: String,
    },
}

pub struct PluginSlot {
    pub spec: LoadedPluginSpec,
    pub plugin_token: String,
    pub host_token: String,
    pub data_dir: PathBuf,
    pub state: Mutex<SlotState>,
    pub restart_count: AtomicU64,
    pub last_exit_code: Mutex<Option<i32>>,
    pub last_error: Mutex<Option<String>>,
    restart_times: Mutex<Vec<Instant>>,
    in_flight: AtomicUsize,
}

/// RAII guard tracking an active proxied or search request against a plugin so
/// `reap_idle` never kills a plugin mid-request.
pub struct InFlightGuard(Arc<PluginSlot>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::Release);
    }
}

impl PluginSlot {
    pub fn acquire_in_flight(self: &Arc<Self>) -> InFlightGuard {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        InFlightGuard(Arc::clone(self))
    }
}

fn exit_status_to_code(status: std::process::ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Some(-sig);
        }
    }
    None
}

impl PluginSlot {
    pub async fn record_exit_status(&self, status: std::process::ExitStatus) {
        *self.last_exit_code.lock().await = exit_status_to_code(status);
    }

    pub async fn status_label(&self) -> &'static str {
        let mut st = self.state.lock().await;
        if let SlotState::Running { child, .. } = &mut *st {
            if let Ok(Some(exit_status)) = child.try_wait() {
                self.record_exit_status(exit_status).await;
                *self.last_error.lock().await = Some(format!("process exited ({exit_status})"));
                *st = SlotState::Idle;
                return "idle";
            }
            return "running";
        }
        match &*st {
            SlotState::Idle => "idle",
            SlotState::Running { .. } => "running",
            SlotState::Degraded { .. } => "degraded",
        }
    }

    pub async fn last_exit_code_snapshot(&self) -> Option<i32> {
        *self.last_exit_code.lock().await
    }

    pub async fn last_error_snapshot(&self) -> Option<String> {
        self.last_error.lock().await.clone()
    }
}

pub struct PluginManager {
    pub slots: Vec<Arc<PluginSlot>>,
    pub host_url: String,
}

fn gen_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

impl PluginManager {
    pub fn empty(host_url: String) -> Arc<Self> {
        Arc::new(Self {
            slots: Vec::new(),
            host_url,
        })
    }

    pub fn from_specs(specs: Vec<LoadedPluginSpec>, host_url: String) -> Arc<Self> {
        let data_root = default_plugin_data_root();
        let mut slots = Vec::with_capacity(specs.len());
        for spec in specs {
            let plugin_token = gen_token();
            let host_token = gen_token();
            let data_dir = data_root.join(&spec.manifest.id);
            let routes_summary: Vec<String> = spec
                .manifest
                .routes
                .iter()
                .map(|r| {
                    if r.allow_override {
                        format!("{} (OVERRIDE)", r.path)
                    } else {
                        r.path.clone()
                    }
                })
                .collect();
            tracing::info!(
                plugin = %spec.manifest.id,
                version = %spec.manifest.version,
                sha256 = spec.binary_sha256.as_deref().unwrap_or("path"),
                activation = ?spec.manifest.activation,
                routes = ?routes_summary,
                "loaded diting plugin"
            );
            slots.push(Arc::new(PluginSlot {
                spec,
                plugin_token,
                host_token,
                data_dir,
                state: Mutex::new(SlotState::Idle),
                restart_count: AtomicU64::new(0),
                last_exit_code: Mutex::new(None),
                last_error: Mutex::new(None),
                restart_times: Mutex::new(Vec::new()),
                in_flight: AtomicUsize::new(0),
            }));
        }
        Arc::new(Self { slots, host_url })
    }

    pub fn is_valid_host_token(&self, token: &str) -> bool {
        !token.is_empty()
            && self
                .slots
                .iter()
                .any(|s| crate::auth::token_eq(&s.host_token, token))
    }

    pub fn match_route(&self, method: &str, path: &str) -> Option<(Arc<PluginSlot>, PluginRoute)> {
        for slot in &self.slots {
            for route in &slot.spec.manifest.routes {
                if route_matches(route, method, path) {
                    return Some((slot.clone(), route.clone()));
                }
            }
        }
        None
    }

    pub fn find_search_provider(&self, provider: &str) -> Option<Arc<PluginSlot>> {
        self.slots
            .iter()
            .find(|s| {
                s.spec
                    .manifest
                    .search_providers
                    .iter()
                    .any(|p| p == provider)
            })
            .cloned()
    }

    pub async fn start_eager(self: &Arc<Self>) {
        for slot in &self.slots {
            if slot.spec.manifest.activation == ActivationMode::Eager {
                if let Err(err) = self.ensure_running(slot).await {
                    tracing::error!(
                        plugin = %slot.spec.manifest.id,
                        error = %err,
                        "eager plugin failed to start"
                    );
                }
            }
        }
        if self
            .slots
            .iter()
            .any(|s| s.spec.manifest.activation == ActivationMode::OnDemand)
        {
            let mgr = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(30));
                loop {
                    tick.tick().await;
                    mgr.reap_idle().await;
                }
            });
        }
    }

    pub async fn ensure_running(&self, slot: &Arc<PluginSlot>) -> Result<u16, String> {
        let mut st = slot.state.lock().await;
        let mut was_crash_restart = false;
        match &mut *st {
            SlotState::Running {
                port,
                child,
                last_used,
            } => match child.try_wait() {
                Ok(None) => {
                    *last_used = Instant::now();
                    return Ok(*port);
                }
                Ok(Some(exit_status)) => {
                    tracing::warn!(
                        plugin = %slot.spec.manifest.id,
                        status = %exit_status,
                        "plugin process exited unexpectedly; restarting"
                    );
                    slot.record_exit_status(exit_status).await;
                    *slot.last_error.lock().await = Some(format!("process exited ({exit_status})"));
                    was_crash_restart = true;
                    *st = SlotState::Idle;
                }
                Err(_) => {
                    was_crash_restart = true;
                    *st = SlotState::Idle;
                }
            },
            SlotState::Degraded { reason } => {
                return Err(reason.clone());
            }
            SlotState::Idle => {}
        }

        {
            let mut times = slot.restart_times.lock().await;
            let now = Instant::now();
            times.retain(|t| now.duration_since(*t).as_secs() < MAX_RESTARTS_WINDOW_SECS);
            if times.len() >= MAX_RESTARTS_IN_WINDOW {
                let reason = format!(
                    "exceeded {} spawn attempts in {}s",
                    MAX_RESTARTS_IN_WINDOW, MAX_RESTARTS_WINDOW_SECS
                );
                *slot.last_error.lock().await = Some(reason.clone());
                *st = SlotState::Degraded {
                    reason: reason.clone(),
                };
                return Err(reason);
            }
            times.push(now);
        }
        if was_crash_restart {
            slot.restart_count.fetch_add(1, Ordering::Relaxed);
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("allocate plugin port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("plugin port addr: {e}"))?
            .port();
        drop(listener);

        let _ = std::fs::create_dir_all(&slot.data_dir);

        // Re-verify local binary containment (fail-closed) and digest at spawn
        // time on a blocking worker thread to close TOCTOU symlink/binary-swap
        // windows without stalling the Tokio async executor.
        let spawn_cmd = if slot.spec.command_is_local {
            let Some(canon_cmd) = super::manifest::path_stays_within_dir_strict(
                &slot.spec.dir,
                &slot.spec.resolved_command,
            ) else {
                let msg = format!(
                    "plugin '{}': command '{}' missing or escaped plugin directory before spawn",
                    slot.spec.manifest.id,
                    slot.spec.resolved_command.display()
                );
                *slot.last_error.lock().await = Some(msg.clone());
                return Err(msg);
            };
            if let Some(ref expected_hex) = slot.spec.binary_sha256_full {
                let hash_path = canon_cmd.clone();
                let hashed = tokio::task::spawn_blocking(move || {
                    super::manifest::sha256_regular_hex(&hash_path)
                })
                .await
                .map_err(|e| format!("plugin hash task failed: {e}"))?;
                match hashed {
                    Ok(actual) if actual == *expected_hex => {}
                    Ok(_) => {
                        let msg = format!(
                            "plugin '{}': binary digest changed since discovery",
                            slot.spec.manifest.id
                        );
                        *slot.last_error.lock().await = Some(msg.clone());
                        return Err(msg);
                    }
                    Err(e) => {
                        let msg = format!(
                            "plugin '{}': failed to verify binary before spawn: {e}",
                            slot.spec.manifest.id
                        );
                        *slot.last_error.lock().await = Some(msg.clone());
                        return Err(msg);
                    }
                }
            }
            canon_cmd
        } else {
            slot.spec.resolved_command.clone()
        };

        // Clear the host environment before spawning so master secrets
        // (`DITING_TOKEN`, `DITING_PROXY` credentials, cloud keys, etc.) never
        // leak into out-of-process plugins. Re-pass only a minimal safe allowlist.
        let mut cmd = Command::new(&spawn_cmd);
        cmd.env_clear();
        for key in SAFE_ENV_ALLOWLIST {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
        cmd.args(&slot.spec.manifest.args)
            .current_dir(&slot.spec.dir)
            .env("DITING_PROTOCOL_VERSION", PROTOCOL_VERSION.to_string())
            .env("DITING_PLUGIN_ID", &slot.spec.manifest.id)
            .env("DITING_PLUGIN_BIND", format!("127.0.0.1:{port}"))
            .env("DITING_PLUGIN_TOKEN", &slot.plugin_token)
            .env("DITING_HOST_URL", &self.host_url)
            .env("DITING_HOST_TOKEN", &slot.host_token)
            .env("DITING_DATA_DIR", &slot.data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let msg = format!(
                    "spawn plugin '{}' ({}): {e}",
                    slot.spec.manifest.id,
                    slot.spec.resolved_command.display()
                );
                *slot.last_error.lock().await = Some(msg.clone());
                return Err(msg);
            }
        };

        if let Some(stderr) = child.stderr.take() {
            let pid = slot.spec.manifest.id.clone();
            tokio::spawn(async move {
                drain_bounded_stderr(pid, stderr).await;
            });
        }

        let startup_ms = slot
            .spec
            .manifest
            .startup_timeout_ms
            .min(super::manifest::MAX_STARTUP_TIMEOUT_MS);
        let now0 = Instant::now();
        let deadline = now0
            .checked_add(Duration::from_millis(startup_ms))
            .unwrap_or(now0);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                slot.record_exit_status(status).await;
                let msg = format!(
                    "plugin '{}' exited during startup ({status})",
                    slot.spec.manifest.id
                );
                *slot.last_error.lock().await = Some(msg.clone());
                return Err(msg);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero()
                && tokio::time::timeout(
                    remaining,
                    probe_health(port, &slot.plugin_token, &slot.spec.manifest.id),
                )
                .await
                .unwrap_or(false)
            {
                *slot.last_error.lock().await = None;
                *st = SlotState::Running {
                    port,
                    child,
                    last_used: Instant::now(),
                };
                return Ok(port);
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                if let Ok(status) = child.wait().await {
                    slot.record_exit_status(status).await;
                }
                let msg = format!(
                    "plugin '{}' did not become healthy within {}ms",
                    slot.spec.manifest.id, slot.spec.manifest.startup_timeout_ms
                );
                *slot.last_error.lock().await = Some(msg.clone());
                return Err(msg);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn reap_idle(&self) {
        let now = Instant::now();
        for slot in &self.slots {
            if slot.spec.manifest.activation != ActivationMode::OnDemand {
                continue;
            }
            if slot.in_flight.load(Ordering::Acquire) > 0 {
                continue;
            }
            let idle_limit = Duration::from_secs(slot.spec.manifest.idle_timeout_secs);
            let mut st = slot.state.lock().await;
            let should_stop = slot.in_flight.load(Ordering::Acquire) == 0
                && matches!(
                    &*st,
                    SlotState::Running { last_used, .. } if now.duration_since(*last_used) >= idle_limit
                );
            if should_stop {
                if let SlotState::Running { port, child, .. } =
                    std::mem::replace(&mut *st, SlotState::Idle)
                {
                    // Reset spawn-window budget on clean idle reap so repeated
                    // normal on-demand cold starts within 60s are never counted
                    // as crashes.
                    slot.restart_times.lock().await.clear();
                    drop(st);
                    tracing::info!(plugin = %slot.spec.manifest.id, "stopping idle on-demand plugin");
                    if let Some(status) = stop_child(port, &slot.plugin_token, child).await {
                        slot.record_exit_status(status).await;
                    }
                }
            }
        }
    }

    pub async fn shutdown_all(&self) {
        for slot in &self.slots {
            let taken = {
                let mut st = slot.state.lock().await;
                std::mem::replace(&mut *st, SlotState::Idle)
            };
            if let SlotState::Running { port, child, .. } = taken {
                if let Some(status) = stop_child(port, &slot.plugin_token, child).await {
                    slot.record_exit_status(status).await;
                }
            }
        }
    }
}

/// Drain plugin stderr in bounded chunks so a plugin flooding non-newline
/// bytes cannot grow a host line buffer without bound (OOM DoS).
async fn drain_bounded_stderr(pid: String, stderr: tokio::process::ChildStderr) {
    const MAX_LINE_BYTES: usize = 8 * 1024;
    let mut reader = BufReader::new(stderr);
    let mut chunk = [0u8; 4096];
    let mut line_buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => {
                if !line_buf.is_empty() {
                    let s = String::from_utf8_lossy(&line_buf);
                    let suffix = if truncated { "…[truncated]" } else { "" };
                    tracing::info!(target: "diting_plugin", "[plugin:{pid}] {s}{suffix}");
                }
                break;
            }
            Ok(n) => {
                for &b in &chunk[..n] {
                    if b == b'\n' {
                        let s = String::from_utf8_lossy(&line_buf);
                        let trimmed = s.trim_end_matches('\r');
                        let suffix = if truncated { "…[truncated]" } else { "" };
                        tracing::info!(target: "diting_plugin", "[plugin:{pid}] {trimmed}{suffix}");
                        line_buf.clear();
                        truncated = false;
                    } else if line_buf.len() < MAX_LINE_BYTES {
                        line_buf.push(b);
                    } else {
                        truncated = true;
                    }
                }
            }
            Err(_) => break,
        }
    }
}

async fn probe_health(port: u16, token: &str, expected_id: &str) -> bool {
    let Ok(Ok(stream)) = tokio::time::timeout(
        Duration::from_millis(500),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    else {
        return false;
    };
    let io = TokioIo::new(stream);
    let Ok(Ok((mut sender, conn))) = tokio::time::timeout(
        Duration::from_millis(500),
        hyper::client::conn::http1::handshake(io),
    )
    .await
    else {
        return false;
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let Ok(req) = Request::builder()
        .method("GET")
        .uri("/_plugin/health")
        .header("host", format!("127.0.0.1:{port}"))
        .header(HDR_PLUGIN_TOKEN, token)
        .body(Empty::<Bytes>::new())
    else {
        return false;
    };
    let Ok(Ok(resp)) =
        tokio::time::timeout(Duration::from_millis(500), sender.send_request(req)).await
    else {
        return false;
    };
    if !resp.status().is_success() {
        return false;
    }
    const MAX_HEALTH_BODY_BYTES: usize = 64 * 1024;
    let Ok(Ok(collected)) = tokio::time::timeout(
        Duration::from_millis(500),
        Limited::new(resp.into_body(), MAX_HEALTH_BODY_BYTES).collect(),
    )
    .await
    else {
        return false;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&collected.to_bytes()) else {
        return false;
    };
    if v.get("ok").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    // Require explicit matching plugin id so a port-squatting listener omitting
    // `id` cannot pass health verification.
    if v.get("id").and_then(Value::as_str) != Some(expected_id) {
        return false;
    }
    true
}

async fn stop_child(port: u16, token: &str, mut child: Child) -> Option<std::process::ExitStatus> {
    // Never send `X-Diting-Plugin-Token` to `127.0.0.1:{port}` if the child
    // already exited and another local process may have reused the port.
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    if let Ok(Ok(stream)) = tokio::time::timeout(
        Duration::from_millis(500),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    {
        let io = TokioIo::new(stream);
        if let Ok(Ok((mut sender, conn))) = tokio::time::timeout(
            Duration::from_millis(500),
            hyper::client::conn::http1::handshake(io),
        )
        .await
        {
            tokio::spawn(async move {
                let _ = conn.await;
            });
            if let Ok(req) = Request::builder()
                .method("POST")
                .uri("/_plugin/shutdown")
                .header("host", format!("127.0.0.1:{port}"))
                .header(HDR_PLUGIN_TOKEN, token)
                .body(Empty::<Bytes>::new())
            {
                let _ =
                    tokio::time::timeout(Duration::from_secs(1), sender.send_request(req)).await;
            }
        }
    }
    match tokio::time::timeout(Duration::from_secs(3), child.wait()).await {
        Ok(res) => res.ok(),
        Err(_) => {
            let _ = child.kill().await;
            child.wait().await.ok()
        }
    }
}
