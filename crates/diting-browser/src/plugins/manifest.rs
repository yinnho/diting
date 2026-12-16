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
pub const MAX_STARTUP_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 300;
pub const MAX_IDLE_TIMEOUT_SECS: u64 = 86_400;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_BINARY_HASH_BYTES: u64 = 256 * 1024 * 1024;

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
    pub command_is_local: bool,
    pub binary_sha256: Option<String>,
    pub binary_sha256_full: Option<String>,
    pub readme_path: Option<PathBuf>,
}

/// Core routes that no plugin may ever claim or override.
pub fn is_reserved_path(path: &str) -> bool {
    let p = path.trim_end_matches('/');
    let p = if p.is_empty() { "/" } else { p };
    matches!(
        p,
        "/" | "/status" | "/health" | "/doctor" | "/engines" | "/plugins" | "/json"
    ) || p.starts_with("/plugins/")
        || p.starts_with("/json/")
        || p.starts_with("/devtools/")
        || p == "/devtools"
        || p.starts_with("/wd/")
        || p == "/wd"
        || p.starts_with("/_plugin/")
        || p == "/_plugin"
}

/// Built-in non-reserved Diting routes. Wrapping any of these requires explicit
/// `"override": true` in `plugin.json` so a plugin can never hijack native
/// endpoints (`/fetch`, `/search`, `/session/*`, `/flow/run`, `/video`, etc.)
/// by accident.
const BUILTIN_EXACT_ROUTES: &[&str] = &[
    "/live",
    "/live.html",
    "/open",
    "/fetch",
    "/click",
    "/eval",
    "/search",
    "/download",
    "/v1/scrape",
    "/v1/search",
    "/v1/map",
    "/v2/scrape",
    "/v2/search",
    "/v2/map",
    "/flow/run",
    "/import/curl",
    "/sessions",
    "/accounts",
    "/render",
    "/render_markdown",
    "/screenshot",
    "/video",
    "/pdf",
];

const BUILTIN_PREFIX_FAMILIES: &[&str] = &["/session", "/accounts", "/account"];

pub fn overlaps_builtin_route(route: &PluginRoute) -> Option<&'static str> {
    for &exact in BUILTIN_EXACT_ROUTES {
        if route_matches_path(route, exact) {
            return Some(exact);
        }
    }
    for &fam in BUILTIN_PREFIX_FAMILIES {
        let probe = format!("{fam}/_probe");
        if route.path == fam
            || route
                .path
                .strip_prefix(fam)
                .is_some_and(|rest| rest.starts_with('/'))
            || route_matches_path(route, fam)
            || route_matches_path(route, &probe)
        {
            return Some(fam);
        }
    }
    None
}

/// Built-in native search engines compiled into Diting core. `search` is a
/// first-class native verb of the Diting information engine; plugins may only
/// register *additive* custom providers and may never shadow native engines.
const BUILTIN_SEARCH_ENGINES: &[&str] = &[
    "arxiv",
    "baidu",
    "baidu_images",
    "bing",
    "bing_images",
    "bing_news",
    "duckduckgo",
    "github",
    "hn",
    "hongguo",
    "huggingface",
    "mdn",
    "meilisearch",
    "npm",
    "openalex",
    "pypi",
    "rubygems",
    "sogou",
    "sogou_wechat",
    "stackexchange",
    "wikipedia",
];

pub fn is_builtin_search_engine(name: &str) -> bool {
    BUILTIN_SEARCH_ENGINES
        .iter()
        .any(|b| b.eq_ignore_ascii_case(name))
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

/// Verify that `candidate` (once symlinks are resolved) stays inside `dir`.
/// When `candidate` does not exist yet on disk (unit tests validating synthetic
/// manifests), walks up to the nearest existing ancestor so an intermediate
/// symlink escaping `dir` still fails closed.
pub(crate) fn path_stays_within_dir(dir: &Path, candidate: &Path) -> bool {
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return true;
    };
    if let Ok(meta) = std::fs::symlink_metadata(candidate) {
        if meta.file_type().is_symlink() {
            return std::fs::canonicalize(candidate)
                .map(|c| c.starts_with(&canon_dir))
                .unwrap_or(false);
        }
    }
    if let Ok(canon_target) = std::fs::canonicalize(candidate) {
        return canon_target.starts_with(&canon_dir);
    }
    // Target does not exist yet: walk up to nearest existing ancestor and
    // verify it stays inside `canon_dir` (blocks intermediate symlink escapes).
    let mut cur = candidate.parent();
    while let Some(anc) = cur {
        if anc.exists() {
            return std::fs::canonicalize(anc)
                .map(|c| c.starts_with(&canon_dir))
                .unwrap_or(false);
        }
        cur = anc.parent();
    }
    false
}

/// Fail-closed runtime containment check: both `dir` and `candidate` must exist
/// and canonicalize cleanly with `canon_target` inside `canon_dir`. Returns the
/// canonical target path so callers open/spawn it without symlink TOCTOU.
pub(crate) fn path_stays_within_dir_strict(dir: &Path, candidate: &Path) -> Option<PathBuf> {
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    let canon_target = std::fs::canonicalize(candidate).ok()?;
    if canon_target.starts_with(&canon_dir) {
        Some(canon_target)
    } else {
        None
    }
}

/// Open a regular file without following a final symlink component (on Unix)
/// and read at most `max_bytes`, rejecting FIFOs/devices/oversized files.
pub(crate) fn bounded_read_regular(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{} exceeds max size ({} > {max_bytes})",
            path.display(),
            meta.len()
        ));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("{} exceeded max size {max_bytes}", path.display()));
    }
    Ok(buf)
}

pub(crate) fn sha256_regular_hex(path: &Path) -> Result<String, String> {
    let bytes = bounded_read_regular(path, MAX_BINARY_HASH_BYTES)?;
    let digest = Sha256::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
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

fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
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
    if let Some(min_ver) = &manifest.min_diting_version {
        if !min_ver.trim().is_empty() {
            let Some(required) = parse_semver_triplet(min_ver) else {
                return Err(format!(
                    "plugin '{}': invalid min_diting_version '{}' (expected MAJOR.MINOR.PATCH)",
                    manifest.id, min_ver
                ));
            };
            let host_ver = env!("CARGO_PKG_VERSION");
            if let Some(host) = parse_semver_triplet(host_ver) {
                if host < required {
                    return Err(format!(
                        "plugin '{}' requires diting >= {}, current host is {}",
                        manifest.id, min_ver, host_ver
                    ));
                }
            }
        }
    }
    if manifest.command.trim().is_empty() {
        return Err(format!("plugin '{}': empty command", manifest.id));
    }
    let (cmd_path, command_is_local) =
        if manifest.command.contains('/') || manifest.command.contains('\\') {
            if has_parent_traversal(&manifest.command) {
                return Err(format!(
                    "plugin '{}': command '{}' must not escape plugin directory",
                    manifest.id, manifest.command
                ));
            }
            let joined = dir.join(&manifest.command);
            if !path_stays_within_dir(dir, &joined) {
                return Err(format!(
                    "plugin '{}': command '{}' resolves outside plugin directory",
                    manifest.id, manifest.command
                ));
            }
            (joined, true)
        } else {
            let local = dir.join(&manifest.command);
            if std::fs::symlink_metadata(&local).is_ok() {
                if !path_stays_within_dir(dir, &local) {
                    return Err(format!(
                        "plugin '{}': command '{}' resolves outside plugin directory",
                        manifest.id, manifest.command
                    ));
                }
                if local.is_file() {
                    (local, true)
                } else {
                    (PathBuf::from(&manifest.command), false)
                }
            } else {
                (PathBuf::from(&manifest.command), false)
            }
        };
    let binary_sha256_full = if command_is_local {
        sha256_regular_hex(&cmd_path).ok()
    } else {
        None
    };
    let binary_sha256 = binary_sha256_full.as_ref().map(|h| h[..12].to_string());

    if manifest.startup_timeout_ms == 0 {
        manifest.startup_timeout_ms = DEFAULT_STARTUP_TIMEOUT_MS;
    } else if manifest.startup_timeout_ms > MAX_STARTUP_TIMEOUT_MS {
        return Err(format!(
            "plugin '{}': startup_timeout_ms {} exceeds max {}",
            manifest.id, manifest.startup_timeout_ms, MAX_STARTUP_TIMEOUT_MS
        ));
    }
    if manifest.idle_timeout_secs == 0 {
        manifest.idle_timeout_secs = DEFAULT_IDLE_TIMEOUT_SECS;
    } else if manifest.idle_timeout_secs > MAX_IDLE_TIMEOUT_SECS {
        manifest.idle_timeout_secs = MAX_IDLE_TIMEOUT_SECS;
    }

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
        for reserved_probe in [
            "/status",
            "/health",
            "/doctor",
            "/engines",
            "/plugins",
            "/json/version",
            "/devtools/browser",
            "/wd/hub",
            "/_plugin/health",
        ] {
            if route_matches_path(route, reserved_probe) {
                return Err(format!(
                    "plugin '{}': route '{}' overlaps reserved core route '{}'",
                    manifest.id, route.path, reserved_probe
                ));
            }
        }
        if !route.allow_override {
            if let Some(builtin) = overlaps_builtin_route(route) {
                return Err(format!(
                    "plugin '{}': route '{}' overlaps built-in Diting route '{}' (set \"override\": true explicitly if wrapping is intended)",
                    manifest.id, route.path, builtin
                ));
            }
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

    let mut seen_providers = HashSet::new();
    for provider in &manifest.search_providers {
        if !is_valid_plugin_id(provider) {
            return Err(format!(
                "plugin '{}': invalid search_provider identifier '{}'",
                manifest.id, provider
            ));
        }
        if is_builtin_search_engine(provider) {
            return Err(format!(
                "plugin '{}': search_provider '{}' is a built-in native Diting engine and cannot be claimed by a plugin",
                manifest.id, provider
            ));
        }
        if !seen_providers.insert(provider.clone()) {
            return Err(format!(
                "plugin '{}': duplicate search_provider '{}'",
                manifest.id, provider
            ));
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
            let joined = dir.join(rel);
            if !path_stays_within_dir(dir, &joined) {
                return Err(format!(
                    "plugin '{}': docs.readme '{}' resolves outside plugin directory",
                    manifest.id, rel
                ));
            }
            Some(joined)
        }
        _ => None,
    };

    Ok(LoadedPluginSpec {
        manifest,
        dir: dir.to_path_buf(),
        resolved_command: cmd_path,
        command_is_local,
        binary_sha256,
        binary_sha256_full,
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
        let raw_bytes = bounded_read_regular(&manifest_path, MAX_MANIFEST_BYTES)?;
        let raw = String::from_utf8(raw_bytes)
            .map_err(|e| format!("read {}: invalid UTF-8 ({e})", manifest_path.display()))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
        let spec = validate_manifest(manifest, &dir, Some(&dir_name))?;
        if spec.command_is_local && spec.binary_sha256_full.is_none() {
            return Err(format!(
                "plugin '{}': local command '{}' must be an existing non-symlink regular file within size cap",
                spec.manifest.id,
                spec.resolved_command.display()
            ));
        }
        specs.push(spec);
    }
    detect_conflicts(&specs)?;
    Ok(specs)
}
