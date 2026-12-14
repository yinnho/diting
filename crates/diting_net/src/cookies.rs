use std::collections::{HashMap, VecDeque};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use url::Url;

mod parse;
pub(crate) use parse::parse_http_date;
use parse::{
    cookie_prefix_ok, domain_matches, has_cookie_ctl, is_trustworthy_origin,
    nameless_prefix_forbidden, normalize_same_site, parse_max_age_expires, path_matches,
    resolve_cookie_domain,
};
pub use parse::{default_cookie_path, http_date};

/// Maximum outbound `Cookie:` header length serialized by a single request
/// (prevents a compromised subdomain from triggering permanent HTTP 431 DoS).
const MAX_COOKIE_HEADER_BYTES: usize = 64 * 1024;
/// Maximum cookies accepted in a single CDP `Network.setCookies` / `Storage.setCookies` batch.
pub const MAX_CDP_COOKIE_BATCH: usize = 4096;

/// Public RFC 6265bis helper for callers (e.g. CDP `Network.getCookies`) that
/// must enforce identical domain-match & IP-literal semantics as `CookieJar`.
pub fn domain_matches_host(host: &str, cookie_domain: &str) -> bool {
    domain_matches(host, cookie_domain)
}

/// Public RFC 6265bis helper matching `CookieJar`'s trustworthy-origin rules
/// (`https://` anywhere, or `http://` on loopback).
pub fn is_trustworthy_cookie_url(url: &Url) -> bool {
    is_trustworthy_origin(url)
}

/// Sanitize a serialized `Cookie:` header string into a valid HTTP `HeaderValue`,
/// dropping only individual non-ASCII pairs (e.g. UTF-8 `document.cookie` values)
/// instead of failing the entire request or dropping valid ASCII session cookies.
pub fn cookie_header_value(raw: &str) -> Option<diting_wire::header::HeaderValue> {
    if raw.is_empty() {
        return None;
    }
    if raw.is_ascii() {
        if let Ok(val) = diting_wire::header::HeaderValue::from_str(raw) {
            return Some(val);
        }
    }
    let filtered: String = raw
        .split("; ")
        .filter(|pair| {
            !pair.is_empty()
                && pair.is_ascii()
                && diting_wire::header::HeaderValue::from_str(pair).is_ok()
        })
        .collect::<Vec<_>>()
        .join("; ");
    if filtered.is_empty() {
        None
    } else {
        diting_wire::header::HeaderValue::from_str(&filtered).ok()
    }
}

fn format_cookie_pair(entry: &CookieEntry) -> String {
    if entry.name.is_empty() {
        entry.value.clone()
    } else {
        format!("{}={}", entry.name, entry.value)
    }
}

fn trim_cookie_ows(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

fn join_bounded_cookie_header(matching: Vec<&CookieEntry>) -> String {
    let mut out = String::new();
    for entry in matching {
        let sep_len = if out.is_empty() { 0 } else { 2 };
        let pair_len = if entry.name.is_empty() {
            entry.value.len()
        } else {
            entry.name.len() + 1 + entry.value.len()
        };
        if !out.is_empty() && out.len() + sep_len + pair_len > MAX_COOKIE_HEADER_BYTES {
            break;
        }
        if sep_len > 0 {
            out.push_str("; ");
        }
        if entry.name.is_empty() {
            out.push_str(&entry.value);
        } else {
            out.push_str(&entry.name);
            out.push('=');
            out.push_str(&entry.value);
        }
    }
    out
}

const DEFAULT_SAME_SITE: &str = "Lax";
/// RFC 6265bis / Chromium 104+ maximum cookie lifetime: 400 days in seconds.
pub const MAX_COOKIE_LIFETIME_SECS: u64 = 400 * 86_400;
/// Practical byte cap for a single cookie's `name + value` (prevents multi-MB
/// cookie-jar OOM bombs while keeping headroom above Chromium's 4096 B limit
/// for real-world SSO tokens).
const MAX_COOKIE_PAIR_BYTES: usize = 16 * 1024;
/// Practical byte cap on cookie `Path` and trace `request_url` to stop
/// multi-MB path/URL allocations from bypassing `MAX_COOKIE_PAIR_BYTES`.
const MAX_COOKIE_PATH_BYTES: usize = 4096;
const MAX_TRACE_URL_BYTES: usize = 2048;
/// Per-registrable-site and jar-wide cookie count ceilings (RFC 6265 §6.1 /
/// RFC 6265bis §5.7: expired first, then non-Secure before Secure, then oldest
/// `creation_seq`).
const MAX_COOKIES_PER_DOMAIN: usize = 256;
const MAX_TOTAL_COOKIES: usize = 4096;

fn evict_jar_to_caps(cookies: &mut HashMap<String, DomainCookies>, target_domain: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let target_site = crate::site::registrable_domain(target_domain);
    let site_count: usize = cookies
        .iter()
        .filter(|(dom, _)| crate::site::registrable_domain(dom) == target_site)
        .map(|(_, dc)| dc.len())
        .sum();
    if site_count > MAX_COOKIES_PER_DOMAIN {
        cookies.retain(|dom, dc| {
            if crate::site::registrable_domain(dom) == target_site {
                dc.retain(|_, e| e.expires.is_none_or(|x| x > now));
            }
            !dc.is_empty()
        });
        let mut site_after: usize = cookies
            .iter()
            .filter(|(dom, _)| crate::site::registrable_domain(dom) == target_site)
            .map(|(_, dc)| dc.len())
            .sum();
        while site_after > MAX_COOKIES_PER_DOMAIN {
            // RFC 6265bis §5.7: evict non-Secure before Secure, and non-HttpOnly
            // before HttpOnly so plain-HTTP or XSS floods cannot evict HTTPS /
            // HttpOnly session cookies while lower-privilege cookies exist.
            let victim = cookies
                .iter()
                .filter(|(dom, _)| crate::site::registrable_domain(dom) == target_site)
                .flat_map(|(dom, dc)| {
                    dc.iter()
                        .map(move |(k, e)| (dom, k, (e.secure, e.http_only, e.creation_seq)))
                })
                .min_by_key(|(_, _, prio)| *prio)
                .map(|(dom, k, _)| (dom.clone(), k.clone()));
            let Some((dom, key)) = victim else {
                break;
            };
            if let Some(dc) = cookies.get_mut(&dom) {
                if dc.remove(&key).is_some() {
                    site_after = site_after.saturating_sub(1);
                }
                if dc.is_empty() {
                    cookies.remove(&dom);
                }
            } else {
                break;
            }
        }
    }
    let total: usize = cookies.values().map(HashMap::len).sum();
    if total > MAX_TOTAL_COOKIES {
        cookies.retain(|_, dc| {
            dc.retain(|_, e| e.expires.is_none_or(|x| x > now));
            !dc.is_empty()
        });
        let mut total_after: usize = cookies.values().map(HashMap::len).sum();
        while total_after > MAX_TOTAL_COOKIES {
            let victim = cookies
                .iter()
                .flat_map(|(dom, dc)| {
                    dc.iter()
                        .map(move |(k, e)| (dom, k, (e.secure, e.http_only, e.creation_seq)))
                })
                .min_by_key(|(_, _, prio)| *prio)
                .map(|(dom, k, _)| (dom.clone(), k.clone()));
            let Some((dom, key)) = victim else {
                break;
            };
            if let Some(dc) = cookies.get_mut(&dom) {
                if dc.remove(&key).is_some() {
                    total_after = total_after.saturating_sub(1);
                }
                if dc.is_empty() {
                    cookies.remove(&dom);
                }
            } else {
                break;
            }
        }
    }
}

/// RFC 6265bis §5.7 ("Leave Secure Cookies Alone"): an untrustworthy (plain
/// HTTP) origin must not overwrite, delete, or shadow (including via parent
/// domain cookie tossing) an existing unexpired `Secure` cookie with the same
/// name whose domain and path overlap the incoming write.
fn has_conflicting_secure_cookie(
    cookies: &HashMap<String, DomainCookies>,
    target_domain: &str,
    new_host_only: bool,
    name: &str,
    path: &str,
    now: u64,
) -> bool {
    if cookies
        .get(target_domain)
        .and_then(|dc| dc.get(&(name.to_string(), path.to_string())))
        .is_some_and(|e| e.secure && e.expires.is_none_or(|exp| exp > now))
    {
        return true;
    }
    for (dom, dc) in cookies.iter() {
        for entry in dc.values() {
            if !entry.secure || entry.name != name {
                continue;
            }
            if entry.expires.is_some_and(|exp| exp <= now) {
                continue;
            }
            let domain_overlaps = dom.eq_ignore_ascii_case(target_domain)
                || (!new_host_only && domain_matches(dom, target_domain))
                || (!entry.host_only && domain_matches(target_domain, dom));
            if !domain_overlaps {
                continue;
            }
            if path_matches(path, &entry.path) || path_matches(&entry.path, path) {
                return true;
            }
        }
    }
    false
}

/// Cookies scoped to one domain, keyed by the (name, path) pair — RFC 6265
/// identifies a cookie by the (name, domain, path) triple, so same-name
/// cookies with different paths must coexist.
type DomainCookies = HashMap<(String, String), CookieEntry>;

/// The mutation ring's length. A long merchant session (telemetry rotates
/// msToken every few seconds, analytics stacks js writes, SSO chains mint
/// dozens per navigation) needs thousands; rows are ~200 bytes, so the cap
/// is memory noise next to one retained response body.
const COOKIE_TRACE_CAP: usize = 4000;

/// One observed cookie mutation, metadata-only (issue #203: "which response
/// deleted `unb`/`sn`, which hop minted the fxg SSO" — answerable without a
/// single value leaving the jar). `source` names the write path: "http" is
/// a response's Set-Cookie (redirect hops included — the URL is the hop the
/// header rode on), "js" a document.cookie write, "import" seeded state
/// (CDP/import_curl).
#[derive(Debug, Clone, serde::Serialize)]
pub struct CookieTraceEntry {
    pub ts_ms: u64,
    pub source: &'static str,
    pub request_url: String,
    pub name: String,
    pub domain: String,
    pub path: String,
    pub host_only: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: String,
    pub expires: Option<i64>,
    /// An expiry-delete (past Expires/Max-Age): the row that removed a
    /// cookie rather than replaced it.
    pub deleted: bool,
}

/// Request context for SameSite send/receive decisions. The network layer
/// knows the initiator; the jar doesn't. Two facts drive every Chrome rule:
/// is the request cross-site, and is it a top-level navigation with a safe
/// (GET/HEAD) method — cross-site Lax cookies ride exactly and only those.
pub struct SendContext {
    pub cross_site: bool,
    pub top_level_navigation: bool,
    pub method_safe: bool,
}

impl SendContext {
    /// fetch()/XHR/asset request: Lax and Strict never ride cross-site
    /// subrequests, whatever the method.
    pub fn subresource(cross_site: bool) -> Self {
        SendContext {
            cross_site,
            top_level_navigation: false,
            method_safe: false,
        }
    }

    /// Top-level navigation.
    pub fn navigation(cross_site: bool, method_safe: bool) -> Self {
        SendContext {
            cross_site,
            top_level_navigation: true,
            method_safe,
        }
    }

    fn allows(&self, same_site: &str) -> bool {
        if !self.cross_site {
            return true;
        }
        match same_site {
            "None" => true,
            "Lax" => self.top_level_navigation && self.method_safe,
            _ => false, // Strict never crosses sites
        }
    }
}

pub struct CookieJar {
    cookies: RwLock<HashMap<String, DomainCookies>>,
    trace: RwLock<VecDeque<CookieTraceEntry>>,
    next_seq: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CookieEntry {
    name: String,
    value: String,
    path: String,
    domain: String,
    host_only: bool,
    secure: bool,
    http_only: bool,
    expires: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_f64: Option<f64>,
    same_site: String,
    #[serde(default)]
    creation_seq: u64,
}

impl CookieJar {
    pub fn new() -> Self {
        CookieJar {
            cookies: RwLock::new(HashMap::new()),
            trace: RwLock::new(VecDeque::new()),
            next_seq: std::sync::atomic::AtomicU64::new(1),
        }
    }

    fn alloc_creation_seq(&self) -> u64 {
        self.next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    // Poison recovery (#336): one jar is shared by every request and
    // document.cookie write of a context, and ops survive panics via
    // catch_unwind — a plain unwrap would turn one panic under the write
    // lock into a panic on every later cookie access. Recovering is sound:
    // the critical sections are single HashMap insert/remove/retain/clear
    // calls, which leave the map intact; a seeding batch can at worst land
    // half-applied, each cookie whole.
    fn jar_read(&self) -> RwLockReadGuard<'_, HashMap<String, DomainCookies>> {
        self.cookies.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn jar_write(&self) -> RwLockWriteGuard<'_, HashMap<String, DomainCookies>> {
        self.cookies.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn record_trace(
        &self,
        source: &'static str,
        request_url: &str,
        entry: &CookieEntry,
        deleted: bool,
    ) {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let mut trace = self.trace.write().unwrap_or_else(PoisonError::into_inner);
        if trace.len() == COOKIE_TRACE_CAP {
            trace.pop_front();
        }
        let bounded_url = if request_url.len() > MAX_TRACE_URL_BYTES {
            let mut cut = MAX_TRACE_URL_BYTES;
            while cut > 0 && !request_url.is_char_boundary(cut) {
                cut -= 1;
            }
            request_url[..cut].to_string()
        } else {
            request_url.to_string()
        };
        trace.push_back(CookieTraceEntry {
            ts_ms,
            source,
            request_url: bounded_url,
            name: entry.name.clone(),
            domain: entry.domain.clone(),
            path: entry.path.clone(),
            host_only: entry.host_only,
            secure: entry.secure,
            http_only: entry.http_only,
            same_site: entry.same_site.clone(),
            expires: entry.expires.map(|e| e as i64),
            deleted,
        });
    }

    /// The mutation ring, oldest first. Metadata only — never a value.
    pub fn cookie_trace(&self) -> Vec<CookieTraceEntry> {
        self.trace
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    pub fn set_cookie(&self, set_cookie_str: &str, url: &Url) {
        self.set_cookie_inner(set_cookie_str, url, "http", None)
    }

    /// Context-aware twin of [`CookieJar::set_cookie`] for the HTTP response
    /// path: SameSite receive rules apply (a cross-site subresource response
    /// cannot set cookies that don't opt in with `SameSite=None`).
    pub fn set_cookie_in_context(
        &self,
        set_cookie_str: &str,
        url: &Url,
        ctx: &SendContext,
        source: &'static str,
    ) {
        self.set_cookie_inner(set_cookie_str, url, source, Some(ctx))
    }

    /// The seeded-state twin of [`CookieJar::set_cookie`]: same parsing and
    /// storage rules, but the mutation ring records the write as "import" —
    /// session-create injection and account seeding carried no response.
    pub fn set_cookie_seeded(&self, set_cookie_str: &str, url: &Url) {
        self.set_cookie_inner(set_cookie_str, url, "import", None)
    }

    fn set_cookie_inner(
        &self,
        set_cookie_str: &str,
        url: &Url,
        source: &'static str,
        ctx: Option<&SendContext>,
    ) {
        if has_cookie_ctl(set_cookie_str) {
            return;
        }
        let parts: Vec<&str> = set_cookie_str.splitn(2, ';').collect();
        let name_value = trim_cookie_ows(parts[0]);
        let (name, value) = match name_value.split_once('=') {
            Some((n, v)) => (
                trim_cookie_ows(n).to_string(),
                trim_cookie_ows(v).to_string(),
            ),
            None => (String::new(), name_value.to_string()),
        };
        if (name.is_empty() && value.is_empty())
            || nameless_prefix_forbidden(&name, &value)
            || name.len().saturating_add(value.len()) > MAX_COOKIE_PAIR_BYTES
        {
            return;
        }

        let request_host = url.host_str().unwrap_or("").to_lowercase();
        let mut domain_attr: Option<String> = None;
        let mut path = default_cookie_path(url.path());
        // Whether the cookie carried an explicit Path attribute — the
        // __Host- prefix rule (#137) reads this, not the derived path.
        let mut path_attr: Option<String> = None;
        let mut secure = false;
        let mut http_only = false;
        let mut header_expires: Option<u64> = None;
        let mut max_age_expires: Option<u64> = None;
        let mut same_site = "Lax".to_string();

        if parts.len() > 1 {
            for attr in parts[1].split(';') {
                let attr = attr.trim();
                if let Some((key, val)) = attr.split_once('=') {
                    match key.trim().to_lowercase().as_str() {
                        "domain" => {
                            domain_attr = Some(val.trim().trim_start_matches('.').to_lowercase());
                        }
                        "path" => {
                            let p = val.trim().to_string();
                            path = if p.starts_with('/') {
                                p.clone()
                            } else {
                                default_cookie_path(url.path())
                            };
                            path_attr = Some(p);
                        }
                        "expires" => {
                            if let Ok(ts) = parse_http_date(val.trim()) {
                                header_expires = Some(ts);
                            }
                        }
                        "max-age" => {
                            if let Some(exp) = parse_max_age_expires(val) {
                                max_age_expires = Some(exp);
                            }
                        }
                        "samesite" => {
                            same_site = normalize_same_site(val);
                        }
                        _ => {}
                    }
                } else {
                    match attr.to_lowercase().as_str() {
                        "secure" => secure = true,
                        "httponly" => http_only = true,
                        _ => {}
                    }
                }
            }
        }
        if has_cookie_ctl(&path) || path.len() > MAX_COOKIE_PATH_BYTES {
            return;
        }
        // RFC 6265 §5.3 step 3: Max-Age takes strict precedence over Expires
        // regardless of attribute order. Cap persistent lifetime at 400 days.
        let now_cap = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_add(MAX_COOKIE_LIFETIME_SECS);
        let expires = max_age_expires.or(header_expires).map(|e| e.min(now_cap));

        // SameSite gates (Chrome). `SameSite=None` without Secure is refused
        // in every context, and a cross-site subresource response cannot set
        // any cookie that doesn't opt in with `SameSite=None`. Refusal is
        // total: the header must not even act as an expiry-deletion.
        if same_site == "None" && !secure {
            return;
        }
        if let Some(ctx) = ctx {
            if ctx.cross_site && !ctx.top_level_navigation && same_site != "None" {
                return;
            }
        }

        // Validate Domain against the response origin (RFC 6265): an unrelated
        // Domain attribute must not let a response from attacker.example scope
        // a cookie to victim.example (cookie tossing).
        let (domain, host_only) = match resolve_cookie_domain(&request_host, domain_attr.as_deref())
        {
            Some(d) => d,
            None => return,
        };

        // A Secure cookie from an untrustworthy origin is refused outright
        // (Chromium M89+): never stored, and never even an expiry-delete —
        // the gate sits before the prefix check and the delete branch.
        // Loopback HTTP IS trustworthy, so local dev servers keep working
        // (obscura#1107).
        let trustworthy = is_trustworthy_origin(url);
        if secure && !trustworthy {
            return;
        }

        // Reject before storage AND before the expiry-delete branch below —
        // a prefix-violating cookie is ignored entirely, so it must not even
        // serve as a deletion of a previously-valid same-name cookie.
        if !cookie_prefix_ok(
            &name,
            secure,
            trustworthy,
            host_only,
            domain_attr.is_some(),
            path_attr.as_deref(),
        ) {
            return;
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(exp) = expires {
            if exp <= now {
                // An expired Set-Cookie is a deletion of the matching
                // (name, path) entry, not a no-op.
                let mut cookies = self.jar_write();
                if !trustworthy
                    && has_conflicting_secure_cookie(
                        &cookies, &domain, host_only, &name, &path, now,
                    )
                {
                    return;
                }
                if let Some(domain_cookies) = cookies.get_mut(&domain) {
                    domain_cookies.remove(&(name.clone(), path.clone()));
                    if domain_cookies.is_empty() {
                        cookies.remove(&domain);
                    }
                }
                drop(cookies);
                self.record_trace(
                    source,
                    url.as_str(),
                    &CookieEntry {
                        name: name.clone(),
                        value: String::new(),
                        path: path.clone(),
                        domain: domain.clone(),
                        host_only,
                        secure,
                        http_only,
                        expires,
                        expires_f64: None,
                        same_site: same_site.clone(),
                        creation_seq: 0,
                    },
                    true,
                );
                return;
            }
        }

        let mut entry = CookieEntry {
            name: name.clone(),
            value,
            path: path.clone(),
            domain: domain.clone(),
            host_only,
            secure,
            http_only,
            expires,
            expires_f64: None,
            same_site: same_site.clone(),
            creation_seq: 0,
        };

        {
            let mut cookies = self.jar_write();
            if !trustworthy
                && has_conflicting_secure_cookie(&cookies, &domain, host_only, &name, &path, now)
            {
                return;
            }
            let dc = cookies.entry(domain.clone()).or_default();
            let key = (name.clone(), path.clone());
            // RFC 6265 §5.3 step 11.3: updating an existing cookie preserves
            // its original creation-time ordering.
            entry.creation_seq = dc
                .get(&key)
                .map(|old| old.creation_seq)
                .filter(|&seq| seq != 0)
                .unwrap_or_else(|| self.alloc_creation_seq());
            dc.insert(key, entry.clone());
            evict_jar_to_caps(&mut cookies, &domain);
            // Amortised sweep: expired cookies were only skipped on read, so
            // a long-lived shared jar grew forever and every request scanned
            // every dead domain. Sweep once the jar passes a size mark.
            if cookies.len() > 512 {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                cookies.retain(|_, dc| {
                    dc.retain(|_, e| e.expires.is_none_or(|x| x > now));
                    !dc.is_empty()
                });
            }
        }
        self.record_trace(source, url.as_str(), &entry, false);
    }

    /// Context-aware twin of [`CookieJar::get_cookie_header`]: enforces
    /// SameSite send rules (Chrome, Lax-by-default — cookies stored without
    /// an explicit attribute are already normalized to `Lax` at parse time).
    pub fn get_cookie_header_for(&self, url: &Url, ctx: &SendContext) -> String {
        let host = url.host_str().unwrap_or("");
        let path = url.path();
        let is_secure = is_trustworthy_origin(url);
        let cookies = self.jar_read();

        let mut matching: Vec<&CookieEntry> = Vec::new();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        for (domain, domain_cookies) in cookies.iter() {
            if !domain_matches(host, domain) {
                continue;
            }
            for entry in domain_cookies.values() {
                if entry.host_only && !host.eq_ignore_ascii_case(domain) {
                    continue;
                }
                if let Some(exp) = entry.expires {
                    if exp <= now {
                        continue;
                    }
                }
                if entry.secure && !is_secure {
                    continue;
                }
                if !path_matches(path, &entry.path) {
                    continue;
                }
                if !ctx.allows(&entry.same_site) {
                    continue;
                }
                matching.push(entry);
            }
        }

        sort_matching_cookies(&mut matching);
        join_bounded_cookie_header(matching)
    }

    pub fn get_cookie_header(&self, url: &Url) -> String {
        let host = url.host_str().unwrap_or("");
        let path = url.path();
        let is_secure = is_trustworthy_origin(url);
        let cookies = self.jar_read();

        let mut matching: Vec<&CookieEntry> = Vec::new();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        for (domain, domain_cookies) in cookies.iter() {
            if !domain_matches(host, domain) {
                continue;
            }
            for entry in domain_cookies.values() {
                if entry.host_only && !host.eq_ignore_ascii_case(domain) {
                    continue;
                }
                if let Some(exp) = entry.expires {
                    if exp <= now {
                        continue;
                    }
                }
                if entry.secure && !is_secure {
                    continue;
                }
                if !path_matches(path, &entry.path) {
                    continue;
                }
                matching.push(entry);
            }
        }

        sort_matching_cookies(&mut matching);
        join_bounded_cookie_header(matching)
    }

    pub fn get_all_cookies(&self) -> Vec<CookieInfo> {
        let cookies = self.jar_read();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut result = Vec::new();
        for domain_cookies in cookies.values() {
            for entry in domain_cookies.values() {
                if entry.expires.is_some_and(|expires| expires <= now) {
                    continue;
                }
                result.push(CookieInfo {
                    name: entry.name.clone(),
                    value: entry.value.clone(),
                    domain: entry.domain.clone(),
                    path: entry.path.clone(),
                    secure: entry.secure,
                    http_only: entry.http_only,
                    same_site: entry.same_site.clone(),
                    expires: entry.expires.map(|e| e as i64),
                    expires_f64: entry.expires_f64,
                    host_only: Some(entry.host_only),
                });
            }
        }
        result
    }

    /// Return all live cookies scoped to `url`'s domain along with their CDP
    /// `Network.CookieBlockedReason` strings (empty when the cookie was sent).
    pub fn associated_cookies_for(&self, url: &Url) -> Vec<(CookieInfo, Vec<&'static str>)> {
        let host = url.host_str().unwrap_or("");
        if host.is_empty() {
            return Vec::new();
        }
        let path = url.path();
        let is_secure = is_trustworthy_origin(url);
        let cookies = self.jar_read();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut out = Vec::new();
        for (domain, domain_cookies) in cookies.iter() {
            if !domain_matches(host, domain) {
                continue;
            }
            for entry in domain_cookies.values() {
                if entry.expires.is_some_and(|exp| exp <= now) {
                    continue;
                }
                let mut blocked = Vec::new();
                if entry.host_only && !host.eq_ignore_ascii_case(domain) {
                    blocked.push("DomainMismatch");
                }
                if entry.secure && !is_secure {
                    blocked.push("SecureOnly");
                }
                if !path_matches(path, &entry.path) {
                    blocked.push("NotOnPath");
                }
                out.push((
                    CookieInfo {
                        name: entry.name.clone(),
                        value: entry.value.clone(),
                        domain: entry.domain.clone(),
                        path: entry.path.clone(),
                        secure: entry.secure,
                        http_only: entry.http_only,
                        same_site: entry.same_site.clone(),
                        expires: entry.expires.map(|e| e as i64),
                        expires_f64: entry.expires_f64,
                        host_only: Some(entry.host_only),
                    },
                    blocked,
                ));
            }
        }
        out
    }

    /// Live unexpired cookies as the export Set-Cookie lines the session
    /// `Cookies` command, account records and snapshots round-trip. Domain
    /// is spelled as the jar stores it, so a sibling-domain cookie keeps
    /// its `Domain` when the line is seeded into another session.
    pub fn export_set_cookie_lines(&self) -> Vec<String> {
        self.get_all_cookies()
            .iter()
            .map(CookieInfo::to_set_cookie_line)
            .collect()
    }

    /// Metadata-only twin of [`CookieJar::get_all_cookies`] (#102): the
    /// same live, unexpired walk, minus every value — the "what auth state
    /// exists" answer for callers who must not hold credentials.
    pub fn get_all_cookie_metadata(&self) -> Vec<CookieMetadata> {
        let cookies = self.jar_read();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut result = Vec::new();
        for domain_cookies in cookies.values() {
            for entry in domain_cookies.values() {
                if entry.expires.is_some_and(|expires| expires <= now) {
                    continue;
                }
                result.push(CookieMetadata {
                    name: entry.name.clone(),
                    domain: entry.domain.clone(),
                    path: entry.path.clone(),
                    secure: entry.secure,
                    http_only: entry.http_only,
                    same_site: entry.same_site.clone(),
                    expires: entry.expires.map(|e| e as i64),
                    host_only: entry.host_only,
                });
            }
        }
        result
    }

    pub fn set_cookies_from_cdp(&self, cookies: Vec<CookieInfo>) {
        let _ = self.set_cookies_from_cdp_checked(cookies);
    }

    /// Validated CDP/seed batch insert returning the number of accepted cookies.
    pub fn set_cookies_from_cdp_checked(&self, cookies: Vec<CookieInfo>) -> usize {
        // Seeded state (import/curl, account revival): no response URL rode
        // these in, but the ring still owes the reader the login-state
        // baseline — when each cookie appeared.
        let now_f64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let max_exp_f64 = now_f64 + MAX_COOKIE_LIFETIME_SECS as f64;
        let max_exp_u64 = max_exp_f64.floor() as u64;
        let mut seeded: Vec<CookieEntry> =
            Vec::with_capacity(cookies.len().min(MAX_CDP_COOKIE_BATCH));
        let mut touched_domains = std::collections::HashSet::new();
        {
            let mut jar = self.jar_write();
            for mut cookie in cookies.into_iter().take(MAX_CDP_COOKIE_BATCH) {
                let norm_domain = cookie
                    .domain
                    .trim()
                    .trim_start_matches('.')
                    .to_ascii_lowercase();
                if cookie.path.is_empty() {
                    cookie.path = "/".to_string();
                }
                if norm_domain.is_empty()
                    || crate::site::is_known_public_suffix(&norm_domain)
                    || (cookie.name.is_empty() && cookie.value.is_empty())
                    || nameless_prefix_forbidden(&cookie.name, &cookie.value)
                    || cookie.name.len().saturating_add(cookie.value.len()) > MAX_COOKIE_PAIR_BYTES
                    || cookie.path.len() > MAX_COOKIE_PATH_BYTES
                    || !cookie.path.starts_with('/')
                    || has_cookie_ctl(&cookie.name)
                    || has_cookie_ctl(&cookie.value)
                    || has_cookie_ctl(&cookie.path)
                    || has_cookie_ctl(&norm_domain)
                    || has_cookie_ctl(&cookie.same_site)
                    || cookie.name.contains(';')
                    || cookie.name.contains('=')
                    || cookie.name.bytes().any(|b| b.is_ascii_whitespace())
                    || cookie.value.contains(';')
                    || cookie.path.contains(';')
                    || norm_domain.contains(';')
                    || cookie.same_site.contains(';')
                {
                    continue;
                }
                let lower_name = cookie.name.to_ascii_lowercase();
                let host_only = cookie
                    .host_only
                    .unwrap_or_else(|| lower_name.starts_with("__host-"));
                if lower_name.starts_with("__secure-") && !cookie.secure {
                    continue;
                }
                if lower_name.starts_with("__host-")
                    && (!cookie.secure || cookie.path != "/" || !host_only)
                {
                    continue;
                }
                let same_site = if cookie.same_site.trim().is_empty() {
                    DEFAULT_SAME_SITE.to_string()
                } else {
                    normalize_same_site(&cookie.same_site)
                };
                if same_site == "None" && !cookie.secure {
                    continue;
                }
                let (expires, expires_f64) = match cookie.expires_f64 {
                    Some(ef) if ef.is_finite() && ef > 0.0 => {
                        let clamped = ef.min(max_exp_f64);
                        (Some(clamped.floor() as u64), Some(clamped))
                    }
                    _ => match cookie.expires {
                        Some(e) if e > 0 => {
                            let eu = e as u64;
                            if eu > max_exp_u64 {
                                (Some(max_exp_u64), Some(max_exp_f64))
                            } else {
                                (Some(eu), None)
                            }
                        }
                        _ => (None, None),
                    },
                };
                let prev_seq = jar
                    .get(&norm_domain)
                    .and_then(|dc| dc.get(&(cookie.name.clone(), cookie.path.clone())))
                    .map(|e| e.creation_seq)
                    .filter(|&seq| seq != 0);
                if let Some(domain_cookies) = jar.get_mut(&norm_domain) {
                    domain_cookies.retain(|_key, entry| {
                        entry.name != cookie.name || entry.path != cookie.path
                    });
                }
                let entry = CookieEntry {
                    name: cookie.name.clone(),
                    value: cookie.value,
                    path: cookie.path.clone(),
                    domain: norm_domain.clone(),
                    host_only,
                    secure: cookie.secure,
                    http_only: cookie.http_only,
                    expires,
                    expires_f64,
                    same_site,
                    creation_seq: prev_seq.unwrap_or_else(|| self.alloc_creation_seq()),
                };
                jar.entry(norm_domain.clone())
                    .or_default()
                    .insert((cookie.name.clone(), cookie.path.clone()), entry.clone());
                touched_domains.insert(norm_domain);
                seeded.push(entry);
            }
            for dom in &touched_domains {
                evict_jar_to_caps(&mut jar, dom);
            }
        }
        let accepted = seeded.len();
        for entry in seeded {
            self.record_trace("import", "", &entry, false);
        }
        accepted
    }

    pub fn get_js_visible_cookies(&self, url: &Url) -> String {
        let host = url.host_str().unwrap_or("");
        let path = url.path();
        let is_secure = is_trustworthy_origin(url);
        let cookies = self.jar_read();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let mut matching: Vec<&CookieEntry> = Vec::new();

        for (domain, domain_cookies) in cookies.iter() {
            if !domain_matches(host, domain) {
                continue;
            }
            for entry in domain_cookies.values() {
                if entry.http_only {
                    continue;
                }
                if entry.host_only && !host.eq_ignore_ascii_case(domain) {
                    continue;
                }
                if let Some(exp) = entry.expires {
                    if exp <= now {
                        continue;
                    }
                }
                if entry.secure && !is_secure {
                    continue;
                }
                if !path_matches(path, &entry.path) {
                    continue;
                }
                matching.push(entry);
            }
        }

        sort_matching_cookies(&mut matching);
        matching
            .into_iter()
            .map(format_cookie_pair)
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn set_cookie_from_js(&self, cookie_str: &str, url: &Url) {
        if has_cookie_ctl(cookie_str) {
            return;
        }
        let parts: Vec<&str> = cookie_str.splitn(2, ';').collect();
        let name_value = trim_cookie_ows(parts[0]);
        let (name, value) = match name_value.split_once('=') {
            Some((n, v)) => (
                trim_cookie_ows(n).to_string(),
                trim_cookie_ows(v).to_string(),
            ),
            None => (String::new(), name_value.to_string()),
        };
        if (name.is_empty() && value.is_empty())
            || nameless_prefix_forbidden(&name, &value)
            || name.len().saturating_add(value.len()) > MAX_COOKIE_PAIR_BYTES
        {
            return;
        }

        let request_host = url.host_str().unwrap_or("").to_lowercase();
        let mut domain_attr: Option<String> = None;
        let mut path = default_cookie_path(url.path());
        // #137: same explicit-Path tracking as the Set-Cookie path — the
        // __Host- prefix rule reads the attribute, not the derived path.
        let mut path_attr: Option<String> = None;
        let mut secure = false;
        let mut header_expires: Option<u64> = None;
        let mut max_age_expires: Option<u64> = None;
        let mut same_site = "Lax".to_string();

        if parts.len() > 1 {
            for attr in parts[1].split(';') {
                let attr = attr.trim();
                if let Some((key, val)) = attr.split_once('=') {
                    match key.trim().to_lowercase().as_str() {
                        "domain" => {
                            domain_attr = Some(val.trim().trim_start_matches('.').to_lowercase());
                        }
                        "path" => {
                            let p = val.trim().to_string();
                            path = if p.starts_with('/') {
                                p.clone()
                            } else {
                                default_cookie_path(url.path())
                            };
                            path_attr = Some(p);
                        }
                        "expires" => {
                            if let Ok(ts) = parse_http_date(val.trim()) {
                                header_expires = Some(ts);
                            }
                        }
                        "max-age" => {
                            if let Some(exp) = parse_max_age_expires(val) {
                                max_age_expires = Some(exp);
                            }
                        }
                        "samesite" => {
                            same_site = normalize_same_site(val);
                        }
                        "httponly" => return,
                        _ => {}
                    }
                } else if attr.eq_ignore_ascii_case("httponly") {
                    return;
                } else if attr.eq_ignore_ascii_case("secure") {
                    secure = true;
                }
            }
        }
        if has_cookie_ctl(&path) || path.len() > MAX_COOKIE_PATH_BYTES {
            return;
        }
        let now_cap = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .saturating_add(MAX_COOKIE_LIFETIME_SECS);
        let expires = max_age_expires.or(header_expires).map(|e| e.min(now_cap));

        // SameSite=None without Secure is refused on document.cookie too (Chrome / RFC 6265bis).
        if same_site == "None" && !secure {
            return;
        }

        let (domain, host_only) = match resolve_cookie_domain(&request_host, domain_attr.as_deref())
        {
            Some(d) => d,
            None => return,
        };

        // Same write-side trust gate as the HTTP path: document.cookie
        // cannot store a Secure cookie from a plain-HTTP public page
        // (loopback excepted, obscura#1107).
        let trustworthy = is_trustworthy_origin(url);
        if secure && !trustworthy {
            return;
        }

        // Same prefix rules on the document.cookie write path (#67) —
        // otherwise page JS could just mint a __Host- cookie itself.
        if !cookie_prefix_ok(
            &name,
            secure,
            trustworthy,
            host_only,
            domain_attr.is_some(),
            path_attr.as_deref(),
        ) {
            return;
        }

        // RFC 6265 §5.3 storage model, non-HTTP API write (obscura #915): a
        // document.cookie write targeting an existing cookie with the same
        // (domain, name, path) whose http_only flag is set must be silently
        // ignored — both the plain overwrite and the expiry-delete form
        // below, which would otherwise let page JS evict a server-set
        // HttpOnly session cookie. Like every document.cookie failure, the
        // write is a silent no-op, never an exception.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(exp) = expires {
            if exp <= now {
                let mut cookies = self.jar_write();
                if cookies
                    .get(&domain)
                    .and_then(|dc| dc.get(&(name.clone(), path.clone())))
                    .is_some_and(|e| e.http_only)
                {
                    return;
                }
                if !trustworthy
                    && has_conflicting_secure_cookie(
                        &cookies, &domain, host_only, &name, &path, now,
                    )
                {
                    return;
                }
                if let Some(domain_cookies) = cookies.get_mut(&domain) {
                    domain_cookies.remove(&(name.clone(), path.clone()));
                    if domain_cookies.is_empty() {
                        cookies.remove(&domain);
                    }
                }
                drop(cookies);
                self.record_trace(
                    "js",
                    url.as_str(),
                    &CookieEntry {
                        name: name.clone(),
                        value: String::new(),
                        path: path.clone(),
                        domain: domain.clone(),
                        host_only,
                        secure,
                        http_only: false,
                        expires,
                        expires_f64: None,
                        same_site: same_site.clone(),
                        creation_seq: 0,
                    },
                    true,
                );
                return;
            }
        }

        let mut entry = CookieEntry {
            name: name.clone(),
            value,
            path: path.clone(),
            domain: domain.clone(),
            host_only,
            secure,
            http_only: false,
            expires,
            expires_f64: None,
            same_site: same_site.clone(),
            creation_seq: 0,
        };

        {
            let mut cookies = self.jar_write();
            if !trustworthy
                && has_conflicting_secure_cookie(&cookies, &domain, host_only, &name, &path, now)
            {
                return;
            }
            let key = (name.clone(), path.clone());
            let existing_seq = match cookies.get(&domain).and_then(|dc| dc.get(&key)) {
                Some(existing) if existing.http_only => return,
                Some(existing) => Some(existing.creation_seq).filter(|&seq| seq != 0),
                None => None,
            };
            entry.creation_seq = existing_seq.unwrap_or_else(|| self.alloc_creation_seq());
            cookies
                .entry(domain.clone())
                .or_default()
                .insert(key, entry.clone());
            evict_jar_to_caps(&mut cookies, &domain);
        }
        self.record_trace("js", url.as_str(), &entry, false);
    }

    pub fn delete_cookies_filtered(&self, name: &str, domain: &str, path: Option<&str>) {
        let mut cookies = self.jar_write();
        let matches_path = |entry_path: &str| match path {
            Some(p) => entry_path == p,
            None => true,
        };
        if domain.is_empty() {
            for domain_cookies in cookies.values_mut() {
                domain_cookies.retain(|_k, e| !(e.name == name && matches_path(&e.path)));
            }
        } else {
            let norm = domain.trim().to_ascii_lowercase();
            let stripped = norm.trim_start_matches('.');
            let domains_to_try = [norm.clone(), format!(".{stripped}"), stripped.to_string()];
            for d in &domains_to_try {
                if let Some(domain_cookies) = cookies.get_mut(d.as_str()) {
                    domain_cookies.retain(|_k, e| !(e.name == name && matches_path(&e.path)));
                }
            }
        }
    }

    pub fn clear(&self) {
        self.jar_write().clear();
    }

    /// Serialize all non-expired cookies to a JSON file.
    /// Writes atomically via tempfile then rename.
    pub fn save_to_file(&self, path: &std::path::Path) -> Result<(), std::io::Error> {
        use std::io::Write;

        let cookies = self.jar_read();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let mut all: Vec<CookieInfo> = Vec::new();
        for domain_cookies in cookies.values() {
            for entry in domain_cookies.values() {
                if let Some(exp) = entry.expires {
                    if exp <= now {
                        continue;
                    }
                }
                all.push(CookieInfo {
                    name: entry.name.clone(),
                    value: entry.value.clone(),
                    domain: entry.domain.clone(),
                    path: entry.path.clone(),
                    secure: entry.secure,
                    http_only: entry.http_only,
                    same_site: entry.same_site.clone(),
                    expires: entry.expires.map(|e| e as i64),
                    expires_f64: entry.expires_f64,
                    host_only: Some(entry.host_only),
                });
            }
        }
        // Release the jar read lock before JSON serialization and disk I/O so
        // concurrent Set-Cookie writers are never blocked on filesystem latency.
        drop(cookies);

        let json = serde_json::to_string_pretty(&all)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            // Session tokens live here; the store must not inherit the
            // process umask. Tighten explicitly instead of relying on
            // tempfile's incidental 0600 (obscura#855's perms half).
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        let mut tmp =
            tempfile::NamedTempFile::new_in(path.parent().unwrap_or(std::path::Path::new(".")))?;
        tmp.write_all(json.as_bytes())?;
        tmp.persist(path).map_err(|e| e.error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// Load cookies from a JSON file into the jar.
    /// Merges with existing cookies (does not clear).
    /// Returns the number of cookies loaded.
    pub fn load_from_file(&self, path: &std::path::Path) -> Result<usize, std::io::Error> {
        if !path.exists() {
            return Ok(0);
        }
        const MAX_COOKIE_STORE_BYTES: u64 = 32 * 1024 * 1024;
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() || meta.len() > MAX_COOKIE_STORE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cookie store is not a regular bounded file",
            ));
        }
        let data = std::fs::read_to_string(path)?;
        let cookies: Vec<CookieInfo> = serde_json::from_str(&data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let count = cookies.len();
        self.set_cookies_from_cdp(cookies);
        Ok(count)
    }
}

impl Default for CookieJar {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CookieInfo {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    #[serde(rename = "httpOnly")]
    pub http_only: bool,
    #[serde(default, rename = "sameSite")]
    pub same_site: String,
    #[serde(default)]
    pub expires: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_f64: Option<f64>,
    #[serde(default, rename = "hostOnly", skip_serializing_if = "Option::is_none")]
    pub host_only: Option<bool>,
}

impl CookieInfo {
    /// The session/account export form. An unparseable expiry is omitted
    /// and the line round-trips as a session cookie.
    pub fn to_set_cookie_line(&self) -> String {
        let mut s = format!(
            "{}={}; Domain={}; Path={}",
            self.name, self.value, self.domain, self.path
        );
        if let Some(date) = self.expires.and_then(http_date) {
            s.push_str(&format!("; Expires={date}"));
        }
        if self.secure {
            s.push_str("; Secure");
        }
        if self.http_only {
            s.push_str("; HttpOnly");
        }
        if !self.same_site.is_empty() {
            s.push_str(&format!("; SameSite={}", self.same_site));
        }
        s
    }
}

/// Everything about a cookie except its value (#102). Names, scoping and
/// expiry are metadata an operator reasons about ("which login landed, is
/// the session cookie Secure, when does it die"); the value is a
/// credential and never enters a read-back surface. Same discipline as the
/// account face (AccountSummary), one layer down.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CookieMetadata {
    pub name: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    #[serde(rename = "httpOnly")]
    pub http_only: bool,
    #[serde(default, rename = "sameSite")]
    pub same_site: String,
    /// Unix seconds; `None` = session cookie (dies with the session).
    #[serde(default)]
    pub expires: Option<i64>,
    /// Host-anchored (set without a `Domain=` attribute): sent to the
    /// exact host only, never sibling subdomains.
    #[serde(rename = "hostOnly")]
    pub host_only: bool,
}

/// RFC 6265 §5.4 step 2 cookie serialization order:
/// 1. Cookies with longer `path` attributes are listed before shorter ones.
/// 2. Among equal-length `path` attributes, cookies with earlier creation-times
///    are listed first (preserved across same-(domain, name, path) updates).
fn sort_matching_cookies(matching: &mut [&CookieEntry]) {
    matching.sort_by(|a, b| {
        b.path
            .len()
            .cmp(&a.path.len())
            .then_with(|| a.creation_seq.cmp(&b.creation_seq))
            .then_with(|| a.name.cmp(&b.name))
    });
}

// The colocated contract suite — split out riding the god-file ratchet
// cap, same shape as diting_layout's text.rs + text/tests.rs (the layering
// audit exempts tests.rs).
#[cfg(test)]
mod tests;
