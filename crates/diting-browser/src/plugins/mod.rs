//! Out-of-process local plugin host (`PLUGIN_PROTOCOL.md`, v1).
//!
//! Zero plugins load by default; when `plugin.json` manifests are present under
//! `~/.diting/plugins/` (or `DITING_PLUGINS_DIR`), they are validated, logged
//! transparently at startup, and exposed via streaming loopback HTTP proxying.

pub mod manifest;
pub mod proxy;
pub mod supervisor;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

pub use proxy::{plugin_docs_handler, plugins_list_handler, proxy_middleware};
pub use supervisor::PluginManager;

static GLOBAL_PLUGINS: OnceLock<Arc<PluginManager>> = OnceLock::new();

pub fn global_plugins() -> Option<&'static Arc<PluginManager>> {
    GLOBAL_PLUGINS.get()
}

/// Normalize a bound listener socket address into a connectable loopback URL
/// for local plugin subprocesses (wildcard IPv4/IPv6 binds resolve to
/// localhost so Windows and loopback guards connect cleanly).
pub fn loopback_host_url(addr: SocketAddr) -> String {
    let connect_ip = match addr.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    format!("http://{}", SocketAddr::new(connect_ip, addr.port()))
}

fn plugins_disabled_by_env() -> bool {
    std::env::var("DITING_NO_PLUGINS")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
}

fn allowlist_from_env() -> Option<HashSet<String>> {
    let raw = std::env::var("DITING_PLUGINS_ALLOW").ok()?;
    let set: HashSet<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if set.is_empty() {
        None
    } else {
        Some(set)
    }
}

/// Discover and validate plugins for this host instance. Fails fast on invalid
/// manifests or route conflicts so misconfigurations are never silently hidden.
pub fn init_plugins(host_url: String) -> Result<Arc<PluginManager>, String> {
    let mgr = if plugins_disabled_by_env() {
        tracing::info!("plugins disabled via DITING_NO_PLUGINS=1");
        PluginManager::empty(host_url)
    } else {
        let root = manifest::default_plugins_dir();
        let allow = allowlist_from_env();
        let specs = manifest::discover_plugins(&root, allow.as_ref())?;
        PluginManager::from_specs(specs, host_url)
    };
    let _ = GLOBAL_PLUGINS.set(mgr.clone());
    Ok(mgr)
}
