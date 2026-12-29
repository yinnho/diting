use std::path::PathBuf;
use std::sync::Arc;

use diting::diting_net::{CookieJar, HttpCache};

// Runtime knobs (DITING_* env) moved into the engine with the
// workspace split — the engine reads its own knobs (ARCHITECTURE.md §2 R2).
// Re-exported here so product call sites (`crate::config::…`) are unchanged;
// single implementation lives in diting::env_knobs.
pub use diting::env_knobs::{
    ProxySource, app_data_dir, ephemeral, js_stack_mb, proxy_from_env, resolve_proxy,
    should_auto_proxy, standard_proxy_env,
};
// Test-only re-export (parity with the pre-split `#[cfg(test)]` visibility):
// product tests hold the lock when flipping DITING_EPHEMERAL.
#[cfg(test)]
pub use diting::env_knobs::EPHEMERAL_ENV_LOCK;

/// Whether the instance consults `robots.txt` (`DITING_HONOR_ROBOTS=1|true|yes|on`).
pub fn honor_robots() -> bool {
    diting::env_knobs::parse_env_bool(std::env::var("DITING_HONOR_ROBOTS").ok().as_deref(), false)
}

/// Whether the operator opted out of the DNS-rebinding / cross-site host guard
/// (`DITING_ALLOW_ANY_HOST=1|true|yes|on`).
pub fn allow_any_host() -> bool {
    diting::env_knobs::parse_env_bool(
        std::env::var("DITING_ALLOW_ANY_HOST").ok().as_deref(),
        false,
    )
}

/// Whether the local SQLite store is enabled (`DITING_STORE`, default `true`).
pub fn store_enabled() -> bool {
    diting::env_knobs::parse_env_bool(std::env::var("DITING_STORE").ok().as_deref(), true)
}

/// Explicit SQLite DB path override (`DITING_STORE_PATH`), if set and non-empty.
pub fn store_path_override() -> Option<PathBuf> {
    std::env::var("DITING_STORE_PATH")
        .ok()
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// Current user's home directory (`HOME`, falling back to `USERPROFILE`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// How serve-start session restore behaves (`DITING_RESTORE_SESSIONS`,
/// case-insensitive, trimmed):
/// - unset / `1` / `true` / `yes` / `on` / `all` → [`EagerRestoreMode::All`]
/// - `0` / `false` / `no` / `off` → [`EagerRestoreMode::Off`]
/// - `skip-keepalive` / `non-keepalive` / `no-keepalive` → [`EagerRestoreMode::SkipKeepalive`]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EagerRestoreMode {
    All,
    Off,
    SkipKeepalive,
}

pub(crate) fn eager_restore_mode() -> EagerRestoreMode {
    match std::env::var("DITING_RESTORE_SESSIONS")
        .ok()
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("1") | Some("true") | Some("yes") | Some("on") | Some("all") => {
            EagerRestoreMode::All
        }
        Some("0") | Some("false") | Some("no") | Some("off") => EagerRestoreMode::Off,
        Some("skip-keepalive") | Some("non-keepalive") | Some("no-keepalive") => {
            EagerRestoreMode::SkipKeepalive
        }
        Some(other) => {
            tracing::warn!(
                value = other,
                "unknown DITING_RESTORE_SESSIONS — treating as all (want 0|off|skip-keepalive|all)"
            );
            EagerRestoreMode::All
        }
    }
}

/// Configuration for launching a Browser instance.
#[derive(Default)]
pub struct BrowserConfig {
    /// Proxy URL (e.g., "socks5://127.0.0.1:1080")
    pub proxy: Option<String>,
    /// Optional CDP `proxyBypassList` (comma/semicolon-separated host rules)
    pub proxy_bypass_list: Option<String>,
    /// Enable stealth mode (fingerprint spoofing)
    pub stealth: bool,
    /// Custom User-Agent string
    pub user_agent: Option<String>,
    /// Directory for persistent cookie storage
    pub storage_dir: Option<PathBuf>,
    /// TLS fingerprint override (stealth mode only): "chrome145", "chrome157",
    /// "firefox133", "safari17_5", "edge145", etc. None → the chrome-target
    /// preset (crates/diting_env/chrome-target.toml, currently chrome157).
    pub tls_fingerprint: Option<String>,
    /// Caller-owned cookie jar shared across browser instances (the stateless
    /// HTTP handlers pass the process-global jar here).
    pub shared_cookie_jar: Option<Arc<CookieJar>>,
    /// Caller-owned context HTTP cache shared across pages in the same CDP
    /// browser context.
    pub shared_http_cache: Option<Arc<HttpCache>>,
    /// Caller-owned origin context (blobs, broadcast bus, OPFS, Web Locks,
    /// SharedWorkers) shared across pages and popups in the same BrowserContext.
    pub shared_origin_ctx: Option<diting::SharedOriginContext>,
}

/// Default `tracing_subscriber::EnvFilter` specification when `RUST_LOG` is
/// unset. On Android builds, silences `wgpu_hal::vulkan::instance` so the
/// harmless `Couldn't read Android's ro.build.version.sdk` error on
/// zero-Android Linux phones does not pollute startup logs (`RUST_LOG` still
/// overrides this).
pub fn default_log_filter(is_oneshot: bool) -> &'static str {
    #[cfg(target_os = "android")]
    {
        if is_oneshot {
            "diting=warn,diting_page::page=error,diting_net::wreq_client=error,diting::console=error,wgpu_hal::vulkan::instance=off"
        } else {
            "diting=info,diting_page::page=warn,diting_net::wreq_client=warn,diting::console=error,wgpu_hal::vulkan::instance=off"
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        if is_oneshot {
            "diting=warn,diting_page::page=error,diting_net::wreq_client=error,diting::console=error"
        } else {
            "diting=info,diting_page::page=warn,diting_net::wreq_client=warn,diting::console=error"
        }
    }
}
