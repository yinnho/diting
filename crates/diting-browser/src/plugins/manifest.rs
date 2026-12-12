//! Plugin manifest schema, validation, reserved-route protection, and discovery
//! per `PLUGIN_PROTOCOL.md` (protocol_version = 1).

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
pub const MAX_TIMEOUT_SECS: u64 = 600;
pub const DEFAULT_STARTUP_TIMEOUT_MS: u64 = 5000;
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    Eager,
    #[default]
    OnDemand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMatch {
    #[default]
    Exact,
    Prefix,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginRoute {
    pub path: String,
    #[serde(default = "default_methods")]
    pub methods: Vec<String>,
    #[serde(default, rename = "match")]
    pub match_kind: RouteMatch,
    #[serde(default, rename = "override")]
    pub allow_override: bool,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_methods() -> Vec<String> {
    vec![
        "GET".to_string(),
        "POST".to_string(),
        "PUT".to_string(),
        "DELETE".to_string(),
        "PATCH".to_string(),
    ]
}

fn default_timeout_secs() -> u64 {
    DEFAULT_TIMEOUT_SECS
}

fn default_startup_timeout_ms() -> u64 {
    DEFAULT_STARTUP_TIMEOUT_MS
}

fn default_idle_timeout_secs() -> u64 {
    DEFAULT_IDLE_TIMEOUT_SECS
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginDocs {
    pub readme: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub protocol_version: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub min_diting_version: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub activation: ActivationMode,
    #[serde(default = "default_startup_timeout_ms")]
    pub startup_timeout_ms: u64,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default)]
    pub routes: Vec<PluginRoute>,
    #[serde(default)]
    pub search_providers: Vec<String>,
    #[serde(default)]
    pub docs: PluginDocs,
}

#[derive(Debug, Clone)]
pub struct LoadedPluginSpec {
    pub manifest: PluginManifest,
    pub dir: PathBuf,
    pub resolved_command: PathBuf,
    pub binary_sha256: Option<String>,
    pub readme_path: Option<PathBuf>,
}

/// Core routes that no plugin may ever claim or override.
pub fn is_reserved_path(path: &str) -> bool {
    let p = path.trim_end_matches('/');
    let p = if p.is_empty() { "/" } else { p };
    matches!(
        p,
        "/" | "/status" | "/health" | "/doctor" | "/plugins" | "/json"
    ) || p.starts_with("/plugins/")
        || p.starts_with("/json/")
        || p.starts_with("/devtools/")
        || p == "/devtools"
        || p.starts_with("/wd/")
        || p == "/wd"
        || p.starts_with("/_plugin/")
        || p == "/_plugin"
}

fn is_valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn has_parent_traversal(rel: &str) -> bool {
    Path::new(rel).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

pub fn route_matches_path(route: &PluginRoute, req_path: &str) -> bool {
    match route.match_kind {
        RouteMatch::Exact => req_path == route.path,
        RouteMatch::Prefix => {
            let prefix = route.path.trim_end_matches('/');
            if prefix.is_empty() {
                return true;
            }
            req_path == prefix
                || req_path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        }
    }
}

pub fn route_matches(route: &PluginRoute, method: &str, req_path: &str) -> bool {
    route.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
        && route_matches_path(route, req_path)
}

fn routes_overlap(a: &PluginRoute, b: &PluginRoute) -> bool {
    let method_overlap = a
        .methods
        .iter()
        .any(|ma| b.methods.iter().any(|mb| ma.eq_ignore_ascii_case(mb)));
    if !method_overlap {
        return false;
    }
    route_matches_path(a, &b.path) || route_matches_path(b, &a.path)
}

pub fn validate_manifest(
    mut manifest: PluginManifest,
    dir: &Path,
    expected_dir_name: Option<&str>,
) -> Result<LoadedPluginSpec, String> {
    if manifest.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "unsupported protocol_version {} (expected {PROTOCOL_VERSION})",
            manifest.protocol_version
        ));
    }
    if !is_valid_plugin_id(&manifest.id) {
        return Err(format!("invalid plugin id '{}'", manifest.id));
    }
    if let Some(dir_name) = expected_dir_name {
        if dir_name != manifest.id {
            return Err(format!(
                "plugin id '{}' must match directory name '{}'",
                manifest.id, dir_name
            ));
        }
    }
    if manifest.command.trim().is_empty() {
        return Err(format!("plugin '{}': empty command", manifest.id));
    }
    let cmd_path = if manifest.command.contains('/') || manifest.command.contains('\\') {
        if has_parent_traversal(&manifest.command) {
            return Err(format!(
                "plugin '{}': command '{}' must not escape plugin directory",
                manifest.id, manifest.command
            ));
        }
        dir.join(&manifest.command)
    } else {
        let local = dir.join(&manifest.command);
        if local.is_file() {
            local
        } else {
            PathBuf::from(&manifest.command)
        }
    };
    let binary_sha256 = std::fs::read(&cmd_path).ok().map(|bytes| {
        let digest = Sha256::digest(&bytes);
        digest[..6].iter().map(|b| format!("{b:02x}")).collect()
    });

    for route in &mut manifest.routes {
        if !route.path.starts_with('/') {
            return Err(format!(
                "plugin '{}': route path '{}' must start with '/'",
                manifest.id, route.path
            ));
        }
        if is_reserved_path(&route.path) {
            return Err(format!(
                "plugin '{}': route '{}' is reserved by diting core",
                manifest.id, route.path
            ));
        }
        if route.match_kind == RouteMatch::Prefix && route.path == "/" {
            return Err(format!(
                "plugin '{}': prefix route '/' is not allowed",
                manifest.id
            ));
        }
        if route.timeout_secs == 0 {
            route.timeout_secs = DEFAULT_TIMEOUT_SECS;
        } else if route.timeout_secs > MAX_TIMEOUT_SECS {
            return Err(format!(
                "plugin '{}': route '{}' timeout_secs {} exceeds max {}",
                manifest.id, route.path, route.timeout_secs, MAX_TIMEOUT_SECS
            ));
        }
        for m in &mut route.methods {
            *m = m.to_ascii_uppercase();
        }
    }

    let readme_path = match &manifest.docs.readme {
        Some(rel) if !rel.trim().is_empty() => {
            if has_parent_traversal(rel) {
                return Err(format!(
                    "plugin '{}': docs.readme '{}' must not escape plugin directory",
                    manifest.id, rel
                ));
            }
            Some(dir.join(rel))
        }
        _ => None,
    };

    Ok(LoadedPluginSpec {
        manifest,
        dir: dir.to_path_buf(),
        resolved_command: cmd_path,
        binary_sha256,
        readme_path,
    })
}

pub fn detect_conflicts(specs: &[LoadedPluginSpec]) -> Result<(), String> {
    for (i, a) in specs.iter().enumerate() {
        for b in specs.iter().skip(i + 1) {
            if a.manifest.id == b.manifest.id {
                return Err(format!("duplicate plugin id '{}'", a.manifest.id));
            }
            for ra in &a.manifest.routes {
                for rb in &b.manifest.routes {
                    if routes_overlap(ra, rb) {
                        return Err(format!(
                            "route conflict between plugins '{}' ({}) and '{}' ({})",
                            a.manifest.id, ra.path, b.manifest.id, rb.path
                        ));
                    }
                }
            }
            for pa in &a.manifest.search_providers {
                if b.manifest.search_providers.iter().any(|pb| pb == pa) {
                    return Err(format!(
                        "search provider '{}' claimed by both '{}' and '{}'",
                        pa, a.manifest.id, b.manifest.id
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn default_plugins_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DITING_PLUGINS_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".diting").join("plugins")
}

pub fn default_plugin_data_root() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".diting").join("plugin-data")
}

pub fn discover_plugins(
    root: &Path,
    allowlist: Option<&HashSet<String>>,
) -> Result<Vec<LoadedPluginSpec>, String> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<_> = std::fs::read_dir(root)
        .map_err(|e| format!("read plugins dir {}: {e}", root.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .collect();
    entries.sort_by_key(|e| e.file_name());

    let mut specs = Vec::new();
    for entry in entries {
        let dir = entry.path();
        let manifest_path = dir.join("plugin.json");
        if !manifest_path.is_file() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        if let Some(allow) = allowlist {
            if !allow.contains(&dir_name) {
                continue;
            }
        }
        let raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
        let spec = validate_manifest(manifest, &dir, Some(&dir_name))?;
        specs.push(spec);
    }
    detect_conflicts(&specs)?;
    Ok(specs)
}
