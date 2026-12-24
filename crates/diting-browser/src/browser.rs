use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use diting::diting_browser::BrowserContext;
use diting::diting_net::{CookieJar, HttpCache};

use crate::config::BrowserConfig;
use crate::cookie::CookieStore;
use crate::error::Error;
use crate::page::Page;

static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

pub struct Browser {
    context: Arc<BrowserContext>,
    cookie_jar: Arc<CookieJar>,
}

impl Browser {
    pub fn build(config: BrowserConfig) -> Result<Self, Error> {
        let context = if config.shared_cookie_jar.is_some()
            || config.shared_http_cache.is_some()
            || config.shared_origin_ctx.is_some()
            || config.proxy_bypass_list.is_some()
        {
            BrowserContext::with_shared_network_state_and_bypass(
                "api".to_string(),
                config.proxy,
                config.proxy_bypass_list,
                config.stealth,
                config.user_agent,
                config.storage_dir.clone(),
                false,
                config.tls_fingerprint.clone(),
                config.shared_cookie_jar.clone(),
                config.shared_http_cache.clone(),
                config.shared_origin_ctx.clone(),
            )
        } else {
            BrowserContext::with_storage_and_network(
                "api".to_string(),
                config.proxy,
                config.stealth,
                config.user_agent,
                config.storage_dir.clone(),
                false,
                config.tls_fingerprint.clone(),
            )
        };

        let context = Arc::new(context);
        let cookie_jar = context.cookie_jar.clone();

        Ok(Browser {
            context,
            cookie_jar,
        })
    }

    pub fn builder() -> BrowserBuilder {
        BrowserBuilder::default()
    }

    pub async fn new_page(&self) -> Result<Page, Error> {
        let id = NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed);
        let page = diting::diting_browser::Page::new(format!("page-{}", id), self.context.clone());
        Ok(Page::new(page, self.context.clone()))
    }

    /// Access the cookie store for this browser session.
    pub fn cookies(&self) -> CookieStore {
        CookieStore::new(self.cookie_jar.clone())
    }

    /// Direct handle on the underlying `CookieJar` for lossless structured
    /// cookie restore (`cookies_v2`, preserving `host_only` and `__Host-`
    /// prefixes across session revival and cloning).
    pub fn cookie_jar(&self) -> Arc<CookieJar> {
        self.cookie_jar.clone()
    }
}

#[derive(Default)]
pub struct BrowserBuilder {
    config: BrowserConfig,
}

impl BrowserBuilder {
    pub fn proxy(mut self, proxy: impl Into<String>) -> Self {
        self.config.proxy = Some(proxy.into());
        self
    }
    pub fn proxy_bypass_list(mut self, bypass: impl Into<String>) -> Self {
        self.config.proxy_bypass_list = Some(bypass.into());
        self
    }
    pub fn stealth(mut self, stealth: bool) -> Self {
        self.config.stealth = stealth;
        self
    }
    // Per-instance UA override (env DITING_UA covers the process-wide
    // case): the account layer passes each identity's persona UA here.
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.config.user_agent = Some(ua.into());
        self
    }
    /// Override the TLS fingerprint (stealth mode only). Accepts names like
    /// "chrome145", "firefox133", "safari17_5", "edge145".
    pub fn tls_fingerprint(mut self, fp: impl Into<String>) -> Self {
        self.config.tls_fingerprint = Some(fp.into());
        self
    }
    /// Share a process-global cookie jar across browser instances.
    pub fn shared_cookie_jar(mut self, jar: Arc<CookieJar>) -> Self {
        self.config.shared_cookie_jar = Some(jar);
        self
    }
    /// Share a BrowserContext-scoped HTTP cache across sibling targets.
    pub fn shared_http_cache(mut self, cache: Arc<HttpCache>) -> Self {
        self.config.shared_http_cache = Some(cache);
        self
    }
    /// Share a BrowserContext-scoped origin context across sibling pages/popups.
    pub fn shared_origin_ctx(mut self, origin_ctx: diting::SharedOriginContext) -> Self {
        self.config.shared_origin_ctx = Some(origin_ctx);
        self
    }
    pub fn build(self) -> Result<Browser, Error> {
        Browser::build(self.config)
    }
}
