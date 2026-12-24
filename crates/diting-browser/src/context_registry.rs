//! Unified isolated browser-context registry shared by CDP
//! (`Target.createBrowserContext` / `CONTEXT_ID`) and WebDriver (`WdSession`)
//! (Wave L4 — eliminates parallel context/jar/cache/partition registries).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use diting::diting_net::{CookieJar, HttpCache};
use diting::SharedOriginContext;

/// One isolated browser context owning its cookie jar, HTTP cache, shared
/// origin context (blobs/broadcast/OPFS/locks/SharedWorkers), optional proxy
/// override, storage partition prefixes, owner tag, and activity clock.
#[derive(Clone)]
pub(crate) struct IsolatedContext {
    pub id: String,
    pub is_default: bool,
    pub owner: Option<u64>,
    pub cookie_jar: Arc<CookieJar>,
    pub http_cache: Arc<HttpCache>,
    pub origin_ctx: SharedOriginContext,
    pub proxy: Option<String>,
    pub proxy_bypass_list: Option<String>,
    pub storage_partition: String,
    pub clear_prefixes: Vec<String>,
    pub last_active: Instant,
}

impl IsolatedContext {
    /// Clear all storage partitions registered for this context.
    pub(crate) fn clear_storage(&self) {
        for prefix in &self.clear_prefixes {
            diting::diting_js::ops::clear_storage_partition(prefix);
        }
    }
}

/// Shared registry for isolated multi-tab browser contexts across protocol
/// faces (CDP and WebDriver).
#[derive(Default)]
pub(crate) struct BrowserContextRegistry {
    entries: HashMap<String, IsolatedContext>,
}

impl BrowserContextRegistry {
    /// Construct an unregistered isolated context (for callers that must defer
    /// registration until async engine creation commits, avoiding leaked
    /// registry entries on HTTP disconnect).
    pub(crate) fn new_isolated(
        id: String,
        owner: Option<u64>,
        proxy: Option<String>,
        storage_partition: String,
        clear_prefixes: Vec<String>,
    ) -> IsolatedContext {
        IsolatedContext {
            id,
            is_default: false,
            owner,
            cookie_jar: Arc::new(CookieJar::new()),
            http_cache: Arc::new(HttpCache::new()),
            origin_ctx: SharedOriginContext::new(),
            proxy,
            proxy_bypass_list: None,
            storage_partition,
            clear_prefixes,
            last_active: Instant::now(),
        }
    }

    /// Insert a previously constructed [`IsolatedContext`].
    pub(crate) fn insert(&mut self, ctx: IsolatedContext) {
        self.entries.insert(ctx.id.clone(), ctx);
    }

    /// Register a new isolated (non-default) browser context with fresh cookie
    /// jar and HTTP cache.
    pub(crate) fn create(
        &mut self,
        id: String,
        owner: Option<u64>,
        proxy: Option<String>,
        storage_partition: String,
        clear_prefixes: Vec<String>,
    ) -> &IsolatedContext {
        let ctx = Self::new_isolated(id.clone(), owner, proxy, storage_partition, clear_prefixes);
        self.entries.insert(id.clone(), ctx);
        self.entries.get(&id).expect("just inserted")
    }

    /// Return `(cookie_jar, http_cache, origin_ctx, proxy)` for `id`, lazily
    /// creating a default-context entry when `is_default` is true and absent.
    pub(crate) fn ensure_resources(
        &mut self,
        id: &str,
        is_default: bool,
    ) -> (
        Arc<CookieJar>,
        Arc<HttpCache>,
        SharedOriginContext,
        Option<String>,
    ) {
        let entry = self
            .entries
            .entry(id.to_string())
            .or_insert_with(|| IsolatedContext {
                id: id.to_string(),
                is_default,
                owner: None,
                cookie_jar: Arc::new(CookieJar::new()),
                http_cache: Arc::new(HttpCache::new()),
                origin_ctx: SharedOriginContext::new(),
                proxy: None,
                proxy_bypass_list: None,
                storage_partition: String::new(),
                clear_prefixes: Vec::new(),
                last_active: Instant::now(),
            });
        (
            entry.cookie_jar.clone(),
            entry.http_cache.clone(),
            entry.origin_ctx.clone(),
            entry.proxy.clone(),
        )
    }

    pub(crate) fn contains_non_default(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|c| !c.is_default)
    }

    pub(crate) fn non_default_len(&self) -> usize {
        self.entries.values().filter(|c| !c.is_default).count()
    }

    pub(crate) fn non_default_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .entries
            .values()
            .filter(|c| !c.is_default)
            .map(|c| c.id.clone())
            .collect();
        ids.sort();
        ids
    }

    pub(crate) fn set_proxy_bypass_list(&mut self, id: &str, bypass: Option<String>) {
        if let Some(c) = self.entries.get_mut(id) {
            c.proxy_bypass_list = bypass;
        }
    }

    pub(crate) fn proxy_bypass_list(&self, id: &str) -> Option<String> {
        self.entries
            .get(id)
            .and_then(|c| c.proxy_bypass_list.clone())
    }

    pub(crate) fn get(&self, id: &str) -> Option<&IsolatedContext> {
        self.entries.get(id)
    }

    pub(crate) fn jar(&self, id: &str) -> Option<Arc<CookieJar>> {
        self.entries.get(id).map(|c| c.cookie_jar.clone())
    }

    pub(crate) fn cache(&self, id: &str) -> Option<Arc<HttpCache>> {
        self.entries.get(id).map(|c| c.http_cache.clone())
    }

    pub(crate) fn touch(&mut self, id: &str) {
        if let Some(c) = self.entries.get_mut(id) {
            c.last_active = Instant::now();
        }
    }

    /// Remove and return a non-default context (refuses to remove default slots).
    pub(crate) fn remove_non_default(&mut self, id: &str) -> Option<IsolatedContext> {
        if !self.contains_non_default(id) {
            return None;
        }
        self.entries.remove(id)
    }

    /// Remove every non-default context matching `pred` and return them for
    /// post-lock storage cleanup.
    pub(crate) fn dispose_where<F>(&mut self, mut pred: F) -> Vec<IsolatedContext>
    where
        F: FnMut(&IsolatedContext) -> bool,
    {
        let doomed: Vec<String> = self
            .entries
            .values()
            .filter(|c| !c.is_default && pred(c))
            .map(|c| c.id.clone())
            .collect();
        let mut removed = Vec::with_capacity(doomed.len());
        for id in doomed {
            if let Some(c) = self.entries.remove(&id) {
                removed.push(c);
            }
        }
        removed
    }
}
