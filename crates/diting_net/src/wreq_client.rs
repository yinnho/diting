//! Thin compatibility facade around [`crate::client::HttpClient`] with
//! `rides_stealth = true` (single transport stack parameterized by
//! [`crate::client::WireProfile`]).
//!
//! All TLS emulation, header assembly, `HostGate` circuit breaking, hedging,
//! redirect resolution, and SSRF protection live in `client::transport`.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use url::Url;

use crate::WireResponseMeta;
use crate::client::transport::FetchPipelineSpec;
use crate::client::{HttpClient, NetError, ResourceType, Response};
use crate::cookies::CookieJar;

#[path = "wreq_client_profile.rs"]
pub(crate) mod wreq_client_profile;

#[cfg(test)]
use wreq_client_profile::fingerprint_family_version;
pub use wreq_client_profile::{
    CLAIMED_CHROME_MAJOR, DEFAULT_TLS_FINGERPRINT, STEALTH_USER_AGENT, chrome_client_builder,
    emulation_os_for_ua, parse_tls_fingerprint, ua_browser_version, warn_on_ua_tls_mismatch,
};

/// Stealth-configured [`HttpClient`] facade preserving the ergonomic
/// constructor/field surface used by standalone callers and unit tests without
/// duplicating any transport state or fetch pipeline logic.
pub struct StealthHttpClient {
    inner: HttpClient,
    pub cookie_jar: Arc<CookieJar>,
    pub allow_private_network: Arc<AtomicBool>,
    pub block_trackers: bool,
    pub host_gate: Arc<Mutex<crate::host_gate::HostGate>>,
}

impl StealthHttpClient {
    pub fn new(cookie_jar: Arc<CookieJar>) -> Self {
        Self::with_proxy(cookie_jar, None)
    }

    pub fn with_proxy(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        Self::with_proxy_and_os(cookie_jar, proxy_url, None)
    }

    pub fn with_proxy_and_os(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
    ) -> Self {
        Self::with_proxy_and_emulation(
            cookie_jar,
            proxy_url,
            os_override,
            parse_tls_fingerprint(DEFAULT_TLS_FINGERPRINT)
                .unwrap_or_else(diting_env::chrome_target::target_tls_profile),
        )
    }

    pub fn with_proxy_and_emulation(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
    ) -> Self {
        Self::from_inner(HttpClient::with_stealth_profile(
            cookie_jar,
            proxy_url,
            os_override,
            emulation,
            true,
        ))
    }

    pub fn with_proxy_and_emulation_fresh(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
    ) -> Self {
        Self::from_inner(HttpClient::with_stealth_profile(
            cookie_jar,
            proxy_url,
            os_override,
            emulation,
            false,
        ))
    }

    fn from_inner(inner: HttpClient) -> Self {
        let cookie_jar = inner.cookie_jar.clone();
        let allow_private_network = inner.allow_private_network_atomic.clone();
        let block_trackers = inner.block_trackers;
        let host_gate = inner.host_gate.clone();
        Self {
            inner,
            cookie_jar,
            allow_private_network,
            block_trackers,
            host_gate,
        }
    }

    #[cfg(test)]
    fn resolve_direct_client(&self) -> diting_wire::Client {
        let ua = self
            .inner
            .user_agent
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| wreq_client_profile::effective_env_ua());
        let profile = self.inner.resolve_wire_profile(&ua);
        (*self.inner.resolve_direct_wire_client(profile)).clone()
    }

    pub async fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.run(
            url,
            None,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Document,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    pub async fn fetch_navigation(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.run(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Document,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    pub async fn fetch_subresource(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.run(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Image,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    pub async fn fetch_script(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.run(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Script,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_with_body(
        &self,
        url: &Url,
        referrer: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        self.fetch_with_body_and_initiator(
            url,
            referrer,
            None,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_with_body_and_initiator(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.run(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_single_hop_with_body_and_initiator(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.run(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
            false,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_single_hop_with_meta(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<(Response, WireResponseMeta), NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.run(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
            false,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_override: Option<&str>,
        method: diting_wire::Method,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
        resource_type: ResourceType,
        follow_redirects: bool,
        auto_decompress: bool,
    ) -> Result<(Response, WireResponseMeta), NetError> {
        let mut spec = FetchPipelineSpec::standard(method, url, resource_type);
        spec.body = body;
        spec.content_type = content_type;
        spec.referrer = referrer;
        spec.initiator_override = initiator_override;
        spec.request_headers = request_headers;
        spec.include_cookies = include_cookies;
        spec.follow_redirects = follow_redirects;
        spec.auto_decompress = auto_decompress;
        spec.use_cache = false;
        spec.block_trackers_override = Some(self.block_trackers);
        self.inner
            .execute_fetch_pipeline(spec)
            .await
            .map(|(r, m, _)| (r, m))
    }

    pub async fn set_extra_headers(&self, headers: HashMap<String, String>) {
        self.inner.set_extra_headers(headers).await;
    }

    pub async fn set_user_agent(&self, ua: &str) {
        self.inner.set_user_agent(ua).await;
    }

    pub async fn set_accept_language(&self, lang: &str) {
        self.inner.set_accept_language(lang).await;
    }

    pub async fn restore_accept_language(&self, lang: &str, pinned: bool) {
        self.inner.restore_accept_language(lang, pinned).await;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pool_tests {
    use super::*;
    use crate::client::pool::{ClientPoolRoute, ClientTlsProfile};
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn pool_count_for(
        route: &ClientPoolRoute,
        os: diting_profiles::Platform,
        emulation: diting_profiles::Profile,
    ) -> usize {
        crate::client::pool::count_matching(|k| {
            &k.spec.route == route
                && k.spec.tls
                    == ClientTlsProfile::Emulated {
                        profile: emulation,
                        platform: os,
                    }
        })
    }

    #[test]
    fn direct_client_pools_by_ssrf_posture_and_fresh_stays_unpooled() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let os = diting_profiles::Platform::IOS;
        let emu = diting_profiles::Profile::Firefox133;
        let route_strict = ClientPoolRoute::Direct {
            allow_private_network: false,
        };
        let route_priv = ClientPoolRoute::Direct {
            allow_private_network: true,
        };

        let jar = Arc::new(CookieJar::new());
        let c1 = StealthHttpClient::with_proxy_and_emulation(Arc::clone(&jar), None, Some(os), emu);
        let c2 = StealthHttpClient::with_proxy_and_emulation(Arc::clone(&jar), None, Some(os), emu);
        let _ = c1.resolve_direct_client();
        let _ = c2.resolve_direct_client();
        assert_eq!(
            pool_count_for(&route_strict, os, emu),
            1,
            "two pooled clients in the same BrowserContext must reuse one pool entry"
        );
        assert_eq!(
            pool_count_for(&route_priv, os, emu),
            0,
            "strict sessions must not populate allow_private_network=true slot"
        );

        let c_other_ctx = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        let _ = c_other_ctx.resolve_direct_client();
        assert_eq!(
            pool_count_for(&route_strict, os, emu),
            2,
            "distinct CookieJar contexts must isolate connection & TLS ticket pools"
        );

        c2.allow_private_network.store(true, Ordering::Relaxed);
        let _ = c2.resolve_direct_client();
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);
        assert_eq!(pool_count_for(&route_strict, os, emu), 2);

        let fresh_os = diting_profiles::Platform::Android;
        let fresh_emu = diting_profiles::Profile::Safari17_5;
        let fresh = StealthHttpClient::with_proxy_and_emulation_fresh(
            Arc::new(CookieJar::new()),
            None,
            Some(fresh_os),
            fresh_emu,
        );
        let _ = fresh.resolve_direct_client();
        assert_eq!(
            pool_count_for(&route_strict, fresh_os, fresh_emu),
            0,
            "with_proxy_and_emulation_fresh must stay unpooled"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn flush_idle_pools_clears_stealth_direct_entry_and_rebuilds_on_next_request() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                });
            }
        });

        let os = diting_profiles::Platform::IOS;
        let emu = diting_profiles::Profile::Safari18;
        let route_priv = ClientPoolRoute::Direct {
            allow_private_network: true,
        };
        let url = Url::parse(&format!("http://127.0.0.1:{port}/ping")).unwrap();

        let jar = Arc::new(CookieJar::new());
        let c1 = StealthHttpClient::with_proxy_and_emulation(Arc::clone(&jar), None, Some(os), emu);
        c1.allow_private_network.store(true, Ordering::Relaxed);
        let r1 = c1.fetch(&url).await.expect("initial direct fetch");
        assert_eq!(r1.status, 200);
        assert_eq!(r1.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        crate::flush_idle_pools();
        assert_eq!(
            pool_count_for(&route_priv, os, emu),
            0,
            "flush_idle_pools must clear client pool"
        );

        let r2 = c1.fetch(&url).await.expect("post-flush direct fetch");
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        let c2 = StealthHttpClient::with_proxy_and_emulation(Arc::clone(&jar), None, Some(os), emu);
        c2.allow_private_network.store(true, Ordering::Relaxed);
        let r3 = c2.fetch(&url).await.expect("same-context direct fetch");
        assert_eq!(r3.status, 200);
        assert_eq!(r3.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        let c3 = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        c3.allow_private_network.store(true, Ordering::Relaxed);
        let r4 = c3.fetch(&url).await.expect("other-context direct fetch");
        assert_eq!(r4.status, 200);
        assert_eq!(r4.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 2);

        server.abort();
    }

    #[test]
    fn stealth_pools_isolate_separate_current_thread_runtimes_and_flush_on_exit() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let os = diting_profiles::Platform::MacOS;
        let emu = diting_profiles::Profile::Chrome136;
        let route = ClientPoolRoute::Direct {
            allow_private_network: true,
        };
        crate::flush_idle_pools();

        let rt1 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let rt2 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id1 = rt1.handle().id();
        let id2 = rt2.handle().id();
        assert_ne!(id1, id2);

        let shared_jar = Arc::new(CookieJar::new());
        rt1.block_on(async {
            let c1 = StealthHttpClient::with_proxy_and_emulation(
                Arc::clone(&shared_jar),
                None,
                Some(os),
                emu,
            );
            c1.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c1.resolve_direct_client();
            let c1b = StealthHttpClient::with_proxy_and_emulation(
                Arc::clone(&shared_jar),
                None,
                Some(os),
                emu,
            );
            c1b.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c1b.resolve_direct_client();
        });
        assert_eq!(pool_count_for(&route, os, emu), 1);

        rt2.block_on(async {
            let c2 = StealthHttpClient::with_proxy_and_emulation(
                Arc::clone(&shared_jar),
                None,
                Some(os),
                emu,
            );
            c2.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c2.resolve_direct_client();
        });
        assert_eq!(
            pool_count_for(&route, os, emu),
            2,
            "separate current_thread runtimes must not share a pool entry"
        );

        crate::flush_runtime_pools(id1);
        drop(rt1);
        assert_eq!(pool_count_for(&route, os, emu), 1);

        rt2.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let srv = tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                }
            });
            let c2 = StealthHttpClient::with_proxy_and_emulation(
                Arc::new(CookieJar::new()),
                None,
                Some(os),
                emu,
            );
            c2.allow_private_network.store(true, Ordering::Relaxed);
            let url = Url::parse(&format!("http://127.0.0.1:{port}/rt2")).unwrap();
            let resp = c2.fetch(&url).await.expect("rt2 fetch after rt1 exit");
            assert_eq!(resp.status, 200);
            assert_eq!(resp.body, b"ok");
            srv.abort();
        });

        crate::flush_runtime_pools(id2);
        drop(rt2);
        assert_eq!(pool_count_for(&route, os, emu), 0);
    }

    #[test]
    fn wave_a7_default_stealth_os_matches_default_ua() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct UaRestore(Option<std::ffi::OsString>);
        impl Drop for UaRestore {
            fn drop(&mut self) {
                match &self.0 {
                    // SAFETY: serialized under `crate::ENV_LOCK`.
                    Some(v) => unsafe { std::env::set_var("DITING_UA", v) },
                    None => unsafe { std::env::remove_var("DITING_UA") },
                }
            }
        }
        let default_ua = diting_env::chrome_target::UA_DEFAULT;
        assert_eq!(
            emulation_os_for_ua(default_ua),
            diting_profiles::Platform::MacOS
        );
        let _restore = UaRestore(std::env::var_os("DITING_UA"));
        // SAFETY: serialized under `crate::ENV_LOCK`.
        unsafe { std::env::remove_var("DITING_UA") };
        let resolved = wreq_client_profile::effective_env_ua();
        assert_eq!(resolved, default_ua);
        assert_eq!(
            emulation_os_for_ua(&resolved),
            diting_profiles::Platform::MacOS
        );
    }
}
