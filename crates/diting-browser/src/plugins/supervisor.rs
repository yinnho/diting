//! Out-of-process plugin lifecycle supervisor: eager/on-demand spawning,
//! health polling, idle reaping, crash backoff, and graceful shutdown.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::Request;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncBufReadExt, BufReader};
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
    restart_times: Mutex<Vec<Instant>>,
}

impl PluginSlot {
    pub async fn status_label(&self) -> &'static str {
        let mut st = self.state.lock().await;
        if let SlotState::Running { child, .. } = &mut *st {
            if let Ok(Some(_)) = child.try_wait() {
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
}

pub struct PluginManager {
    pub slots: Vec<Arc<PluginSlot>>,
    pub host_url: String,
    host_tokens: HashSet<String>,
}

fn gen_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

impl PluginManager {
    pub fn empty(host_url: String) -> Arc<Self> {
        Arc::new(Self {
            slots: Vec::new(),
            host_url,
            host_tokens: HashSet::new(),
        })
    }

    pub fn from_specs(specs: Vec<LoadedPluginSpec>, host_url: String) -> Arc<Self> {
        let data_root = default_plugin_data_root();
        let mut slots = Vec::with_capacity(specs.len());
        let mut host_tokens = HashSet::with_capacity(specs.len());
        for spec in specs {
            let plugin_token = gen_token();
            let host_token = gen_token();
            host_tokens.insert(host_token.clone());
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
                restart_times: Mutex::new(Vec::new()),
            }));
        }
        Arc::new(Self {
            slots,
            host_url,
            host_tokens,
        })
    }

    pub fn is_valid_host_token(&self, token: &str) -> bool {
        !token.is_empty() && self.host_tokens.contains(token)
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
        match &mut *st {
            SlotState::Running {
                port,
                child,
                last_used,
            } => {
                if child.try_wait().ok().flatten().is_none() {
                    *last_used = Instant::now();
                    return Ok(*port);
                }
                tracing::warn!(plugin = %slot.spec.manifest.id, "plugin process exited; restarting");
                *st = SlotState::Idle;
            }
            SlotState::Degraded { reason } => {
                return Err(reason.clone());
            }
            SlotState::Idle => {}
        }

        if slot.spec.manifest.activation == ActivationMode::Eager {
            let mut times = slot.restart_times.lock().await;
            let now = Instant::now();
            times.retain(|t| now.duration_since(*t).as_secs() < MAX_RESTARTS_WINDOW_SECS);
            if times.len() >= MAX_RESTARTS_IN_WINDOW {
                let reason = format!(
                    "exceeded {} restarts in {}s",
                    MAX_RESTARTS_IN_WINDOW, MAX_RESTARTS_WINDOW_SECS
                );
                *st = SlotState::Degraded {
                    reason: reason.clone(),
                };
                return Err(reason);
            }
            times.push(now);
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

        let mut cmd = Command::new(&slot.spec.resolved_command);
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

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "spawn plugin '{}' ({}): {e}",
                slot.spec.manifest.id,
                slot.spec.resolved_command.display()
            )
        })?;

        if let Some(stderr) = child.stderr.take() {
            let pid = slot.spec.manifest.id.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::info!(target: "diting_plugin", "[plugin:{pid}] {line}");
                }
            });
        }

        let deadline =
            Instant::now() + Duration::from_millis(slot.spec.manifest.startup_timeout_ms);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "plugin '{}' exited during startup ({status})",
                    slot.spec.manifest.id
                ));
            }
            if probe_health(port, &slot.plugin_token).await {
                *st = SlotState::Running {
                    port,
                    child,
                    last_used: Instant::now(),
                };
                return Ok(port);
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                return Err(format!(
                    "plugin '{}' did not become healthy within {}ms",
                    slot.spec.manifest.id, slot.spec.manifest.startup_timeout_ms
                ));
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
            let idle_limit = Duration::from_secs(slot.spec.manifest.idle_timeout_secs);
            let mut st = slot.state.lock().await;
            let should_stop = matches!(
                &*st,
                SlotState::Running { last_used, .. } if now.duration_since(*last_used) >= idle_limit
            );
            if should_stop {
                if let SlotState::Running { port, child, .. } =
                    std::mem::replace(&mut *st, SlotState::Idle)
                {
                    drop(st);
                    tracing::info!(plugin = %slot.spec.manifest.id, "stopping idle on-demand plugin");
                    stop_child(port, &slot.plugin_token, child).await;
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
                stop_child(port, &slot.plugin_token, child).await;
            }
        }
    }
}

async fn probe_health(port: u16, token: &str) -> bool {
    let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await else {
        return false;
    };
    let io = TokioIo::new(stream);
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(io).await else {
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
    matches!(
        tokio::time::timeout(Duration::from_millis(500), sender.send_request(req)).await,
        Ok(Ok(resp)) if resp.status().is_success()
    )
}

async fn stop_child(port: u16, token: &str, mut child: Child) {
    if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
        let io = TokioIo::new(stream);
        if let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(io).await {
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
    if tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}
