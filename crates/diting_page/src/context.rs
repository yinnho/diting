use std::path::PathBuf;
use std::sync::Arc;

use diting_net::{CookieJar, HttpCache, HttpClient};

pub struct BrowserContext {
    /// Context label (upstream names contexts for CDP Target.setAutoAttach
    /// events; the CDP bridge reads it for browserContextId fields).
    pub id: String,
    pub cookie_jar: Arc<CookieJar>,
    pub http_client: Arc<HttpClient>,
    pub user_agent: String,
    pub proxy_url: Option<String>,
    /// Persona flags: stealth gates tracker-blocking at HttpClient
    /// construction and the lazy wreq client in page.rs. tls_fingerprint
    /// selects the wreq Emulation for that client (stealth builds only),
    /// so plain builds see both as unread.
    pub stealth: bool,
    pub storage_dir: Option<PathBuf>,
    /// When true, the http client allows fetching localhost / RFC1918 /
    /// link-local addresses. Set via `--allow-private-network` (issue #33).
    /// file:// reads are NOT gated here: that switch is process-global
    /// (`diting_net::client::allow_file_access`, threat model = the
    /// operator's filesystem on a 0.0.0.0-bound server), while
    /// private-network is the broader SSRF gate from issue #4.
    // gate is enforced at HttpClient construction; field kept for introspection
    pub allow_private_network: bool,
    /// TLS fingerprint name override (stealth mode only): "chrome157",
    /// "firefox133", etc. None → the chrome-target default. Kept as a String
    /// (not the `Emulation` enum) so the field exists regardless of the
    /// `stealth` feature; parsed into an `Emulation` lazily in the stealth client.
    pub tls_fingerprint: Option<String>,
}

impl BrowserContext {
    /// Variant that also accepts the `allow_private_network` opt-in and a TLS
    /// fingerprint override. All pre-existing constructors default
    /// `allow_private_network` to `false` and `tls_fingerprint` to None; callers
    /// that want the CLI's `--allow-private-network` (issue #33) behaviour or a
    /// custom TLS fingerprint go through here.
    pub fn with_storage_and_network(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
        storage_dir: Option<PathBuf>,
        allow_private_network: bool,
        tls_fingerprint: Option<String>,
    ) -> Self {
        Self::_new_inner(
            id,
            proxy_url,
            stealth,
            user_agent,
            storage_dir,
            allow_private_network,
            tls_fingerprint,
        )
    }

    fn _new_inner(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
        storage_dir: Option<PathBuf>,
        allow_private_network: bool,
        tls_fingerprint: Option<String>,
    ) -> Self {
        Self::_new_with_jar(
            id,
            proxy_url,
            stealth,
            user_agent,
            storage_dir,
            allow_private_network,
            tls_fingerprint,
            None,
            None,
        )
    }

    /// Like `_new_inner` but reuses a caller-owned cookie jar instead of
    /// creating a fresh one. The stateless HTTP handlers share one
    /// process-global jar this way so repeat visits to a site look like the
    /// same returning client rather than a brand-new incognito profile on
    /// every request (fresh profiles maximize anti-bot CAPTCHA triggers).
    #[allow(clippy::too_many_arguments)] // client-construction plumbing — see run_tokens
    pub fn with_shared_cookie_jar(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
        storage_dir: Option<PathBuf>,
        allow_private_network: bool,
        tls_fingerprint: Option<String>,
        cookie_jar: Arc<CookieJar>,
    ) -> Self {
        Self::_new_with_jar(
            id,
            proxy_url,
            stealth,
            user_agent,
            storage_dir,
            allow_private_network,
            tls_fingerprint,
            Some(cookie_jar),
            None,
        )
    }

    /// Like `with_shared_cookie_jar` but also allows sharing a BrowserContext-scoped
    /// HTTP cache across sibling pages while keeping per-page memory cache and
    /// `Network.setCacheDisabled` state isolated.
    #[allow(clippy::too_many_arguments)]
    pub fn with_shared_network_state(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
        storage_dir: Option<PathBuf>,
        allow_private_network: bool,
        tls_fingerprint: Option<String>,
        cookie_jar: Option<Arc<CookieJar>>,
        http_cache: Option<Arc<HttpCache>>,
    ) -> Self {
        Self::_new_with_jar(
            id,
            proxy_url,
            stealth,
            user_agent,
            storage_dir,
            allow_private_network,
            tls_fingerprint,
            cookie_jar,
            http_cache,
        )
    }

    #[allow(clippy::too_many_arguments)] // client-construction plumbing — see run_tokens
    fn _new_with_jar(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
        storage_dir: Option<PathBuf>,
        allow_private_network: bool,
        tls_fingerprint: Option<String>,
        cookie_jar: Option<Arc<CookieJar>>,
        http_cache: Option<Arc<HttpCache>>,
    ) -> Self {
        let cookie_jar = cookie_jar.unwrap_or_else(|| Arc::new(CookieJar::new()));

        // Restore cookies from disk if storage_dir is configured
        if let Some(ref dir) = storage_dir {
            let cookie_path = dir.join("cookies.json");
            if cookie_path.exists() {
                match cookie_jar.load_from_file(&cookie_path) {
                    Ok(n) if n > 0 => {
                        tracing::info!("Loaded {} cookies from {}", n, cookie_path.display());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(
                            "Failed to load cookies from {}: {}",
                            cookie_path.display(),
                            e
                        );
                    }
                }
            }
        }

        let mut client = HttpClient::with_full_options(
            cookie_jar.clone(),
            proxy_url.as_deref(),
            allow_private_network,
        );
        if let Some(cache) = http_cache {
            client.set_shared_http_cache(cache);
        }
        if stealth {
            // DITING_BLOCK_TRACKERS=0 unwelds tracker blocking from
            // stealth on both transports (obscura#995); unset keeps the
            // documented stealth default.
            client.block_trackers = diting_net::blocklist::block_trackers_from_env();
            // #116: on a stealth page subresources and the JS fetch()/XHR
            // hops ride the wreq emulation stack too — one jar behind one
            // JA3, matching the navigation's handshake. The fingerprint
            // feeds that transport, so every stack this context can
            // present agrees.
            client.rides_stealth = true;
            client.tls_fingerprint = tls_fingerprint.clone();
        }
        // Resolution chain: explicit per-context UA → DITING_UA → the
        // fingerprint pool's stable default (the chrome-target macOS Chrome
        // UA; pin or rotate via DITING_PROFILE / DITING_ROTATE_PROFILE; see
        // profiles.rs).
        let resolved_ua = user_agent.unwrap_or_else(|| {
            std::env::var("DITING_UA")
                .unwrap_or_else(|_| crate::profiles::select_profile().user_agent.to_string())
        });
        // Sync the http client's UA at construction so navigation requests pick it
        // up before any async setup runs. The lock has no other holders here, so
        // try_write always succeeds; we fall back silently if it ever fails.
        if let Ok(mut guard) = client.user_agent.try_write() {
            *guard = resolved_ua.clone();
        }
        let http_client = Arc::new(client);
        BrowserContext {
            id,
            cookie_jar,
            http_client,
            user_agent: resolved_ua,
            proxy_url,
            stealth,
            storage_dir,
            allow_private_network,
            tls_fingerprint,
        }
    }

    pub fn with_options(id: String, proxy_url: Option<String>, stealth: bool) -> Self {
        Self::with_full_options(id, proxy_url, stealth, None)
    }

    pub fn with_full_options(
        id: String,
        proxy_url: Option<String>,
        stealth: bool,
        user_agent: Option<String>,
    ) -> Self {
        Self::_new_inner(id, proxy_url, stealth, user_agent, None, false, None)
    }

    /// Create a context with the same browser configuration but independent
    /// mutable network state (claimed from upstream obscura-browser). Persistent
    /// copies start with the template's current cookies; incognito copies start
    /// empty and never write to the template's storage directory. Used by the
    /// CDP bridge for `Target.createBrowserContext` and per-connection
    /// isolation.
    pub fn isolated_copy(&self, id: String, persistent: bool) -> Self {
        let cookie_jar = Arc::new(CookieJar::new());
        if persistent {
            cookie_jar.set_cookies_from_cdp(self.cookie_jar.get_all_cookies());
        }

        let mut client = HttpClient::with_full_options(
            cookie_jar.clone(),
            self.proxy_url.as_deref(),
            self.allow_private_network,
        );
        if self.stealth {
            client.block_trackers = diting_net::blocklist::block_trackers_from_env();
            // #116: the copy keeps the template's scripted-transport posture
            // (see `_new_with_jar`) so a CDP-isolated context presents the
            // same handshake on both document and script hops.
            client.rides_stealth = true;
            client.tls_fingerprint = self.tls_fingerprint.clone();
        }
        if let Ok(mut guard) = client.user_agent.try_write() {
            *guard = self.user_agent.clone();
        }

        BrowserContext {
            id,
            cookie_jar,
            http_client: Arc::new(client),
            user_agent: self.user_agent.clone(),
            proxy_url: self.proxy_url.clone(),
            stealth: self.stealth,
            storage_dir: persistent.then(|| self.storage_dir.clone()).flatten(),
            allow_private_network: self.allow_private_network,
            tls_fingerprint: self.tls_fingerprint.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn with_full_options_propagates_user_agent_to_http_client() {
        let ctx = BrowserContext::with_full_options(
            "test".to_string(),
            None,
            false,
            Some("Custom-UA/1.0".to_string()),
        );
        assert_eq!(ctx.user_agent, "Custom-UA/1.0");
        let client_ua = ctx.http_client.user_agent.read().await.clone();
        assert_eq!(client_ua, "Custom-UA/1.0");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn with_full_options_falls_back_to_chrome_default() {
        let ctx = BrowserContext::with_full_options("test".to_string(), None, false, None);
        assert!(ctx.user_agent.contains("Chrome"));
        let client_ua = ctx.http_client.user_agent.read().await.clone();
        assert!(client_ua.contains("Chrome"));
        assert_eq!(ctx.user_agent, client_ua);
    }

    // obscura#995: stealth welds tracker blocking on, and the env release
    // must unwind it on the context's plain transport too (the stealth
    // transport reads the same env at its own construction).
    #[tokio::test(flavor = "current_thread")]
    async fn stealth_context_block_trackers_honors_env_release() {
        let _guard = crate::PRIVATE_NET_ENV_LOCK.lock().unwrap();
        std::env::remove_var("DITING_BLOCK_TRACKERS");
        let ctx = BrowserContext::with_full_options("t".to_string(), None, true, None);
        assert!(
            ctx.http_client.block_trackers,
            "stealth default blocks trackers"
        );

        std::env::set_var("DITING_BLOCK_TRACKERS", "0");
        let ctx = BrowserContext::with_full_options("t".to_string(), None, true, None);
        std::env::remove_var("DITING_BLOCK_TRACKERS");
        assert!(
            !ctx.http_client.block_trackers,
            "env=0 unwelds tracker blocking"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn with_options_keeps_default_user_agent() {
        let ctx = BrowserContext::with_options("test".to_string(), None, false);
        assert!(ctx.user_agent.contains("Chrome"));
    }
}
