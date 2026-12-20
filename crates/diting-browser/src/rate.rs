//! Per-domain page-rate limiting and per-session page budgets — the product
//! shape that keeps diting a real-time retrieval tool for agents
//! instead of a crawler.
//!
//! The stance (see README "A browser, not a crawler"): an agent arrives with
//! a question, reads a handful of pages, leaves with the answer. There is no
//! site-walking API, robots.txt is honored by default, and these two budgets
//! bound what any caller can do per minute / per session. They are deliberately
//! generous for real work (an agent grinding through a doc site or a console
//! fits easily) and deliberately fatal for the crawl pattern — same-domain
//! page after page, minute after minute.
//!
//! Where the gate counts: page loads only, at the outermost entry per path
//! (`smart_fetch`, `do_fetch`, click/eval/screenshot/download,
//! search body-grabs, firecrawl scrapes, session navigations). Subresources
//! a page pulls are the page's business and never counted. CDP is exempt:
//! it is a raw automation surface by design, like Chrome's remote port.
//!
//! Operators own their instance: `DITING_DOMAIN_RATE_PER_MIN` and
//! `DITING_SESSION_PAGE_LIMIT` (0 disables either). Hosted runs set
//! tighter values; self-hosted defaults are the loose ones.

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
            .unwrap_or(20)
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

/// Err with the stance message when `url`'s site is over the per-minute page
/// budget. Records the attempt BEFORE the fetch runs: a rate limit that only
/// counts successes is a rate limit you escape by hammering 404s. Invalid
/// URLs and private/loopback hosts pass (they fail later at fetch, and the
/// operator's own network is no one's to throttle).
pub fn check_domain(url: &str) -> Result<(), String> {
    let limit = per_minute();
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
            "rate limit: {site} is capped at {limit} pages/min — diting does real-time lookups for agents, not site crawling. \
             Slow down, or self-host and tune DITING_DOMAIN_RATE_PER_MIN."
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

    fn n_ok(url: &str, n: u32) -> u32 {
        // Count how many consecutive check_domain calls pass for `url`.
        let mut ok = 0;
        for _ in 0..n {
            if check_domain(url).is_ok() {
                ok += 1;
            } else {
                break;
            }
        }
        ok
    }

    #[test]
    fn subdomains_share_one_budget() {
        // (test env default is 20/min) — www/api/random subdomains of one
        // registrable domain drain the same window.
        assert_eq!(n_ok("https://www.example.com/p1", 15), 15);
        assert_eq!(n_ok("https://api.example.com/p2", 5), 5);
        assert!(check_domain("https://other.example.com/p3").is_err());
    }

    #[test]
    fn two_part_suffix_buckets_split_registrants() {
        // Two registrants under .co.uk must not share a budget.
        assert!(check_domain("https://shop-a.co.uk/x").is_ok());
        assert!(check_domain("https://shop-b.co.uk/x").is_ok());
    }

    #[test]
    fn distinct_sites_have_distinct_budgets() {
        assert!(check_domain("https://aaa-examplesite.org/x").is_ok());
        assert!(check_domain("https://bbb-examplesite.org/x").is_ok());
    }

    #[test]
    fn rejection_carries_the_stance() {
        n_ok("https://rate-carpets.com/a", 20);
        let err = check_domain("https://rate-carpets.com/b").unwrap_err();
        assert!(err.starts_with("rate limit:"));
        assert!(err.contains("rate-carpets.com"));
        assert!(err.contains("not site crawling"));
        assert!(err.contains("DITING_DOMAIN_RATE_PER_MIN"));
    }

    #[test]
    fn private_and_non_http_pass_free() {
        assert!(check_domain("http://127.0.0.1:8089/x").is_ok());
        assert!(check_domain("http://localhost:1/x").is_ok());
        assert!(check_domain("file:///etc/hosts").is_ok());
        assert!(check_domain("not a url").is_ok());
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
