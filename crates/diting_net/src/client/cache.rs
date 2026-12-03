use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Response;

const MAX_ENTRIES: usize = 256;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TTL_SECS: u64 = 86_400;

struct CachedEntry {
    response: Response,
    expires_at: Instant,
    body_len: usize,
}

/// Bounded in-memory HTTP GET response cache respecting `Cache-Control: max-age`.
///
/// Only caches 200 OK non-redirected GET responses that explicitly advertise a
/// positive `max-age` without `no-store` or `no-cache`. Honored by
/// `Network.setCacheDisabled`.
pub(crate) struct HttpCache {
    disabled: AtomicBool,
    total_bytes: AtomicUsize,
    entries: Mutex<HashMap<String, CachedEntry>>,
}

impl HttpCache {
    pub(crate) fn new() -> Self {
        Self {
            disabled: AtomicBool::new(false),
            total_bytes: AtomicUsize::new(0),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn set_disabled(&self, disabled: bool) {
        self.disabled.store(disabled, Ordering::Relaxed);
    }

    pub(crate) fn get(&self, url: &str) -> Option<Response> {
        if self.disabled.load(Ordering::Relaxed) {
            return None;
        }
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        if let Some(entry) = map.get(url) {
            if now < entry.expires_at {
                let mut resp = entry.response.clone();
                resp.from_cache = true;
                return Some(resp);
            }
        }
        if let Some(expired) = map.remove(url) {
            self.total_bytes
                .fetch_sub(expired.body_len, Ordering::Relaxed);
        }
        None
    }

    pub(crate) fn maybe_store(&self, url: &str, response: &Response) {
        if self.disabled.load(Ordering::Relaxed) {
            return;
        }
        if response.status != 200
            || !response.redirected_from.is_empty()
            || response.body.len() > MAX_ENTRY_BYTES
        {
            return;
        }
        let Some(ttl) = cacheable_ttl(&response.headers) else {
            return;
        };
        let expires_at = Instant::now() + ttl;
        let body_len = response.body.len();
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(prev) = map.remove(url) {
            self.total_bytes.fetch_sub(prev.body_len, Ordering::Relaxed);
        }
        if map.len() >= MAX_ENTRIES
            || self.total_bytes.load(Ordering::Relaxed) + body_len > MAX_TOTAL_BYTES
        {
            // Evict expired entries first; if still over cap, clear to keep
            // memory strictly bounded without O(n log n) bookkeeping.
            let now = Instant::now();
            map.retain(|_, v| {
                let keep = now < v.expires_at;
                if !keep {
                    self.total_bytes.fetch_sub(v.body_len, Ordering::Relaxed);
                }
                keep
            });
            if map.len() >= MAX_ENTRIES
                || self.total_bytes.load(Ordering::Relaxed) + body_len > MAX_TOTAL_BYTES
            {
                map.clear();
                self.total_bytes.store(0, Ordering::Relaxed);
            }
        }
        let mut stored = response.clone();
        stored.from_cache = false;
        map.insert(
            url.to_string(),
            CachedEntry {
                response: stored,
                expires_at,
                body_len,
            },
        );
        self.total_bytes.fetch_add(body_len, Ordering::Relaxed);
    }
}

fn cacheable_ttl(headers: &HashMap<String, String>) -> Option<Duration> {
    let cc = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cache-control"))
        .map(|(_, v)| v.as_str())?;
    let mut max_age: Option<u64> = None;
    for raw in cc.split(',') {
        let dir = raw.trim().to_ascii_lowercase();
        if dir == "no-store" || dir == "no-cache" {
            return None;
        }
        if let Some(val) = dir.strip_prefix("max-age=") {
            if let Ok(secs) = val.trim_matches('"').parse::<u64>() {
                max_age = Some(secs);
            }
        }
    }
    let secs = max_age?;
    if secs == 0 {
        return None;
    }
    Some(Duration::from_secs(secs.min(MAX_TTL_SECS)))
}
