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
use std::sync::{Arc, OnceLock};

pub use proxy::{plugin_docs_handler, plugins_list_handler, proxy_middleware};
pub use supervisor::PluginManager;

static GLOBAL_PLUGINS: OnceLock<Arc<PluginManager>> = OnceLock::new();

pub fn global_plugins() -> Option<&'static Arc<PluginManager>> {
    GLOBAL_PLUGINS.get()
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
