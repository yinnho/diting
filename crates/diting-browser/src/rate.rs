//! Optional per-domain page-rate limiting and per-session page budgets.
//!
//! Both caps are disabled by default (`0 = unlimited`) for self-hosted
//! instances so long-running, multi-shop logged-in workflows are never cut off
//! mid-run. Operators who want hard rate caps can enable either knob via
//! `DITING_DOMAIN_RATE_PER_MIN` and `DITING_SESSION_PAGE_LIMIT`.
//!
//! Where the gate counts when enabled: page loads only, at the outermost entry
//! per path (`smart_fetch`, `do_fetch`, click/eval/screenshot/download,
//! search body-grabs, firecrawl scrapes, session navigations). Subresources
//! a page pulls are the page's business and never counted. CDP is exempt:
//! it is a raw automation surface by design, like Chrome's remote port.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);

fn per_minute() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("DITING_DOMAIN_RATE_PER_MIN")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    })
}

pub fn session_page_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("DITING_SESSION_PAGE_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    })
}

struct Window {
    count: u32,
    started: Instant,
}

static DOMAINS: LazyLock<Mutex<HashMap<String, Window>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Err with the rate-limit message when `url`'s site is over the configured
/// per-minute page budget. Disabled by default (`DITING_DOMAIN_RATE_PER_MIN=0`)
/// so self-hosted multi-tab/multi-shop automation is never throttled; operators
/// who want a cap can set a positive value. Records the attempt BEFORE the
/// fetch runs. Invalid URLs and private/loopback hosts always pass.
pub fn check_domain(url: &str) -> Result<(), String> {
    check_domain_with_limit(url, per_minute())
}

fn check_domain_with_limit(url: &str, limit: u32) -> Result<(), String> {
    if limit == 0 {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return Ok(());
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(());
    }
    let Some(host) = parsed.host_str() else {
        return Ok(());
    };
    if crate::robots::is_private_host(host) {
        return Ok(());
    }
    let site = site_bucket(host);

    let mut map = DOMAINS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let window = map.entry(site.clone()).or_insert(Window {
        count: 0,
        started: now,
    });
    if now.duration_since(window.started) >= WINDOW {
        window.count = 0;
        window.started = now;
    }
    if window.count >= limit {
        return Err(format!(
            "rate limit: {site} is capped at {limit} pages/min — \
             slow down, or raise/disable DITING_DOMAIN_RATE_PER_MIN (0 = unlimited)."
        ));
    }
    window.count += 1;

    // Bounded map: once large, drop expired windows first, then evict the
    // oldest active windows so a 60s random-domain flood cannot grow the map
    // unboundedly or trigger O(N^2) scans.
    if map.len() > 4096 {
        map.retain(|_, w| now.duration_since(w.started) < WINDOW);
        while map.len() > 4096 {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, w)| w.started)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
    }
    Ok(())
}

/// Err when a session has spent its configured page budget. Disabled by
/// default (`DITING_SESSION_PAGE_LIMIT=0`) so 24-hour logged-in workflows are
/// never cut off; operators who want a hard cap can set a positive limit.
pub fn check_page_budget(loaded: u32) -> Result<(), String> {
    check_page_budget_with_limit(loaded, session_page_limit())
}

fn check_page_budget_with_limit(loaded: u32, limit: u32) -> Result<(), String> {
    if limit == 0 || loaded < limit {
        return Ok(());
    }
    Err(format!(
        "rate limit: session page budget exhausted ({limit} pages) — \
         open a new session, or raise/disable DITING_SESSION_PAGE_LIMIT (0 = unlimited)."
    ))
}

/// The rate-limit bucket for a host: the registrable domain, so a crawler
/// rotating `www.` / `api.` / random subdomains drains one shared budget.
/// Without a full public-suffix list, two-part suffixes come from a short
/// built-in set (the common ones where last-two-labels would lump unrelated
/// registrants, e.g. everything under .co.uk); every other host buckets by
/// its last two labels.
fn site_bucket(host: &str) -> String {
    registrable_domain(host)
}

/// The registrable domain (eTLD+1) of a host, backed by the official PSL in
/// `diting_net::site`. Shared with import-curl for cookie scoping.
pub(crate) fn registrable_domain(host: &str) -> String {
    diting::diting_net::registrable_domain(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n_ok(url: &str, n: u32, limit: u32) -> u32 {
        // Count how many consecutive check_domain_with_limit calls pass for `url`.
        let mut ok = 0;
        for _ in 0..n {
            if check_domain_with_limit(url, limit).is_ok() {
                ok += 1;
            } else {
                break;
            }
        }
        ok
    }

    #[test]
    fn default_domain_rate_is_unlimited() {
        for _ in 0..50 {
            assert!(check_domain("https://unlimited-shop.example.com/item").is_ok());
        }
    }

    #[test]
    fn subdomains_share_one_budget() {
        // When an explicit positive limit is configured, www/api/other
        // subdomains of one registrable domain drain the same window.
        assert_eq!(n_ok("https://www.example.com/p1", 15, 20), 15);
        assert_eq!(n_ok("https://api.example.com/p2", 5, 20), 5);
        assert!(check_domain_with_limit("https://other.example.com/p3", 20).is_err());
    }

    #[test]
    fn two_part_suffix_buckets_split_registrants() {
        // Two registrants under .co.uk must not share a budget.
        assert_eq!(n_ok("https://shop-a.co.uk/x", 2, 2), 2);
        assert!(check_domain_with_limit("https://shop-a.co.uk/y", 2).is_err());
        assert!(check_domain_with_limit("https://shop-b.co.uk/x", 2).is_ok());
    }

    #[test]
    fn distinct_sites_have_distinct_budgets() {
        assert_eq!(n_ok("https://aaa-examplesite.org/x", 2, 2), 2);
        assert!(check_domain_with_limit("https://aaa-examplesite.org/y", 2).is_err());
        assert!(check_domain_with_limit("https://bbb-examplesite.org/x", 2).is_ok());
    }

    #[test]
    fn rejection_carries_the_stance() {
        assert_eq!(n_ok("https://rate-carpets.com/a", 20, 20), 20);
        let err = check_domain_with_limit("https://rate-carpets.com/b", 20).unwrap_err();
        assert!(err.starts_with("rate limit:"));
        assert!(err.contains("rate-carpets.com"));
        assert!(err.contains("DITING_DOMAIN_RATE_PER_MIN"));
    }

    #[test]
    fn private_and_non_http_pass_free() {
        assert!(check_domain_with_limit("http://127.0.0.1:8089/x", 1).is_ok());
        assert!(check_domain_with_limit("http://127.0.0.1:8089/y", 1).is_ok());
        assert!(check_domain_with_limit("http://localhost:1/x", 1).is_ok());
        assert!(check_domain_with_limit("http://localhost:1/y", 1).is_ok());
        assert!(check_domain_with_limit("file:///etc/hosts", 1).is_ok());
        assert!(check_domain_with_limit("not a url", 1).is_ok());
    }

    #[test]
    fn page_budget_message() {
        // Unlimited by default so long-lived logged-in sessions never hit 429.
        assert!(check_page_budget(0).is_ok());
        assert!(check_page_budget(200).is_ok());
        assert!(check_page_budget(10_000).is_ok());
        // Explicit positive cap still enforces and names the env knob.
        let err = check_page_budget_with_limit(200, 200).unwrap_err();
        assert!(err.starts_with("rate limit:"));
        assert!(err.contains("DITING_SESSION_PAGE_LIMIT"));
        assert!(check_page_budget_with_limit(199, 200).is_ok());
        assert!(check_page_budget_with_limit(0, 200).is_ok());
    }

    #[test]
    fn trailing_dot_and_case_normalized() {
        assert_eq!(site_bucket("WWW.Example.COM."), "example.com");
        assert_eq!(site_bucket("a.b.example.co.uk"), "example.co.uk");
        assert_eq!(site_bucket("example.com"), "example.com");
        assert_eq!(site_bucket("test.co.uk"), "test.co.uk");
    }
}
