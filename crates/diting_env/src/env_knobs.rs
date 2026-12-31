//! Engine-side runtime knobs (environment variables).
//!
//! These read the `DITING_*` environment the engine runs under —
//! proxy routing, V8 stack budget, ephemeral-storage mode, data-dir
//! location. They lived in the product's `config.rs` before the workspace
//! split; the engine owns them now (R2 — the engine reads its own knobs),
//! and the product re-exports them from `config` so call sites are
//! unchanged.

/// Unified boolean env-var parser used across `DITING_*` feature flags:
/// `"1"|"true"|"yes"|"on"` → `true`, `"0"|"false"|"no"|"off"` → `false`,
/// unset/empty/unrecognized → `default`.
pub fn parse_env_bool(raw: Option<&str>, default: bool) -> bool {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

/// Cache a process-lifetime env knob in a `OnceLock` in release builds only
/// (keeps debug builds and cross-crate `#[cfg(test)]` suites live when tests
/// dynamically mutate `DITING_*` env vars while eliminating `__findenv_locked`
/// in release).
macro_rules! cached_env_copy {
    ($ty:ty, $init:expr) => {{
        #[cfg(all(not(test), not(debug_assertions)))]
        {
            static CACHE: std::sync::OnceLock<$ty> = std::sync::OnceLock::new();
            *CACHE.get_or_init(|| $init)
        }
        #[cfg(any(test, debug_assertions))]
        {
            $init
        }
    }};
}

macro_rules! cached_env_clone {
    ($ty:ty, $init:expr) => {{
        #[cfg(all(not(test), not(debug_assertions)))]
        {
            static CACHE: std::sync::OnceLock<$ty> = std::sync::OnceLock::new();
            CACHE.get_or_init(|| $init).clone()
        }
        #[cfg(any(test, debug_assertions))]
        {
            $init
        }
    }};
}

/// Cache a process-lifetime env knob in release builds only (knobs mutated dynamically
/// via `std::env::set_var` in other workspace crates' `#[cfg(test)]` suites stay live
/// under debug test builds while eliminating `__findenv_locked` in release).
macro_rules! cached_env_release_copy {
    ($ty:ty, $init:expr) => {{
        #[cfg(all(not(test), not(debug_assertions)))]
        {
            static CACHE: std::sync::OnceLock<$ty> = std::sync::OnceLock::new();
            *CACHE.get_or_init(|| $init)
        }
        #[cfg(any(test, debug_assertions))]
        {
            $init
        }
    }};
}

macro_rules! cached_env_release_clone {
    ($ty:ty, $init:expr) => {{
        #[cfg(all(not(test), not(debug_assertions)))]
        {
            static CACHE: std::sync::OnceLock<$ty> = std::sync::OnceLock::new();
            CACHE.get_or_init(|| $init).clone()
        }
        #[cfg(any(test, debug_assertions))]
        {
            $init
        }
    }};
}

/// Chrome emulation on the wire (TLS/H2 handshake + default headers),
/// default on. `DITING_STEALTH=0` is the diagnostic backdoor: the same
/// transport with BoringSSL's stock handshake, for telling a site's
/// fingerprint gate apart from everything else.
pub fn stealth_enabled() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_STEALTH").ok().as_deref(), true)
    )
}

/// Default local SOCKS5 stunnel (`aginx-proxy`) probed when `DITING_PROXY` is
/// unset. Unified at the top-level engine knob so `/search`, `/fetch`, CDP,
/// `/session`, `/download`, `robots`, `flow`, and `ws` all share one
/// proxy-resolution contract.
pub const DEFAULT_LOCAL_SOCKS_ADDR: &str = "127.0.0.1:8800";

/// Where the active upstream proxy URL came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxySource {
    /// Explicitly configured via `DITING_PROXY`.
    Env,
    /// Inherited from standard `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` env vars.
    StandardEnv,
    /// Auto-detected local SOCKS5 stunnel at [`DEFAULT_LOCAL_SOCKS_ADDR`].
    LocalDefault,
}

/// Rewrite `socks5://` to `socks5h://` so target hostnames always resolve at
/// the proxy rather than local DNS (which fails or is poisoned on walled
/// networks). Non-`socks5://` schemes pass through unchanged.
pub fn normalize_proxy_url(proxy: &str) -> String {
    let trimmed = proxy.trim();
    if trimmed
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("socks5://"))
    {
        format!("socks5h://{}", &trimmed[9..])
    } else {
        trimmed.to_string()
    }
}

fn is_proxy_disabled_sentinel(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "none" | "off" | "direct" | "0" | "false"
    )
}

/// Cached TCP probe for the local default SOCKS5 socket (30s TTL, 50ms connect
/// timeout) so high-fanout fetches/searches do not pay a `connect()` per hop.
/// The mutex is released before the 50ms TCP probe so concurrent callers never
/// serialize behind a single blocking `connect_timeout`.
fn local_socks_proxy_up(addr: &str) -> bool {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    struct Cache {
        addr: String,
        up: bool,
        checked_at: Instant,
    }

    static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_ref()
            && c.addr == addr
            && c.checked_at.elapsed() < Duration::from_secs(30)
        {
            return c.up;
        }
    }
    let sock_addr = addr
        .parse()
        .unwrap_or_else(|_| std::net::SocketAddr::from(([127, 0, 0, 1], 8800)));
    let up = std::net::TcpStream::connect_timeout(&sock_addr, Duration::from_millis(50)).is_ok();
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(Cache {
        addr: addr.to_string(),
        up,
        checked_at: Instant::now(),
    });
    up
}

fn resolve_proxy_with(
    env_val: Option<&str>,
    standard_env_val: Option<&str>,
    probe_local: impl FnOnce() -> bool,
) -> Option<(String, ProxySource)> {
    if let Some(raw) = env_val {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if is_proxy_disabled_sentinel(trimmed) {
                return None;
            }
            return Some((normalize_proxy_url(trimmed), ProxySource::Env));
        }
    }
    if let Some(raw) = standard_env_val {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !is_proxy_disabled_sentinel(trimmed) {
            return Some((normalize_proxy_url(trimmed), ProxySource::StandardEnv));
        }
    }
    if probe_local() {
        return Some((
            format!("socks5h://{DEFAULT_LOCAL_SOCKS_ADDR}"),
            ProxySource::LocalDefault,
        ));
    }
    None
}

/// Resolve the engine-wide upstream proxy URL and its source.
///
/// Order:
/// 1. `DITING_PROXY` (canonical knob; highest priority). Set to
///    `none`/`off`/`direct`/`0`/`false` to explicitly disable proxying
///    including standard proxy env fallback and local auto-detection.
///    `socks5://` is normalized to `socks5h://`.
/// 2. Standard proxy env vars (`HTTPS_PROXY` / `https_proxy` / `HTTP_PROXY` /
///    `http_proxy` / `ALL_PROXY` / `all_proxy`), still governed by the engine's
///    unified `diting_env::routing` policy (`NO_PROXY`, loopback/RFC1918
///    direct, and direct-first hedged racing in `Auto` mode).
/// 3. Local default SOCKS5 stunnel at [`DEFAULT_LOCAL_SOCKS_ADDR`] when
///    listening (30s cached TCP probe).
pub fn resolve_proxy() -> Option<(String, ProxySource)> {
    let env_val = cached_env_release_clone!(Option<String>, std::env::var("DITING_PROXY").ok());
    let std_val = first_standard_proxy_env().map(|(_, v)| v);
    resolve_proxy_with(env_val.as_deref(), std_val.as_deref(), || {
        local_socks_proxy_up(DEFAULT_LOCAL_SOCKS_ADDR)
    })
}

/// The engine-wide upstream proxy URL (normalized `socks5h://`), resolved via
/// [`resolve_proxy`]. Single source of truth consulted by every transport
/// (`diting_net`, `/fetch`, CDP, `/search`, `/download`, `robots`, `flow`, `ws`).
pub fn proxy_from_env() -> Option<String> {
    resolve_proxy().map(|(url, _)| url)
}

/// `DITING_SYNC_XHR_TIMEOUT_MS`: how long the synchronous-XHR op
/// waits on its worker thread before giving up (default 120 000, floor
/// 50). A knob so the driver-abandonment network row (#84 observability)
/// is exercisable in CI — the walk's own per-hop transport timeouts can
/// outlive a multi-hop sync request, and the timeout must be shrinkable
/// to test the row without a two-minute test.
pub fn sync_xhr_timeout_ms() -> u64 {
    cached_env_copy!(
        u64,
        std::env::var("DITING_SYNC_XHR_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&v| v >= 50)
            .unwrap_or(120_000)
    )
}

/// True when the unified router currently routes `url` via the upstream proxy
/// (from explicit `proxy-rules.json`, `DITING_PROXY_MODE=all`, or dynamically
/// learned `route-table.json` memory). Never relies on hardcoded domain lists.
pub fn should_auto_proxy(url: &str) -> bool {
    matches!(
        crate::routing::decide_route(url),
        crate::routing::RouteDecision::Proxy
    )
}

/// Locale-variant domains: the direct route works, but the site negotiates
/// a zh shell to a zh-CN Accept-Language and the EN content only appears
/// for en-US (LexBench challenge 2026-11-21, measured on the discriminator
/// probe: shopify 0→14/14 anchor words, huawei 1→28/28, alibaba 1→10/11,
/// canva 2→22/35, kimi 0→12/18, espn 0→8/15 — while baidu-class CN targets
/// and zh-anchored contracts need zh-CN kept). These stay DIRECT (nothing
/// is blocked); only the advertised language changes, so the language
/// follows this table the way it follows the proxy route.
pub fn en_variant_language(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    const EN_VARIANT_DOMAINS: &[&str] = &[
        "shopify.com",
        // canva funnels CN exits to canva.cn (IP-based 30x, not language) —
        // the entry must cover the landing host too, or the zh shell waits
        // one redirect away.
        "canva.com",
        "canva.cn",
        "alibaba.com",
        "huawei.com",
        "kimi.com",
        "espn.com",
    ];
    for domain in EN_VARIANT_DOMAINS {
        if host == *domain
            || (host.len() > domain.len()
                && host.ends_with(domain)
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
        {
            return true;
        }
    }
    false
}

fn first_standard_proxy_env() -> Option<(&'static str, String)> {
    cached_env_clone!(Option<(&'static str, String)>, {
        let mut found = None;
        for name in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            if let Ok(v) = std::env::var(name) {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    found = Some((name, trimmed.to_string()));
                    break;
                }
            }
        }
        found
    })
}

/// First standard proxy env var that is set, as `"NAME=value"`. Transport
/// clients keep `diting_wire`'s implicit env/system proxy matcher pinned off
/// (see `client_builder_no_env_proxy`) so all proxy routing remains governed
/// by [`resolve_proxy`] + `diting_env::routing` (`NO_PROXY`, loopback/private
/// IP direct, `DITING_PROXY=none` opt-out, and `Auto` hedged racing).
pub fn standard_proxy_env() -> Option<String> {
    first_standard_proxy_env().map(|(name, v)| format!("{name}={v}"))
}

/// Deep-stack budget (MB) shared by every thread that hosts a V8 isolate
/// and by V8's own JS stack ceiling (set once before the first isolate;
/// see diting_js::runtime). Minified SPA bundles recurse past defaults —
/// override for constrained hosts via `DITING_JS_STACK_MB` (1..=1024).
pub fn js_stack_mb() -> usize {
    cached_env_copy!(
        usize,
        std::env::var("DITING_JS_STACK_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&mb| (1..=1024).contains(&mb))
            .unwrap_or(32)
    )
}

/// #224: per-isolate V8 old-space ceiling (MB), applied process-wide via
/// `--max-old-space-size` before the first isolate. deno_core 0.411
/// exposes no `max_heap_size` RuntimeOption, so V8's default (~1400MB)
/// used to stand — and doudian's publish boot crossed it mid-commit (a
/// 1MB tcc config ×5 rounds + 10MB vendor_init + formily schema is a
/// legal commerce-SPA heap), at which point the heap guard beheaded the
/// form init chain. Commerce boots get the headroom; a page that still
/// climbs the ceiling gets the #224 pressure-GC escalation instead of an
/// instant kill. 0 = keep V8's default.
pub fn js_heap_mb() -> usize {
    cached_env_copy!(
        usize,
        std::env::var("DITING_JS_HEAP_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&mb| mb <= 16_384)
            .unwrap_or(3_072)
    )
}

/// Initial per-isolate V8 old-space size (MB), applied process-wide via
/// `v8::CreateParams::heap_limits` (`DITING_JS_INITIAL_HEAP_MB`). Keeps V8's
/// initial old-space floor tight while [`js_heap_mb`] preserves full burst
/// headroom for heavy commerce SPAs. `0` disables the flag (capped at 4096).
pub fn js_initial_old_space_mb() -> usize {
    cached_env_copy!(
        usize,
        parse_usize_knob_with(
            std::env::var("DITING_JS_INITIAL_HEAP_MB").ok().as_deref(),
            4_096,
            32,
        )
    )
}

/// Invocation threshold before V8's Maglev mid-tier JIT compiles a function,
/// applied process-wide via `--invocation-count-for-maglev` before the first
/// isolate (`DITING_JS_MAGLEV_INVOCATION_COUNT`). Defaults to `400` (matching
/// V8/Chrome's desktop default so hot app code compiles promptly instead of
/// stalling in Ignition/Sparkplug). `0` keeps V8's built-in default (capped
/// at 100_000).
pub fn js_maglev_invocation_count() -> usize {
    cached_env_copy!(
        usize,
        parse_usize_knob_with(
            std::env::var("DITING_JS_MAGLEV_INVOCATION_COUNT")
                .ok()
                .as_deref(),
            100_000,
            400,
        )
    )
}

/// Maximum size of one young-generation semi-space (MB), applied process-wide
/// via `--max-semi-space-size` before the first isolate
/// (`DITING_JS_MAX_SEMI_SPACE_MB`). Defaults to `0` (V8's native 64-bit
/// desktop sizing — capping lower shrinks young gen and hurts allocation-heavy
/// SPAs; operators on memory-constrained hosts can set `8`/`16`, capped at 64).
pub fn js_max_semi_space_mb() -> usize {
    cached_env_copy!(
        usize,
        parse_usize_knob_with(
            std::env::var("DITING_JS_MAX_SEMI_SPACE_MB").ok().as_deref(),
            64,
            0,
        )
    )
}

fn parse_usize_knob_with(raw: Option<&str>, max: usize, default: usize) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n <= max)
        .unwrap_or(default)
}

/// Extra V8 flags applied process-wide before the first isolate, verbatim
/// (`--prof --logfile=/tmp/x.log`). The built-ins above cover the tuned
/// knobs; this is the escape hatch for engine forensics — #225's wedge
/// runs in optimized code that ignores interrupt checks, so interrupt-
/// based samplers can't see it, while `--prof` samples from its own
/// thread and logs code events from the JIT regardless. V8 itself logs
/// rejected flags to stderr; unknown flags never abort the other ones.
pub fn v8_extra_flags() -> String {
    cached_env_clone!(String, std::env::var("DITING_V8_FLAGS").unwrap_or_default())
}

/// #66 busy-storm freeze window (seconds; 0 disables). The watchdog family
/// only sees single-entry overruns: a burner whose every callback stays
/// under each budget (settle +500ms, script phase +1s, eval timeout) never
/// fires one, and an interval/promise driver keeps the loop from ever
/// reporting idle — so the pump re-enters V8 flat out for the session's
/// life (measured: 45-48% of a core on a synthetic interval burner, zero
/// watchdog fires, no RangeError since the recursion is depth-bounded).
/// The idle pump accounts trailing wall time actually spent inside
/// `poll_event_loop` (parked-waiting time doesn't count); when a window of
/// this length shows ≥40% busy, the realm freezes until the next
/// Navigate/SetContent swaps the document. 40%, not 80: an interval
/// burner's in-engine duty tops out around 46-60% once per-tick timer
/// dispatch latency is paid (measured), so a peak-shaped threshold never
/// fires on the storm it exists for — the honest signal is sustained duty.
pub fn js_busy_limit_secs() -> u64 {
    cached_env_release_copy!(
        u64,
        std::env::var("DITING_JS_BUSY_LIMIT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&s| s <= 3600)
            .unwrap_or(30)
    )
}

/// Test lock for env-var mutations (see the 1f7486c precedent): tests that
/// flip `DITING_EPHEMERAL` hold this mutex so parallel test threads
/// don't observe each other's env writes.
pub static EPHEMERAL_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// #278 on-demand layout: a session at rest owns no live layout tree. The
/// session actor releases the memoized layout run at every command
/// boundary — idle RAM is the DOM plus the stamp counters, and the next
/// geometry read or paint rebuilds the run (rev-quiet, so the band frame
/// cache's damage signature keeps hitting). `DITING_LAYOUT_RELEASE=0`
/// restores the old retain-across-commands posture: the emergency revert,
/// and the A/B baseline for the N-session soak.
pub fn layout_release() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_LAYOUT_RELEASE").ok().as_deref(), true)
    )
}

/// When set, no credential-bearing state touches the disk: the shared
/// cookie jar and per-origin localStorage stay memory-only for the life of
/// the process (the shared jar exists to blunt CAPTCHA rates across
/// stateless fetches — see server::SHARED_COOKIE_JAR — but every auth
/// session that flows through it also lands in that file, which is not a
/// trade every deployment wants to make).
pub fn ephemeral() -> bool {
    cached_env_release_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_EPHEMERAL").ok().as_deref(), false)
    )
}

/// Canonical on-disk shared cookie store filename (`cookie-store.json`).
pub const COOKIE_STORE_FILENAME: &str = "cookie-store.json";
/// Legacy cookie store filename (`cookies.json`) kept as a read-only fallback
/// when migrating older `BrowserContext` storage directories.
pub const LEGACY_COOKIES_FILENAME: &str = "cookies.json";

/// Canonical directory for the shared cookie store: `DITING_COOKIE_STORE_DIR`
/// wins over `DITING_STORAGE_DIR` (and platform `app_data_dir()`), falling back
/// to `.` only when no platform anchor exists.
pub fn cookie_store_dir() -> std::path::PathBuf {
    cached_env_release_clone!(
        std::path::PathBuf,
        std::env::var("DITING_COOKIE_STORE_DIR")
            .ok()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(storage_data_dir)
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    )
}

/// Canonical path to the shared on-disk cookie store (`cookie-store.json`).
pub fn cookie_store_path() -> std::path::PathBuf {
    cookie_store_dir().join(COOKIE_STORE_FILENAME)
}

/// Explicit download root configured via `DITING_DOWNLOAD_DIR` (non-empty).
pub fn download_dir_override() -> Option<std::path::PathBuf> {
    cached_env_clone!(
        Option<std::path::PathBuf>,
        std::env::var("DITING_DOWNLOAD_DIR")
            .ok()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .map(std::path::PathBuf::from)
    )
}

/// Default per-page navigation deadline (ms) for interactive/session pages.
pub const DEFAULT_PAGE_NAV_TIMEOUT_MS: u64 = 30_000;
/// Default navigation ceiling (ms) for stateless `/fetch` routes.
pub const DEFAULT_FETCH_NAV_TIMEOUT_MS: u64 = 60_000;

/// Parse an explicit `DITING_NAV_TIMEOUT_MS` override (trimmed, > 0).
pub fn parse_nav_timeout_ms(raw: Option<&str>) -> Option<u64> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&ms| ms > 0)
}

/// Explicit `DITING_NAV_TIMEOUT_MS` override from the environment, if valid.
pub fn nav_timeout_ms_override() -> Option<u64> {
    cached_env_copy!(
        Option<u64>,
        parse_nav_timeout_ms(std::env::var("DITING_NAV_TIMEOUT_MS").ok().as_deref())
    )
}

/// Resolved navigation timeout in milliseconds (`DITING_NAV_TIMEOUT_MS` when
/// valid, otherwise `default_ms`).
pub fn nav_timeout_ms(default_ms: u64) -> u64 {
    nav_timeout_ms_override().unwrap_or(default_ms)
}

/// Maximum concurrent stateless V8 page executions (`DITING_MAX_PAGES`,
/// default `max(4, 2 × logical CPUs)`).
pub fn max_stateless_pages() -> usize {
    cached_env_copy!(
        usize,
        std::env::var("DITING_MAX_PAGES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get() * 2)
                    .unwrap_or(8)
                    .max(4)
            })
    )
}

/// Unified persistent data root from `DITING_DATA_DIR` (trimmed, non-empty).
pub fn diting_data_dir_env() -> Option<std::path::PathBuf> {
    cached_env_copy_or_clone_path()
}

fn cached_env_copy_or_clone_path() -> Option<std::path::PathBuf> {
    cached_env_clone!(
        Option<std::path::PathBuf>,
        std::env::var("DITING_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
    )
}

/// Explicit per-instance data directory override from `DITING_STORAGE_DIR`,
/// `DITING_COOKIE_STORE_DIR`, or `DITING_DATA_DIR` (non-empty). Shared across
/// the route table, localStorage/IDB buckets, SQLite cache, and cookie store
/// so isolated instances never read or write the shared default directory.
pub fn data_dir_override() -> Option<std::path::PathBuf> {
    cached_env_release_clone!(
        Option<std::path::PathBuf>,
        std::env::var("DITING_STORAGE_DIR")
            .ok()
            .filter(|d| !d.is_empty())
            .or_else(|| {
                std::env::var("DITING_COOKIE_STORE_DIR")
                    .ok()
                    .filter(|d| !d.is_empty())
            })
            .map(std::path::PathBuf::from)
            .or_else(diting_data_dir_env)
    )
}

/// Resolved persistent data directory: [`data_dir_override`] when set,
/// otherwise [`app_data_dir`].
pub fn storage_data_dir() -> Option<std::path::PathBuf> {
    cached_env_release_clone!(
        Option<std::path::PathBuf>,
        data_dir_override().or_else(app_data_dir)
    )
}

/// Explicit `DITING_UA` override from the environment (trimmed, non-empty).
pub fn user_agent_override() -> Option<String> {
    cached_env_release_clone!(
        Option<String>,
        std::env::var("DITING_UA")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    )
}

/// Resolved default `User-Agent`: `DITING_UA` when non-empty, otherwise
/// [`crate::chrome_target::UA_DEFAULT`].
pub fn default_user_agent() -> String {
    user_agent_override().unwrap_or_else(|| crate::chrome_target::UA_DEFAULT.to_string())
}

/// True when the operator explicitly pinned `DITING_ACCEPT_LANGUAGE` in the environment.
pub fn accept_language_pinned() -> bool {
    cached_env_copy!(bool, std::env::var_os("DITING_ACCEPT_LANGUAGE").is_some())
}

/// Default non-CDP response-body retention caps shared by `diting_js` and `diting_page`.
pub const NON_CDP_NETWORK_BODY_ENTRY_LIMIT: usize = 96;
pub const NON_CDP_NETWORK_BODY_BYTE_LIMIT: usize = 1024 * 1024;
pub const NON_CDP_NETWORK_BODY_TOTAL_BYTE_LIMIT: usize = 2 * 1024 * 1024;

/// Effective `(max_entries, max_single_bytes, max_total_bytes)` response-body
/// buffer limits: applies the full CDP caps when `cdp_enabled` or when the
/// corresponding `DITING_NETWORK_BODY_BUFFER_*` env override is set, otherwise
/// the tighter non-CDP caps.
pub fn effective_network_body_limits(cdp_enabled: bool) -> (usize, usize, usize) {
    let (cdp_limits, non_cdp_limits) =
        cached_env_release_copy!(((usize, usize, usize), (usize, usize, usize)), {
            let e_set = std::env::var_os("DITING_NETWORK_BODY_BUFFER_ENTRIES").is_some();
            let b_set = std::env::var_os("DITING_NETWORK_BODY_BUFFER_BYTES").is_some();
            let t_set = std::env::var_os("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES").is_some();
            let e = network_body_entry_limit();
            let b = network_body_byte_limit();
            let t = network_body_total_byte_limit();
            (
                (e, b, t),
                (
                    if e_set {
                        e
                    } else {
                        NON_CDP_NETWORK_BODY_ENTRY_LIMIT
                    },
                    if b_set {
                        b
                    } else {
                        NON_CDP_NETWORK_BODY_BYTE_LIMIT
                    },
                    if t_set {
                        t
                    } else {
                        NON_CDP_NETWORK_BODY_TOTAL_BYTE_LIMIT
                    },
                ),
            )
        });
    if cdp_enabled {
        cdp_limits
    } else {
        non_cdp_limits
    }
}
/// Maximum number of retained CDP/HAR network response bodies per page.
pub fn network_body_entry_limit() -> usize {
    cached_env_copy!(
        usize,
        std::env::var("DITING_NETWORK_BODY_BUFFER_ENTRIES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(128)
    )
}

/// Maximum byte size of a single retained CDP/HAR network response body.
pub fn network_body_byte_limit() -> usize {
    cached_env_copy!(
        usize,
        std::env::var("DITING_NETWORK_BODY_BUFFER_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2 * 1024 * 1024)
    )
}

/// Total byte budget for retained CDP/HAR network response bodies per page.
pub fn network_body_total_byte_limit() -> usize {
    cached_env_release_copy!(
        usize,
        std::env::var("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8 * 1024 * 1024)
    )
}

/// Default on-disk home for credential-bearing state (the shared cookie
/// jar, per-origin localStorage). The current working directory was the
/// original default — which put live login cookies one careless
/// `git add .` away from a commit — so state now lands in the platform
/// application-data location instead. `DITING_COOKIE_STORE_DIR` /
/// `DITING_STORAGE_DIR` still override, and files are written 0600.
pub fn app_data_dir() -> Option<std::path::PathBuf> {
    cached_env_clone!(Option<std::path::PathBuf>, {
        if let Some(dir) = diting_data_dir_env() {
            Some(dir)
        } else {
            #[cfg(target_os = "macos")]
            {
                std::env::var_os("HOME")
                    .filter(|h| !h.is_empty())
                    .map(|h| std::path::PathBuf::from(h).join("Library/Application Support/diting"))
            }
            #[cfg(target_os = "windows")]
            {
                // %LOCALAPPDATA%\diting. HOME is absent when the server runs
                // from PowerShell/cmd (only git-bash sets it), and falling back to
                // the working directory is the exact leak this function exists to
                // prevent.
                std::env::var_os("LOCALAPPDATA")
                    .filter(|d| !d.is_empty())
                    .map(|d| std::path::PathBuf::from(d).join("diting"))
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
                    && !xdg.is_empty()
                {
                    Some(std::path::PathBuf::from(xdg).join("diting"))
                } else {
                    std::env::var_os("HOME")
                        .filter(|h| !h.is_empty())
                        .map(|h| std::path::PathBuf::from(h).join(".local/share/diting"))
                }
            }
        }
    })
}

/// `DITING_REALM_SHRINK` (default ON, `0` opts out): the idle shrink
/// full-GCs a parked session's realm after five quiet pump slices (#276).
/// The post-init half of this policy was removed from the construction
/// hot path: it cost a measured ~4-5ms on every navigation's realm build
/// while its memory benefit only covered the first ~1s of the realm's
/// life — exactly what the idle shrink already reclaims.
/// #70 `DITING_BACKGROUND_AFTER_SECS`: how long a session may go without a
/// command before its timers (including `requestAnimationFrame`) get Chrome's
/// hidden-tab budget (wake-ups aligned to 1s; twice that long and chained
/// timers align to 1min). The next command lifts it immediately. Default 30
/// (30s → 1Hz, 60s → 1/min for chained timers); 0 keeps every session at
/// foreground speed forever.
pub fn background_after_secs() -> u64 {
    cached_env_copy!(
        u64,
        std::env::var("DITING_BACKGROUND_AFTER_SECS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(30)
    )
}

pub fn realm_shrink() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_REALM_SHRINK").ok().as_deref(), true)
    )
}

/// `DITING_CONTEXTS_PER_ISOLATE` (default `4`, clamped `1..=32`): maximum
/// concurrent browser sessions multiplexed as independent `v8::Context`s onto
/// one shared `v8::Isolate` worker thread. Setting `1` reverts to legacy
/// dedicated 1:1 Isolate-per-session mode.
pub fn contexts_per_isolate() -> usize {
    const DEFAULT: usize = 4;
    cached_env_copy!(
        usize,
        std::env::var("DITING_CONTEXTS_PER_ISOLATE")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| (1..=32).contains(&n))
            .unwrap_or(DEFAULT)
    )
}

/// `DITING_REALM_HEAP_STATS`: log each realm's V8 heap statistics at
/// two points (post snapshot restore, post realm init) so the per-isolate
/// memory cost can be decomposed (#276 memory work). Off by default.
pub fn realm_heap_stats() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(
            std::env::var("DITING_REALM_HEAP_STATS").ok().as_deref(),
            false,
        )
    )
}

/// `DITING_REALM_TIMING`: log one structured line per realm construction
/// with the per-phase milliseconds (construct-lock wait, snapshot restore,
/// ops/module install, init script, natives mint) plus
/// the resulting heap sizes and the process-wide live-isolate count.
/// Permanent forensics surface for the realm-cost campaign — the numbers
/// that decide what lazy/context-reuse work is worth. Off by default;
/// the clocks are a handful of `Instant::now()` calls either way.
pub fn realm_timing() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_REALM_TIMING").ok().as_deref(), false)
    )
}

/// `DITING_PROXY_RULES`: optional file path or inline JSON array for host proxy rules.
pub fn proxy_rules_env() -> Option<String> {
    cached_env_clone!(
        Option<String>,
        std::env::var("DITING_PROXY_RULES")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    )
}

/// `DITING_FETCH_BODY_LIMIT`: hard cap in bytes on a single buffered HTTP or
/// `file://` response body (`0` disables the cap, default 64 MiB). Returns
/// `(effective_limit, explicitly_set)`.
pub fn fetch_body_limit_bytes() -> (usize, bool) {
    cached_env_release_copy!((usize, bool), {
        match std::env::var("DITING_FETCH_BODY_LIMIT") {
            Ok(v) => {
                let limit = v
                    .trim()
                    .parse::<usize>()
                    .map(|n| if n == 0 { usize::MAX } else { n })
                    .unwrap_or(64 * 1024 * 1024);
                (limit, true)
            }
            Err(_) => (64 * 1024 * 1024, false),
        }
    })
}

/// `SSL_CERT_FILE` / `SSL_CERT_DIR`: optional custom CA trust overrides.
pub fn ssl_cert_overrides() -> (Option<std::ffi::OsString>, Option<std::ffi::OsString>) {
    cached_env_clone!(
        (Option<std::ffi::OsString>, Option<std::ffi::OsString>),
        (
            std::env::var_os("SSL_CERT_FILE").filter(|s| !s.is_empty()),
            std::env::var_os("SSL_CERT_DIR").filter(|s| !s.is_empty()),
        )
    )
}

/// `DITING_NAV_TIMING`: log one structured line per document navigation
/// with the per-phase milliseconds (document fetch, parse, stylesheet
/// collect, realm build, script execution, network-idle wait). Off by
/// default.
pub fn nav_timing() -> bool {
    cached_env_copy!(
        bool,
        parse_env_bool(std::env::var("DITING_NAV_TIMING").ok().as_deref(), false)
    )
}

#[cfg(test)]
mod tests {
    use super::{app_data_dir, en_variant_language, ephemeral, should_auto_proxy};

    // The variant table stays DIRECT (nothing here is blocked) — only the
    // language changes. Pin the shape so a stray copy into BLOCKED_DOMAINS
    // shows up in this test too.
    #[test]
    fn en_variant_table_matches_its_domains_and_stays_direct() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for url in [
            "https://www.shopify.com/",
            "https://canva.com/",
            "https://www.canva.cn/?display-com-option=true",
            "https://www.alibaba.com/",
            "https://consumer.huawei.com/en/",
            "https://www.kimi.com/",
            "https://www.espn.com/",
        ] {
            assert!(en_variant_language(url), "{url}");
            assert!(
                !should_auto_proxy(url),
                "variant table must stay direct: {url}"
            );
        }
        // Suffix match only: a lookalike apex is not the domain.
        assert!(!en_variant_language("https://notcanva.com/"));
        assert!(!en_variant_language("https://example.com/"));
        assert!(!en_variant_language("not a url"));
    }

    #[test]
    fn auto_proxy_follows_dynamic_route_table() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = "dyn-learn-env.invalid";
        let url = format!("https://{host}/page");
        crate::route_table::note_route_win(host, false, 20);
        assert!(!should_auto_proxy(&url));
        crate::route_table::note_proxy_win(host);
        assert!(should_auto_proxy(&url));
        crate::route_table::note_route_win(host, false, 20);
        assert!(!should_auto_proxy(&url));
        assert!(!should_auto_proxy("not a url"));
    }

    fn set_env(k: &str, v: impl AsRef<std::ffi::OsStr>) {
        // SAFETY: callers serialize process-env mutations under a test mutex.
        unsafe { std::env::set_var(k, v) };
    }

    fn remove_env(k: &str) {
        // SAFETY: callers serialize process-env mutations under a test mutex.
        unsafe { std::env::remove_var(k) };
    }

    struct EnvRestore(&'static str, Option<std::ffi::OsString>);
    impl EnvRestore {
        fn take(name: &'static str) -> Self {
            let prev = std::env::var_os(name);
            remove_env(name);
            Self(name, prev)
        }
    }
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => set_env(self.0, v),
                None => remove_env(self.0),
            }
        }
    }

    #[test]
    fn ephemeral_parses_env_truthiness() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _r_ephemeral = EnvRestore::take("DITING_EPHEMERAL");

        assert!(!ephemeral());
        for truthy in ["1", "true", "TRUE", "Yes", "on", " 1 "] {
            set_env("DITING_EPHEMERAL", truthy);
            assert!(ephemeral(), "{truthy:?} should enable ephemeral");
        }
        for falsy in ["0", "false", "no", "off", ""] {
            set_env("DITING_EPHEMERAL", falsy);
            assert!(!ephemeral(), "{falsy:?} should not enable ephemeral");
        }
        remove_env("DITING_EPHEMERAL");
        assert!(!ephemeral());
    }

    #[test]
    fn app_data_dir_lands_under_platform_location() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if std::env::var_os("HOME").is_none() && std::env::var_os("XDG_DATA_HOME").is_none() {
            return; // no platform anchor; callers fall back to "."
        }
        let dir = app_data_dir().expect("anchor env set");
        assert!(dir.is_absolute(), "relative: {}", dir.display());
        assert!(
            dir.components().any(|c| c.as_os_str() == "diting"),
            "path: {}",
            dir.display()
        );
    }

    #[test]
    fn diting_data_dir_override_and_empty_home_guard() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _r_data = EnvRestore::take("DITING_DATA_DIR");
        let _r_storage = EnvRestore::take("DITING_STORAGE_DIR");
        let _r_cookie = EnvRestore::take("DITING_COOKIE_STORE_DIR");
        let _r_home = EnvRestore::take("HOME");
        let _r_xdg = EnvRestore::take("XDG_DATA_HOME");
        let _r_local = EnvRestore::take("LOCALAPPDATA");

        // Empty or unset HOME/LOCALAPPDATA yields None instead of a relative path.
        assert_eq!(app_data_dir(), None);
        set_env("HOME", "");
        set_env("LOCALAPPDATA", "");
        assert_eq!(app_data_dir(), None);

        // Whitespace-only DITING_DATA_DIR is ignored.
        set_env("DITING_DATA_DIR", "   ");
        assert_eq!(super::diting_data_dir_env(), None);
        assert_eq!(app_data_dir(), None);

        // Valid DITING_DATA_DIR takes effect even with empty/unset HOME.
        set_env("DITING_DATA_DIR", " /var/lib/diting-root ");
        let root = std::path::PathBuf::from("/var/lib/diting-root");
        assert_eq!(super::diting_data_dir_env(), Some(root.clone()));
        assert_eq!(app_data_dir(), Some(root.clone()));
        assert_eq!(super::data_dir_override(), Some(root.clone()));
        assert_eq!(super::storage_data_dir(), Some(root.clone()));

        // DITING_COOKIE_STORE_DIR wins over DITING_DATA_DIR in data_dir_override.
        set_env("DITING_COOKIE_STORE_DIR", "/tmp/diting-cookies");
        assert_eq!(
            super::data_dir_override(),
            Some(std::path::PathBuf::from("/tmp/diting-cookies"))
        );

        // DITING_STORAGE_DIR wins over both DITING_COOKIE_STORE_DIR and DITING_DATA_DIR.
        set_env("DITING_STORAGE_DIR", "/tmp/diting-storage");
        assert_eq!(
            super::data_dir_override(),
            Some(std::path::PathBuf::from("/tmp/diting-storage"))
        );
        assert_eq!(
            super::storage_data_dir(),
            Some(std::path::PathBuf::from("/tmp/diting-storage"))
        );
    }

    #[test]
    fn normalize_proxy_url_rewrites_socks5_only() {
        assert_eq!(
            super::normalize_proxy_url("socks5://h.example:1080"),
            "socks5h://h.example:1080"
        );
        assert_eq!(
            super::normalize_proxy_url("  SOCKS5://127.0.0.1:8800  "),
            "socks5h://127.0.0.1:8800"
        );
        assert_eq!(
            super::normalize_proxy_url("socks5h://h:1080"),
            "socks5h://h:1080"
        );
        assert_eq!(super::normalize_proxy_url("http://h:8080"), "http://h:8080");
        // Multibyte UTF-8 straddling byte 9 must never panic.
        assert_eq!(super::normalize_proxy_url("a中中中"), "a中中中");
        assert_eq!(super::normalize_proxy_url("中文代理地址"), "中文代理地址");
        assert_eq!(
            super::normalize_proxy_url("https://h:8443"),
            "https://h:8443"
        );
    }

    #[test]
    fn resolve_proxy_precedence_and_opt_out() {
        // Explicit DITING_PROXY wins over both standard env and local probe and normalizes socks5://.
        let mut probed = false;
        let got = super::resolve_proxy_with(
            Some("socks5://10.0.0.1:1080"),
            Some("http://127.0.0.1:8118"),
            || {
                probed = true;
                true
            },
        );
        assert!(!probed, "explicit DITING_PROXY must not probe local socket");
        assert_eq!(
            got,
            Some((
                "socks5h://10.0.0.1:1080".to_string(),
                super::ProxySource::Env
            ))
        );

        // Explicit opt-out sentinels disable BOTH standard proxy env and local fallback.
        for sentinel in ["none", "OFF", "direct", "0", "false", "  None "] {
            let mut probed = false;
            let got =
                super::resolve_proxy_with(Some(sentinel), Some("http://127.0.0.1:8118"), || {
                    probed = true;
                    true
                });
            assert!(!probed, "{sentinel:?} must suppress local probe");
            assert_eq!(got, None, "{sentinel:?} must disable proxy");
        }

        // Standard proxy env fallback wins over local probe when DITING_PROXY is unset/blank.
        for unset in [None, Some(""), Some("   ")] {
            let mut probed = false;
            let got = super::resolve_proxy_with(unset, Some("socks5://127.0.0.1:7890"), || {
                probed = true;
                true
            });
            assert!(
                !probed,
                "standard proxy env must avoid probing local default"
            );
            assert_eq!(
                got,
                Some((
                    "socks5h://127.0.0.1:7890".to_string(),
                    super::ProxySource::StandardEnv
                ))
            );
        }

        // Unset or blank for both falls back to local default when listening.
        for unset in [None, Some(""), Some("   ")] {
            assert_eq!(
                super::resolve_proxy_with(unset, None, || true),
                Some((
                    format!("socks5h://{}", super::DEFAULT_LOCAL_SOCKS_ADDR),
                    super::ProxySource::LocalDefault
                ))
            );
            assert_eq!(super::resolve_proxy_with(unset, None, || false), None);
        }
    }

    #[test]
    fn js_v8_tuning_knobs_parse_defaults_caps_and_disable() {
        let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _r1 = EnvRestore::take("DITING_JS_INITIAL_HEAP_MB");
        let _r2 = EnvRestore::take("DITING_JS_MAGLEV_INVOCATION_COUNT");
        let _r2b = EnvRestore::take("DITING_JS_MAX_SEMI_SPACE_MB");

        // Defaults when unset.
        assert_eq!(super::js_initial_old_space_mb(), 32);
        assert_eq!(super::js_maglev_invocation_count(), 400);
        assert_eq!(super::js_max_semi_space_mb(), 0);

        // 0 explicitly disables / keeps V8 default.
        set_env("DITING_JS_INITIAL_HEAP_MB", "0");
        set_env("DITING_JS_MAGLEV_INVOCATION_COUNT", "0");
        set_env("DITING_JS_MAX_SEMI_SPACE_MB", "0");
        assert_eq!(super::js_initial_old_space_mb(), 0);
        assert_eq!(super::js_maglev_invocation_count(), 0);
        assert_eq!(super::js_max_semi_space_mb(), 0);

        // Valid values (including whitespace and boundary caps).
        set_env("DITING_JS_INITIAL_HEAP_MB", " 64 ");
        set_env("DITING_JS_MAGLEV_INVOCATION_COUNT", " 4000 ");
        set_env("DITING_JS_MAX_SEMI_SPACE_MB", " 32 ");
        assert_eq!(super::js_initial_old_space_mb(), 64);
        assert_eq!(super::js_maglev_invocation_count(), 4_000);
        assert_eq!(super::js_max_semi_space_mb(), 32);

        set_env("DITING_JS_INITIAL_HEAP_MB", "4096");
        set_env("DITING_JS_MAGLEV_INVOCATION_COUNT", "100000");
        set_env("DITING_JS_MAX_SEMI_SPACE_MB", "64");
        assert_eq!(super::js_initial_old_space_mb(), 4_096);
        assert_eq!(super::js_maglev_invocation_count(), 100_000);
        assert_eq!(super::js_max_semi_space_mb(), 64);

        // Over-cap or malformed values fall back to defaults.
        for bad in ["4097", "-1", "abc", ""] {
            set_env("DITING_JS_INITIAL_HEAP_MB", bad);
            assert_eq!(
                super::js_initial_old_space_mb(),
                32,
                "{bad:?} should fall back to default initial old-space MiB"
            );
        }
        for bad in ["100001", "-5", "nope", "   "] {
            set_env("DITING_JS_MAGLEV_INVOCATION_COUNT", bad);
            assert_eq!(
                super::js_maglev_invocation_count(),
                400,
                "{bad:?} should fall back to default Maglev invocation count"
            );
        }
        for bad in ["65", "-1", "nope", "   "] {
            set_env("DITING_JS_MAX_SEMI_SPACE_MB", bad);
            assert_eq!(
                super::js_max_semi_space_mb(),
                0,
                "{bad:?} should fall back to default max semi-space MiB"
            );
        }

        let _r3 = EnvRestore::take("DITING_CONTEXTS_PER_ISOLATE");
        assert_eq!(super::contexts_per_isolate(), 4);
        set_env("DITING_CONTEXTS_PER_ISOLATE", "1");
        assert_eq!(super::contexts_per_isolate(), 1);
        set_env("DITING_CONTEXTS_PER_ISOLATE", " 8 ");
        assert_eq!(super::contexts_per_isolate(), 8);
        set_env("DITING_CONTEXTS_PER_ISOLATE", "32");
        assert_eq!(super::contexts_per_isolate(), 32);
        for bad in ["0", "33", "-1", "abc", ""] {
            set_env("DITING_CONTEXTS_PER_ISOLATE", bad);
            assert_eq!(
                super::contexts_per_isolate(),
                4,
                "{bad:?} should fall back to default contexts_per_isolate"
            );
        }

        let _r4 = EnvRestore::take("DITING_BACKGROUND_AFTER_SECS");
        assert_eq!(super::background_after_secs(), 30);
        set_env("DITING_BACKGROUND_AFTER_SECS", "0");
        assert_eq!(super::background_after_secs(), 0);
        set_env("DITING_BACKGROUND_AFTER_SECS", " 120 ");
        assert_eq!(super::background_after_secs(), 120);
        for bad in ["-1", "abc", ""] {
            set_env("DITING_BACKGROUND_AFTER_SECS", bad);
            assert_eq!(
                super::background_after_secs(),
                30,
                "{bad:?} should fall back to default background_after_secs"
            );
        }
    }

    #[test]
    fn wave_c3_unified_env_knobs_bool_timeout_and_cookie_precedence() {
        assert!(super::parse_env_bool(Some("1"), false));
        assert!(super::parse_env_bool(Some(" TRUE "), false));
        assert!(super::parse_env_bool(Some("yes"), false));
        assert!(super::parse_env_bool(Some("on"), false));
        assert!(!super::parse_env_bool(Some("0"), true));
        assert!(!super::parse_env_bool(Some("False"), true));
        assert!(!super::parse_env_bool(Some("no"), true));
        assert!(!super::parse_env_bool(Some("off"), true));
        assert!(super::parse_env_bool(Some(""), true));
        assert!(!super::parse_env_bool(None, false));

        assert_eq!(super::parse_nav_timeout_ms(Some(" 45000 ")), Some(45_000));
        assert_eq!(super::parse_nav_timeout_ms(Some("0")), None);
        assert_eq!(super::parse_nav_timeout_ms(Some("abc")), None);
        assert_eq!(super::parse_nav_timeout_ms(None), None);
    }
}
