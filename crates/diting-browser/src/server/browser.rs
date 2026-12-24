//! Browser / cookie-jar factory for the acquire façade.
//!
//! Process-global shared jar, account-bound jars, cookie normalize/deserialize,
//! and the single-thread V8 runtime host used by every stateless handler.

use crate::browser::Browser;
use anyhow::{Context, Result};
use diting::diting_net::CookieJar;
use std::sync::Arc;

/// Build a browser instance.
/// `use_proxy` decides whether the upstream `DITING_PROXY` is applied. Domestic
/// sites should pass `false` (direct is faster and SOCKS5 often times out);
/// foreign sites that are blocked/unreachable directly pass `true`.
///
/// Auto-detection: if the target URL matches a known blocked domain, proxy is
/// used regardless of `use_proxy` flag (the site is unreachable without proxy).
pub fn build_browser(use_proxy: bool, url: &str, tls_fingerprint: Option<&str>) -> Result<Browser> {
    build_browser_with_jar(use_proxy, url, tls_fingerprint, true)
}

/// Process-global cookie jar shared by every stateless request handler. A
/// fresh incognito profile per request is a CAPTCHA magnet — anti-bot
/// systems score "first-ever visitor" traffic hardest, so reusing cookies
/// from prior visits (baidu/wappass tokens, cf_clearance-style grants)
/// measurably cuts challenge rates on repeat URLs.
static SHARED_COOKIE_JAR: std::sync::LazyLock<Arc<CookieJar>> = std::sync::LazyLock::new(|| {
    let jar = Arc::new(CookieJar::new());
    if crate::config::ephemeral() {
        return jar;
    }
    let path = cookie_store_path();
    // #65: DITING_STORE=0 reads as "don't touch the disk" but only switches
    // off the local store — this jar still restores and persists. Say so the
    // one time it matters (a bench run under STORE=0 carried 384 production
    // cookies without a hint).
    if !crate::store::is_enabled() {
        tracing::warn!(
            "DITING_STORE=0 switches off the local store only: the shared cookie jar still reads and writes {} — set DITING_EPHEMERAL=1 to keep every persistent face in memory",
            path.display()
        );
    }
    match jar.load_from_file(&path) {
        Ok(n) if n > 0 => {
            tracing::info!("restored {} cookies from {}", n, path.display());
        }
        // A corrupt or unreadable store must not silently reset (obscura#855
        // item 1 shape): the user would come back logged-out with no clue why.
        Ok(_) => {}
        Err(e) => tracing::warn!("cookie store load failed, starting fresh: {}", e),
    }
    jar
});

pub(crate) fn cookie_store_path() -> std::path::PathBuf {
    diting::env_knobs::cookie_store_path()
}

/// Persist the shared jar (best-effort; called after stateless requests).
pub fn persist_shared_cookies() {
    if crate::config::ephemeral() {
        return;
    }
    let path = cookie_store_path();
    if let Err(e) = SHARED_COOKIE_JAR.save_to_file(&path) {
        tracing::warn!("cookie store save failed: {}", e);
    }
}

/// [`build_browser`] variant that can opt out of the shared cookie jar
/// (isolation-sensitive flows pass `false`).
///
/// Only pins the whole Browser context to `DITING_PROXY` when the caller
/// explicitly requests `use_proxy == true`. Otherwise leaves `proxy_url`
/// unset so `StealthHttpClient` and `HttpClient` route EVERY request
/// (document + subresources) per-host through their dual pools via
/// `diting_env::routing::decide_route` + hedged racing / instant failover.
pub fn build_browser_with_jar(
    use_proxy: bool,
    _url: &str,
    tls_fingerprint: Option<&str>,
    share_cookies: bool,
) -> Result<Browser> {
    let stealth = diting::env_knobs::stealth_enabled();
    let mut builder = Browser::builder().stealth(stealth);
    if share_cookies {
        builder = builder.shared_cookie_jar(SHARED_COOKIE_JAR.clone());
    } else {
        // Interactive anonymous sessions get an isolated 8 MiB / 2 MiB HTTP
        // cache (matching CDP BrowserContext) so multi-step flows on heavy
        // SPAs do not re-download >512 KiB immutable vendor bundles on every
        // navigation.
        builder = builder.shared_http_cache(Arc::new(diting::diting_net::HttpCache::new()));
    }
    if let Some(fp) = tls_fingerprint {
        builder = builder.tls_fingerprint(fp);
    }
    if use_proxy {
        if let Some(proxy) = crate::config::proxy_from_env() {
            builder = builder.proxy(&proxy);
        }
    }
    Ok(builder.build()?)
}

/// [`build_browser`] variant bound to an account's private jar (account.rs).
/// Same shape as the shared-jar wiring, but the jar belongs to one named
/// login identity: concurrent same-account sessions share it (two tabs, one
/// profile), and nothing an account does ever lands in the anonymous
/// shared jar or another account's. `user_agent` is the identity's persona
/// UA — it reaches the HTTP transport and `navigator.userAgent` alike, and
/// the TLS emulation OS follows it, so the whole device shape stays
/// coherent.
pub fn build_browser_for_account(
    use_proxy: bool,
    _url: &str,
    tls_fingerprint: Option<&str>,
    jar: std::sync::Arc<CookieJar>,
    user_agent: Option<&str>,
) -> Result<Browser> {
    let stealth = diting::env_knobs::stealth_enabled();
    let mut builder = Browser::builder()
        .stealth(stealth)
        .shared_cookie_jar(jar)
        .shared_http_cache(Arc::new(diting::diting_net::HttpCache::new()));
    if let Some(ua) = user_agent {
        builder = builder.user_agent(ua);
    }
    if let Some(fp) = tls_fingerprint {
        builder = builder.tls_fingerprint(fp);
    }
    if use_proxy {
        if let Some(proxy) = crate::config::proxy_from_env() {
            builder = builder.proxy(&proxy);
        }
    }
    Ok(builder.build()?)
}

/// Build a browser bound to a CDP browser context's optional proxy override,
/// shared cookie jar, and context-level HTTP cache.
pub fn build_browser_for_context(
    use_proxy: bool,
    proxy_override: Option<&str>,
    proxy_bypass_list: Option<&str>,
    jar: Option<std::sync::Arc<CookieJar>>,
    http_cache: Option<std::sync::Arc<diting::diting_net::HttpCache>>,
    origin_ctx: Option<diting::SharedOriginContext>,
) -> Result<Browser> {
    let stealth = diting::env_knobs::stealth_enabled();
    let mut builder = Browser::builder().stealth(stealth);
    if let Some(jar) = jar {
        builder = builder.shared_cookie_jar(jar);
    }
    if let Some(cache) = http_cache {
        builder = builder.shared_http_cache(cache);
    }
    if let Some(octx) = origin_ctx {
        builder = builder.shared_origin_ctx(octx);
    }
    if let Some(proxy) = proxy_override.filter(|s| !s.trim().is_empty()) {
        builder = builder.proxy(proxy);
        if let Some(bypass) = proxy_bypass_list.filter(|s| !s.trim().is_empty()) {
            builder = builder.proxy_bypass_list(bypass);
        }
    } else if use_proxy {
        if let Some(proxy) = crate::config::proxy_from_env() {
            builder = builder.proxy(&proxy);
        }
    }
    Ok(builder.build()?)
}

/// Shared handle on the process-global cookie jar so Tier-1 HTTP probes and
/// Tier-2 browser sessions share cookies without double-fetching.
pub(crate) fn shared_cookie_jar() -> std::sync::Arc<CookieJar> {
    SHARED_COOKIE_JAR.clone()
}

/// Test-only handle on the process-global jar — the multi-account isolation
/// tests assert account jars never leak into it.
#[cfg(test)]
pub(crate) fn shared_cookie_jar_for_tests() -> std::sync::Arc<CookieJar> {
    SHARED_COOKIE_JAR.clone()
}

/// Native stack size for threads that host a V8 isolate. V8 counts its JS
/// frames against the hosting thread's native stack — minified SPA bundles
/// (juejin.cn class) recurse past what a default 2 MB thread survives
/// (`RangeError: Maximum call stack size exceeded` before the page renders).
/// Sized in config (`DITING_JS_STACK_MB`, default 32 MB); V8's own
/// ceiling is raised to match — see diting_js::runtime.
pub(crate) fn v8_stack_size() -> usize {
    crate::config::js_stack_mb() * 1024 * 1024
}

/// Run a browser operation on the unified isolate worker pool (blocking caller).
///
/// The V8 runtime holds `Rc<RefCell<…>>` state, which is `!Send`, so a `Page`
/// cannot be held across `.await` points on Tokio's multi-threaded runtime.
/// Dispatches directly onto `crate::runtime_pool`, sharing worker OS threads
/// and `SharedIsolateScope` with interactive sessions.
#[cfg(test)]
pub(crate) fn run_on_local_runtime<F, T>(f: F) -> Result<T>
where
    F: FnOnce(
            tokio::runtime::Handle,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>>>>
        + Send
        + 'static,
    T: Send + 'static,
{
    let nested = crate::runtime_pool::is_on_v8_worker_thread();
    if nested {
        // Nested calls from inside an active V8 worker thread spawn an ephemeral
        // thread so a saturated pool can never deadlock on itself.
        let handle = std::thread::Builder::new()
            .stack_size(v8_stack_size())
            .name("v8-page-nested".to_string())
            .spawn(move || {
                let _guard = crate::runtime_pool::V8WorkerThreadGuard::enter();
                run_on_local_runtime_ephemeral(f)
            })
            .context("failed to spawn nested V8 runtime thread")?;
        return handle
            .join()
            .unwrap_or_else(|panic| Err(anyhow::anyhow!("V8 runtime thread panicked: {panic:?}")));
    }
    let _permit = acquire_page_permit_blocking();
    let rx = crate::runtime_pool::spawn_oneshot_sync(f)
        .map_err(|e| anyhow::anyhow!("failed to schedule V8 runtime task: {e}"))?;
    rx.recv()
        .map_err(|_| anyhow::anyhow!("V8 runtime pool worker panicked or exited unexpectedly"))?
}

/// Async semaphore gating concurrent stateless V8 page executions
/// (`DITING_MAX_PAGES`, default `2 × cores`, min 4). Acquiring asynchronously
/// before dispatching onto `crate::runtime_pool` ensures queued requests park
/// as lightweight futures without touching Tokio's blocking thread pool.
static V8_PAGE_SEM: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| {
        Arc::new(tokio::sync::Semaphore::new(
            diting::env_knobs::max_stateless_pages(),
        ))
    });

#[cfg(test)]
fn acquire_page_permit_blocking() -> tokio::sync::OwnedSemaphorePermit {
    let sem = Arc::clone(&*V8_PAGE_SEM);
    if let Ok(p) = Arc::clone(&sem).try_acquire_owned() {
        return p;
    }
    match tokio::runtime::Handle::try_current() {
        Ok(h) => tokio::task::block_in_place(|| h.block_on(sem.acquire_owned())),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("v8 page gate runtime")
            .block_on(sem.acquire_owned()),
    }
    .expect("V8 page semaphore closed")
}

/// Acquire a [`V8_PAGE_SEM`] permit asynchronously and dispatch a `!Send` V8
/// page future directly onto the unified [`crate::runtime_pool`], eliminating
/// the old Tokio `spawn_blocking` double-hop.
pub(crate) async fn run_on_local_runtime_async<F, T>(f: F) -> Result<T>
where
    F: FnOnce(
            tokio::runtime::Handle,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>>>>
        + Send
        + 'static,
    T: Send + 'static,
{
    if crate::runtime_pool::is_on_v8_worker_thread() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .stack_size(v8_stack_size())
            .name("v8-page-nested".to_string())
            .spawn(move || {
                let _guard = crate::runtime_pool::V8WorkerThreadGuard::enter();
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    run_on_local_runtime_ephemeral(f)
                }));
                let _ = tx.send(match res {
                    Ok(r) => r,
                    Err(panic) => Err(anyhow::anyhow!("V8 runtime thread panicked: {panic:?}")),
                });
            })
            .context("failed to spawn nested V8 runtime thread")?;
        return rx
            .await
            .map_err(|_| anyhow::anyhow!("nested V8 runtime thread exited unexpectedly"))?;
    }
    let _permit = V8_PAGE_SEM
        .acquire()
        .await
        .map_err(|_| anyhow::anyhow!("V8 page gate closed"))?;
    let rx = crate::runtime_pool::spawn_oneshot(f)
        .map_err(|e| anyhow::anyhow!("failed to schedule V8 runtime task: {e}"))?;
    rx.await
        .map_err(|_| anyhow::anyhow!("V8 runtime pool worker panicked or exited unexpectedly"))?
}

fn run_on_local_runtime_ephemeral<F, T>(f: F) -> Result<T>
where
    F: FnOnce(
            tokio::runtime::Handle,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>>>>
        + Send
        + 'static,
    T: Send + 'static,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let local = tokio::task::LocalSet::new();
    let handle = runtime.handle().clone();
    let result = local.block_on(&runtime, f(handle));
    drop(local);
    diting::flush_runtime_pools(runtime.handle().id());
    runtime.shutdown_background();
    diting::clear_thread_caches();
    crate::release_mem::release_to_os();
    result
}

/// Inject request-supplied cookies into the browser's cookie jar before
/// navigation. Entries are `name=value` pairs scoped to the target URL's
/// host, or full Set-Cookie strings anchored at their own `Domain` —
/// needed for sites (e.g. WeChat articles, taobao shops) that gate
/// content behind a logged-in session cookie.
pub(crate) fn inject_cookies(browser: &Browser, cookies: &[String], target_url: &str) {
    if cookies.is_empty() {
        return;
    }
    tracing::debug!(
        "inject_cookies: {} cookies for {}",
        cookies.len(),
        target_url
    );
    let store = browser.cookies();
    for c in cookies {
        let (full, anchor) = normalize_cookie_entry(c, target_url);
        let _ = store.set(&full, &anchor);
    }
}

/// Strip synthetic `Domain=` attributes from `__Host-*` Set-Cookie export lines
/// after the caller has already extracted the anchor host URL. RFC 6265bis
/// forbids any `Domain` attribute on `__Host-` cookies, so exported lines
/// (`__Host-sid=x; Domain=shop.example.com; Path=/; Secure`) would otherwise be
/// silently dropped on session revive / account reload / import.
pub(crate) fn strip_domain_attr_for_host_prefix(entry: &str) -> String {
    let mut parts = entry.split(';');
    let Some(first) = parts.next() else {
        return entry.to_string();
    };
    let name = first.split_once('=').map(|(n, _)| n.trim()).unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    let is_host_prefix = name.len() >= 7 && name.as_bytes()[..7].eq_ignore_ascii_case(b"__host-");
    let has_host_only_marker = rest
        .iter()
        .any(|a| a.trim().eq_ignore_ascii_case("hostonly"));
    if !is_host_prefix && !has_host_only_marker {
        return entry.to_string();
    }
    let mut out = first.to_string();
    for attr in rest {
        let trimmed = attr.trim();
        let is_domain = trimmed
            .split_once('=')
            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("domain"));
        let is_host_only = trimmed.eq_ignore_ascii_case("hostonly");
        if !is_domain && !is_host_only {
            out.push(';');
            out.push_str(attr);
        }
    }
    out
}

/// Split a caller-supplied cookie entry into its full Set-Cookie form and
/// the URL to anchor it at. The jar validates `Domain` against the anchor
/// host (RFC 6265 §5.3), so an entry declaring `Domain=.tmall.com` must
/// anchor at tmall.com — anchoring it at the taobao.com page being opened
/// gets it silently dropped, which breaks exactly the cross-subdomain
/// restore that login-state injection exists for. Bare `name=value`
/// entries keep anchoring at the target URL's host.
pub(crate) fn normalize_cookie_entry(entry: &str, target_url: &str) -> (String, String) {
    let lower = entry.to_ascii_lowercase();
    if lower.contains("domain=") || lower.contains("path=") {
        let anchor = cookie_domain_attr(entry)
            .map(|d| format!("https://{}/", d.trim_start_matches('.')))
            .unwrap_or_else(|| target_url.to_string());
        (strip_domain_attr_for_host_prefix(entry), anchor)
    } else {
        let host = url::Url::parse(target_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default();
        (
            format!("{}; Domain={}; Path=/", entry, host),
            target_url.to_string(),
        )
    }
}

fn cookie_domain_attr(set_cookie: &str) -> Option<String> {
    set_cookie.split(';').skip(1).find_map(|attr| {
        let (k, v) = attr.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("domain")
            .then(|| v.trim().to_string())
    })
}

/// Deserialize a `cookies` field whose entries are either bare
/// `"name=value"` strings (the original shape) or CDP-style objects
/// `{"name","value","domain","path","secure","httpOnly","sameSite"}`.
/// Browser-exported login state arrives in the object shape, and a
/// string-only field silently drops every attribute except the value —
/// the domain most of all. Objects become full Set-Cookie strings here
/// so every downstream consumer (which all speak Set-Cookie) is
/// unaffected.
pub(crate) fn cookie_list_from_json<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize as _;
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    raw.into_iter()
        .map(|v| -> Result<String, D::Error> {
            let full = match v {
                serde_json::Value::String(s) => s,
                serde_json::Value::Object(m) => {
                    let name = m
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty());
                    let value = m.get("value").and_then(|v| v.as_str());
                    let (Some(name), Some(value)) = (name, value) else {
                        return Err(serde::de::Error::custom(format!(
                            "cookie object needs string \"name\" and \"value\", got keys: {:?}",
                            m.keys().collect::<Vec<_>>()
                        )));
                    };
                    let mut full = format!("{name}={value}");
                    for (key, attr) in [
                        ("domain", "Domain"),
                        ("path", "Path"),
                        ("sameSite", "SameSite"),
                    ] {
                        if let Some(val) = m
                            .get(key)
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            full.push_str(&format!("; {attr}={val}"));
                        }
                    }
                    for (key, attr) in [("secure", "Secure"), ("httpOnly", "HttpOnly")] {
                        if m.get(key).and_then(|v| v.as_bool()) == Some(true) {
                            full.push_str(&format!("; {attr}"));
                        }
                    }
                    full
                }
                other => {
                    return Err(serde::de::Error::custom(format!(
                        "cookie entries must be strings or objects, got: {other}"
                    )))
                }
            };
            Ok(full)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_on_local_runtime_does_not_block_on_orphaned_blocking_tasks() {
        let started = std::time::Instant::now();
        let out = run_on_local_runtime(|handle| {
            Box::pin(async move {
                let _orphan = handle.spawn_blocking(|| {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                });
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                Ok(42usize)
            })
        })
        .expect("runtime call should succeed");
        assert_eq!(out, 42);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(800),
            "orphaned spawn_blocking (e.g. cancelled subresource DNS) must not block runtime teardown, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn normalize_cookie_entry_strips_domain_for_host_prefix_cookies() {
        let (full, anchor) = normalize_cookie_entry(
            "__Host-sid=abc; Domain=shop.example.com; Path=/; Secure; HttpOnly",
            "https://other.example.com/",
        );
        assert_eq!(anchor, "https://shop.example.com/");
        assert!(
            !full.to_ascii_lowercase().contains("domain="),
            "Domain attribute must be stripped for __Host- cookies: {full}"
        );
        assert!(full.contains("__Host-sid=abc"));
        assert!(full.contains("Secure"));
        assert!(full.contains("Path=/"));

        let jar = CookieJar::new();
        let url = url::Url::parse(&anchor).unwrap();
        jar.set_cookie(&full, &url);
        assert!(
            jar.get_cookie_header(&url).contains("__Host-sid=abc"),
            "stripped __Host- cookie must be accepted by CookieJar"
        );
    }

    #[tokio::test]
    async fn run_on_local_runtime_async_uses_unified_pool_and_releases_permit_on_panic() {
        let on_worker = run_on_local_runtime_async(|_h| {
            Box::pin(async { Ok(crate::runtime_pool::is_on_v8_worker_thread()) })
        })
        .await
        .expect("run_on_local_runtime_async must succeed");
        assert!(
            on_worker,
            "async stateless V8 jobs must execute directly on the unified runtime_pool worker thread"
        );
        // Even if the task panics, the semaphore permit is released and the
        // worker is cordoned without poisoning subsequent requests.
        let panicked = run_on_local_runtime_async::<_, ()>(|_h| {
            Box::pin(async { panic!("intentional test panic") })
        })
        .await;
        assert!(panicked.is_err());
        let after = run_on_local_runtime_async(|_h| Box::pin(async { Ok(123usize) }))
            .await
            .expect("semaphore permit and pool must remain healthy after panic");
        assert_eq!(after, 123);
    }
}
