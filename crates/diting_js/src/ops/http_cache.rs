//! Per-session RFC 7234 / Fetch §4.5 in-memory HTTP response cache.
//!
//! Stores GET responses (200 and cacheable 301/302/307/308 redirects) keyed by
//! `(page_origin, url)` so `Request.cache` modes (`default`, `no-store`,
//! `reload`, `no-cache`, `force-cache`, `only-if-cached`) and conditional
//! `If-None-Match` / `If-Modified-Since` 304 revalidation work across `fetch()`
//! and `XMLHttpRequest` within a session.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::fetch_ops::fetch_ops_preload::header_present;

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_CACHE_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_ENTRY_BYTES: usize = 2 * 1024 * 1024;
/// Tighter live budget for per-realm `JsState.http_cache` (larger GET responses
/// already ride the shared `HttpClient.http_cache` in `default` mode, avoiding
/// double-buffering megabyte bundles).
pub(crate) const SESSION_JS_CACHE_TOTAL_BYTES: usize = 1024 * 1024;
pub(crate) const SESSION_JS_CACHE_ENTRY_BYTES: usize = 256 * 1024;
pub(crate) const IDLE_JS_CACHE_TOTAL_BYTES: usize = 256 * 1024;
pub(crate) const IDLE_JS_CACHE_ENTRY_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct HttpCacheEntry {
    pub(crate) status: u16,
    pub(crate) status_text: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
    pub(crate) encoded_body_size: usize,
    pub(crate) content_encoding: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    pub(crate) vary: Option<String>,
    pub(crate) vary_req_headers: HashMap<String, String>,
    pub(crate) stored_at: Instant,
    pub(crate) fresh_until: Option<Instant>,
    pub(crate) must_revalidate_always: bool,
    pub(crate) tao_passed: bool,
    pub(crate) next_hop_protocol: String,
}

impl HttpCacheEntry {
    pub(crate) fn is_fresh(&self) -> bool {
        if self.must_revalidate_always {
            return false;
        }
        self.fresh_until.is_some_and(|until| Instant::now() < until)
    }

    pub(crate) fn vary_matches(&self, req_headers: &HashMap<String, String>) -> bool {
        let Some(ref vary) = self.vary else {
            return true;
        };
        for raw_field in vary.split(',') {
            let field = raw_field.trim();
            if field.is_empty() {
                continue;
            }
            if field == "*" {
                return false;
            }
            let lower = field.to_ascii_lowercase();
            let stored = self
                .vary_req_headers
                .get(&lower)
                .map(String::as_str)
                .unwrap_or("");
            let current = find_header_ci(req_headers, &lower).unwrap_or("");
            if stored != current {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CacheLookup {
    Hit(HttpCacheEntry),
    Revalidate {
        entry: HttpCacheEntry,
        add_max_age_zero: bool,
    },
    Miss {
        add_no_cache_headers: bool,
    },
    OnlyIfCachedMiss,
}

pub(crate) struct HttpCache {
    entries: HashMap<(String, String), HttpCacheEntry>,
    total_bytes: usize,
    max_total_bytes: usize,
    max_entry_bytes: usize,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpCache {
    pub(crate) fn new() -> Self {
        Self::with_limits(MAX_CACHE_TOTAL_BYTES, MAX_CACHE_ENTRY_BYTES)
    }

    pub(crate) fn with_limits(max_total_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_total_bytes,
            max_entry_bytes,
        }
    }

    pub(crate) fn for_session() -> Self {
        Self::with_limits(SESSION_JS_CACHE_TOTAL_BYTES, SESSION_JS_CACHE_ENTRY_BYTES)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }

    /// Idle-shrink trim: evict expired validatorless entries and entries whose
    /// body exceeds `max_entry_bytes`, then evict oldest entries until
    /// `total_bytes <= max_total_bytes`, and shrink map capacity.
    pub(crate) fn trim_idle(&mut self, max_total_bytes: usize, max_entry_bytes: usize) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
            return;
        }
        let mut retained_bytes = 0usize;
        self.entries.retain(|_, e| {
            let alive = e.is_fresh() || e.etag.is_some() || e.last_modified.is_some();
            let keep = alive && e.body.len() <= max_entry_bytes;
            if keep {
                retained_bytes = retained_bytes.saturating_add(e.body.len());
            }
            keep
        });
        self.total_bytes = retained_bytes;
        while self.total_bytes > max_total_bytes {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.stored_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.body.len());
            }
        }
        self.entries.shrink_to_fit();
    }

    pub(crate) fn lookup(
        &self,
        origin: &str,
        url: &str,
        method: &str,
        effective_mode: &str,
        req_headers: &HashMap<String, String>,
        cache_disabled: bool,
    ) -> CacheLookup {
        if cache_disabled || !method.eq_ignore_ascii_case("GET") {
            if effective_mode == "only-if-cached" {
                return CacheLookup::OnlyIfCachedMiss;
            }
            return CacheLookup::Miss {
                add_no_cache_headers: matches!(effective_mode, "no-store" | "reload"),
            };
        }
        let key = (origin.to_string(), url.to_string());
        let cached = self.entries.get(&key);
        match effective_mode {
            "no-store" | "reload" => CacheLookup::Miss {
                add_no_cache_headers: true,
            },
            "no-cache" => match cached {
                Some(entry) => CacheLookup::Revalidate {
                    entry: entry.clone(),
                    add_max_age_zero: true,
                },
                None => CacheLookup::Miss {
                    add_no_cache_headers: true,
                },
            },
            "force-cache" => match cached {
                Some(entry) if entry.vary_matches(req_headers) => CacheLookup::Hit(entry.clone()),
                Some(entry) => CacheLookup::Revalidate {
                    entry: entry.clone(),
                    add_max_age_zero: false,
                },
                None => CacheLookup::Miss {
                    add_no_cache_headers: false,
                },
            },
            "only-if-cached" => match cached {
                Some(entry) if entry.vary_matches(req_headers) => CacheLookup::Hit(entry.clone()),
                _ => CacheLookup::OnlyIfCachedMiss,
            },
            _ => match cached {
                Some(entry) => {
                    if !entry.vary_matches(req_headers) || request_forces_revalidation(req_headers)
                    {
                        CacheLookup::Revalidate {
                            entry: entry.clone(),
                            add_max_age_zero: false,
                        }
                    } else if entry.is_fresh() {
                        CacheLookup::Hit(entry.clone())
                    } else {
                        CacheLookup::Revalidate {
                            entry: entry.clone(),
                            add_max_age_zero: false,
                        }
                    }
                }
                None => CacheLookup::Miss {
                    add_no_cache_headers: false,
                },
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store(
        &mut self,
        origin: &str,
        url: &str,
        method: &str,
        effective_mode: &str,
        status: u16,
        status_text: &str,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        body: &[u8],
        encoded_body_size: usize,
        content_encoding: &str,
        tao_passed: bool,
        next_hop_protocol: &str,
    ) {
        if !should_store_response(effective_mode, method, status, resp_headers) {
            return;
        }
        if body.len() > self.max_entry_bytes || body.len() > self.max_total_bytes {
            return;
        }
        let now = Instant::now();
        let (fresh_until, must_revalidate_always) = compute_fresh_until(resp_headers, now);
        let vary = resp_headers
            .get("vary")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let vary_req_headers = collect_vary_req_headers(vary.as_deref(), req_headers);
        let entry = HttpCacheEntry {
            status,
            status_text: status_text.to_string(),
            headers: resp_headers.clone(),
            body: body.to_vec(),
            encoded_body_size,
            content_encoding: content_encoding.to_string(),
            etag: resp_headers.get("etag").cloned(),
            last_modified: resp_headers.get("last-modified").cloned(),
            vary,
            vary_req_headers,
            stored_at: now,
            fresh_until,
            must_revalidate_always,
            tao_passed,
            next_hop_protocol: next_hop_protocol.to_string(),
        };
        self.insert_entry((origin.to_string(), url.to_string()), entry);
    }

    #[allow(clippy::too_many_arguments)] // RFC 7234 §4.3.4 304 revalidation merge inputs
    pub(crate) fn merge_304(
        &mut self,
        origin: &str,
        url: &str,
        base: &HttpCacheEntry,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        tao_passed: bool,
        next_hop_protocol: &str,
    ) -> HttpCacheEntry {
        let mut merged = base.clone();
        for (k, v) in resp_headers {
            merged.headers.insert(k.clone(), v.clone());
        }
        let now = Instant::now();
        let (fresh_until, must_revalidate_always) = compute_fresh_until(&merged.headers, now);
        merged.etag = merged.headers.get("etag").cloned();
        merged.last_modified = merged.headers.get("last-modified").cloned();
        merged.vary = merged
            .headers
            .get("vary")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        merged.vary_req_headers = collect_vary_req_headers(merged.vary.as_deref(), req_headers);
        merged.stored_at = now;
        merged.fresh_until = fresh_until;
        merged.must_revalidate_always = must_revalidate_always;
        merged.tao_passed = tao_passed;
        if !next_hop_protocol.is_empty() {
            merged.next_hop_protocol = next_hop_protocol.to_string();
        }
        if !response_has_no_store(&merged.headers) {
            self.insert_entry((origin.to_string(), url.to_string()), merged.clone());
        }
        merged
    }

    fn insert_entry(&mut self, key: (String, String), entry: HttpCacheEntry) {
        let new_len = entry.body.len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.body.len());
        }
        while self.entries.len() >= MAX_CACHE_ENTRIES
            || self.total_bytes.saturating_add(new_len) > self.max_total_bytes
        {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.stored_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.body.len());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(new_len);
        self.entries.insert(key, entry);
    }
}

pub(crate) fn find_header_ci<'a>(
    headers: &'a HashMap<String, String>,
    lower_name: &str,
) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(lower_name))
        .map(|(_, v)| v.as_str())
}

pub(crate) fn has_author_conditional_header(headers: &HashMap<String, String>) -> bool {
    headers.keys().any(|k| {
        k.eq_ignore_ascii_case("if-modified-since")
            || k.eq_ignore_ascii_case("if-none-match")
            || k.eq_ignore_ascii_case("if-unmodified-since")
            || k.eq_ignore_ascii_case("if-match")
            || k.eq_ignore_ascii_case("if-range")
    })
}

pub(crate) fn effective_cache_mode<'a>(
    raw_mode: &'a str,
    custom_headers: &HashMap<String, String>,
) -> &'a str {
    let mode = if raw_mode.is_empty() {
        "default"
    } else {
        raw_mode
    };
    if mode == "default" && has_author_conditional_header(custom_headers) {
        "no-store"
    } else {
        mode
    }
}

pub(crate) fn apply_request_cache_headers(
    hop_headers: &mut HashMap<String, String>,
    lookup: &CacheLookup,
) {
    match lookup {
        CacheLookup::Revalidate {
            entry,
            add_max_age_zero,
        } => {
            if let Some(ref etag) = entry.etag {
                if !header_present(hop_headers, "if-none-match") {
                    hop_headers.insert("If-None-Match".to_string(), etag.clone());
                }
            } else if let Some(ref lm) = entry.last_modified {
                if !header_present(hop_headers, "if-modified-since") {
                    hop_headers.insert("If-Modified-Since".to_string(), lm.clone());
                }
            }
            if *add_max_age_zero && !header_present(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "max-age=0".to_string());
            }
        }
        CacheLookup::Miss {
            add_no_cache_headers: true,
        } => {
            if !header_present(hop_headers, "pragma") {
                hop_headers.insert("Pragma".to_string(), "no-cache".to_string());
            }
            if !header_present(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "no-cache".to_string());
            }
        }
        _ => {}
    }
}

struct ParsedCacheControl {
    no_store: bool,
    no_cache: bool,
    max_age: Option<u64>,
}

fn parse_cache_control(raw: &str) -> ParsedCacheControl {
    let mut out = ParsedCacheControl {
        no_store: false,
        no_cache: false,
        max_age: None,
    };
    for part in raw.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        let (name, val) = match tok.split_once('=') {
            Some((n, v)) => (n.trim(), Some(v.trim().trim_matches('"'))),
            None => (tok, None),
        };
        if name.eq_ignore_ascii_case("no-store") {
            out.no_store = true;
        } else if name.eq_ignore_ascii_case("no-cache") {
            out.no_cache = true;
        } else if name.eq_ignore_ascii_case("max-age") {
            if let Some(v) = val.and_then(|s| s.parse::<u64>().ok()) {
                out.max_age = Some(v);
            }
        }
    }
    out
}

fn response_has_no_store(resp_headers: &HashMap<String, String>) -> bool {
    resp_headers
        .get("cache-control")
        .is_some_and(|cc| parse_cache_control(cc).no_store)
}

fn request_forces_revalidation(req_headers: &HashMap<String, String>) -> bool {
    if let Some(cc) = find_header_ci(req_headers, "cache-control") {
        let parsed = parse_cache_control(cc);
        if parsed.no_cache || parsed.max_age == Some(0) {
            return true;
        }
    }
    if let Some(pragma) = find_header_ci(req_headers, "pragma") {
        if pragma
            .split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("no-cache"))
        {
            return true;
        }
    }
    false
}

pub(crate) fn should_store_response(
    effective_mode: &str,
    method: &str,
    status: u16,
    resp_headers: &HashMap<String, String>,
) -> bool {
    if effective_mode == "no-store" || !method.eq_ignore_ascii_case("GET") {
        return false;
    }
    if response_has_no_store(resp_headers) {
        return false;
    }
    let cacheable_status = status == 200
        || (matches!(status, 301 | 302 | 307 | 308) && resp_headers.contains_key("location"));
    if !cacheable_status {
        return false;
    }
    resp_headers.contains_key("cache-control")
        || resp_headers.contains_key("expires")
        || resp_headers.contains_key("etag")
        || resp_headers.contains_key("last-modified")
}

fn collect_vary_req_headers(
    vary: Option<&str>,
    req_headers: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(v) = vary else {
        return out;
    };
    for raw in v.split(',') {
        let f = raw.trim();
        if f.is_empty() || f == "*" {
            continue;
        }
        let lower = f.to_ascii_lowercase();
        if let Some(val) = find_header_ci(req_headers, &lower) {
            out.insert(lower, val.to_string());
        }
    }
    out
}

fn compute_fresh_until(
    resp_headers: &HashMap<String, String>,
    now: Instant,
) -> (Option<Instant>, bool) {
    let age_secs = resp_headers
        .get("age")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if let Some(cc_raw) = resp_headers.get("cache-control") {
        let cc = parse_cache_control(cc_raw);
        if cc.no_cache {
            return (None, true);
        }
        if let Some(max_age) = cc.max_age {
            let rem = max_age.saturating_sub(age_secs);
            if rem > 0 {
                return (Some(now + Duration::from_secs(rem)), false);
            }
            return (None, false);
        }
    }
    if let Some(exp_raw) = resp_headers.get("expires") {
        if let Some(exp_unix) = parse_http_date_unix(exp_raw) {
            let base_unix = resp_headers
                .get("date")
                .and_then(|d| parse_http_date_unix(d))
                .unwrap_or_else(now_unix_secs);
            let lifetime = exp_unix
                .saturating_sub(base_unix)
                .saturating_sub(age_secs as i64);
            if lifetime > 0 {
                return (Some(now + Duration::from_secs(lifetime as u64)), false);
            }
        }
    }
    (None, false)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_month(m: &str) -> Option<u32> {
    match m.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_hms(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.split(':');
    let h: u32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let sec: u32 = it.next()?.parse().ok()?;
    if h < 24 && m < 60 && sec <= 60 {
        Some((h, m, sec))
    } else {
        None
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse RFC 7231 HTTP-date (IMF-fixdate, RFC 850, or asctime) into Unix seconds.
pub(crate) fn parse_http_date_unix(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let tokens: Vec<&str> = s.split_whitespace().collect();
    let (year, month, day, h, m, sec) = if tokens.len() >= 5 && tokens[0].ends_with(',') {
        // IMF-fixdate: "Sun, 06 Nov 1994 08:49:37 GMT"
        // or RFC 850: "Sunday, 06-Nov-94 08:49:37 GMT"
        if tokens[1].contains('-') {
            let mut dparts = tokens[1].split('-');
            let day: u32 = dparts.next()?.parse().ok()?;
            let month = parse_month(dparts.next()?)?;
            let yy: i64 = dparts.next()?.parse().ok()?;
            let year = if yy < 70 {
                2000 + yy
            } else if yy < 100 {
                1900 + yy
            } else {
                yy
            };
            let (h, m, sec) = parse_hms(tokens[2])?;
            (year, month, day, h, m, sec)
        } else {
            let day: u32 = tokens[1].parse().ok()?;
            let month = parse_month(tokens[2])?;
            let year: i64 = tokens[3].parse().ok()?;
            let (h, m, sec) = parse_hms(tokens[4])?;
            (year, month, day, h, m, sec)
        }
    } else if tokens.len() >= 5 {
        // asctime: "Sun Nov  6 08:49:37 1994"
        let month = parse_month(tokens[1])?;
        let day: u32 = tokens[2].parse().ok()?;
        let (h, m, sec) = parse_hms(tokens[3])?;
        let year: i64 = tokens[4].parse().ok()?;
        (year, month, day, h, m, sec)
    } else {
        return None;
    };
    if !(1..=31).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(sec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_http_cache_enforces_4mib_total_byte_cap() {
        let mut cache = HttpCache::new();
        let mut resp_headers = HashMap::new();
        resp_headers.insert("cache-control".to_string(), "max-age=600".to_string());
        let req_headers = HashMap::new();
        let payload = vec![b'x'; 1_500_000];

        for i in 0..4 {
            let url = format!("https://app.example.test/asset-{i}.js");
            cache.store(
                "https://app.example.test",
                &url,
                "GET",
                "default",
                200,
                "OK",
                &resp_headers,
                &req_headers,
                &payload,
                payload.len(),
                "",
                true,
                "h2",
            );
            assert!(
                cache.total_bytes <= MAX_CACHE_TOTAL_BYTES,
                "JS HttpCache exceeded 4 MiB cap: {}",
                cache.total_bytes
            );
        }
        assert_eq!(MAX_CACHE_TOTAL_BYTES, 4 * 1024 * 1024);
        assert_eq!(cache.entries.len(), 2);
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/asset-3.js",
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Hit(_)
        ));

        // Single entry > MAX_CACHE_ENTRY_BYTES (2 MiB) is skipped without evicting live entries.
        let oversized = vec![b'z'; MAX_CACHE_ENTRY_BYTES + 1];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/huge.bin",
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &oversized,
            oversized.len(),
            "",
            true,
            "h2",
        );
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn js_http_cache_trim_idle_and_clear_reclaim_memory() {
        let mut cache = HttpCache::for_session();
        let mut resp_headers = HashMap::new();
        resp_headers.insert("cache-control".to_string(), "max-age=600".to_string());
        let req_headers = HashMap::new();

        // Entries > SESSION_JS_CACHE_ENTRY_BYTES (256 KiB) are skipped in session mode.
        let huge = vec![b'h'; SESSION_JS_CACHE_ENTRY_BYTES + 1];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/huge.js",
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &huge,
            huge.len(),
            "",
            true,
            "h2",
        );
        assert!(cache.entries.is_empty());

        // Medium (200 KiB) + small (16 KiB) both store during active load.
        let med = vec![b'm'; 200 * 1024];
        let small = vec![b's'; 16 * 1024];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/med.js",
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &med,
            med.len(),
            "",
            true,
            "h2",
        );
        cache.store(
            "https://app.example.test",
            "https://app.example.test/small.json",
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &small,
            small.len(),
            "",
            true,
            "h2",
        );
        assert_eq!(cache.entries.len(), 2);

        // Idle trim evicts > 128 KiB entries and keeps small ones.
        cache.trim_idle(IDLE_JS_CACHE_TOTAL_BYTES, IDLE_JS_CACHE_ENTRY_BYTES);
        assert_eq!(cache.entries.len(), 1);
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/med.js",
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Miss { .. }
        ));
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/small.json",
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Hit(_)
        ));

        // clear() drops entries and shrinks map capacity.
        cache.clear();
        assert_eq!(cache.total_bytes, 0);
        assert_eq!(cache.entries.capacity(), 0);
    }
}
