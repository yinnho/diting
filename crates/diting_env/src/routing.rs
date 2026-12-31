//! Dynamic proxy routing policy (`DITING_PROXY_MODE`), `NO_PROXY` bypass
//! matching, and geo-redirect detection. Zero hardcoded domain lists — every
//! deployment learns its own direct/proxy routes dynamically into
//! `route-table.json` (plus optional user overrides in `proxy-rules.json`).

use std::net::IpAddr;

/// Concrete routing decision for a single HTTP request when a proxy is
/// available and no explicit per-context proxy was forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteDecision {
    /// Route directly (loopback, `NO_PROXY`, `ProxyMode::Direct`, explicit
    /// direct rule, or dynamically learned direct win).
    Direct,
    /// Route via proxy (explicit proxy rule, `ProxyMode::All`, or dynamically
    /// learned proxy win/sentence).
    Proxy,
    /// Unknown host (or explicit `race` rule): start direct, hedge proxy in
    /// parallel if headers don't arrive within `route_hedge_ms()` or connect
    /// fails, and persist the winner into `route_table`.
    Race,
}

/// Default delay (ms) before launching the backup leg in a hedged race.
pub const DEFAULT_ROUTE_HEDGE_MS: u64 = 600;

/// Configured hedged-race delay in milliseconds (`DITING_ROUTE_HEDGE_MS`).
/// `0` disables concurrent hedging (falls back to pure single-leg + failover).
pub fn route_hedge_ms() -> u64 {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        static CACHE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *CACHE.get_or_init(|| {
            std::env::var("DITING_ROUTE_HEDGE_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(DEFAULT_ROUTE_HEDGE_MS)
        })
    }
    #[cfg(any(test, debug_assertions))]
    {
        std::env::var("DITING_ROUTE_HEDGE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_ROUTE_HEDGE_MS)
    }
}

/// Unified per-request routing policy, consulted by every transport on every hop.
///
/// Precedence:
/// 1. Loopback / private IP / `NO_PROXY` → `Direct`
/// 2. User priority rules (`proxy-rules.json` / `DITING_PROXY_RULES`) → `Direct` / `Proxy` / `Race`
/// 3. `ProxyMode::Direct` → `Direct`; `ProxyMode::All` → `Proxy`
/// 4. Local learned `route_table` memory (`route-table.json`) → `Direct` / `Proxy`
/// 5. Unknown host → `Race` (direct first, hedge proxy after 600ms, learn winner)
pub fn decide_route(url: &str) -> RouteDecision {
    let Ok(parsed) = url::Url::parse(url) else {
        return RouteDecision::Direct;
    };
    let Some(host) = parsed.host_str() else {
        return RouteDecision::Direct;
    };
    if is_no_proxy_host(host) {
        return RouteDecision::Direct;
    }
    if let Some(action) = crate::proxy_rules::match_url(url) {
        return match action {
            crate::proxy_rules::RuleAction::Direct => RouteDecision::Direct,
            crate::proxy_rules::RuleAction::Proxy => RouteDecision::Proxy,
            crate::proxy_rules::RuleAction::Race => RouteDecision::Race,
        };
    }
    match proxy_mode() {
        ProxyMode::Direct => return RouteDecision::Direct,
        ProxyMode::All => return RouteDecision::Proxy,
        ProxyMode::Auto => {}
    }
    if let Some(learned) = crate::route_table::learned_route(host) {
        return match learned {
            crate::route_table::LearnedRoute::Proxy => RouteDecision::Proxy,
            crate::route_table::LearnedRoute::Direct => RouteDecision::Direct,
        };
    }
    RouteDecision::Race
}

/// Like [`decide_route`], keeping unlearned subresources egress-coherent with
/// a proxied initiating document (`RouteDecision::Proxy`).
pub fn decide_route_with_initiator(url: &str, initiator_url: Option<&str>) -> RouteDecision {
    let decision = decide_route(url);
    if decision == RouteDecision::Race
        && let Some(init) = initiator_url.filter(|s| !s.is_empty())
        && decide_route(init) == RouteDecision::Proxy
    {
        return RouteDecision::Proxy;
    }
    decision
}

/// Operator-controlled routing mode when a proxy is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    /// Dynamic learning + 600ms hedged racing on unknown hosts (default).
    Auto,
    /// Route every non-loopback, non-`NO_PROXY` host through the proxy.
    All,
    /// Never auto-proxy unless the caller explicitly sets `use_proxy: true`.
    Direct,
}

/// Parse `DITING_PROXY_MODE` (`auto` | `all` | `direct`).
pub fn proxy_mode() -> ProxyMode {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        static CACHE: std::sync::OnceLock<ProxyMode> = std::sync::OnceLock::new();
        *CACHE.get_or_init(|| {
            let raw = std::env::var("DITING_PROXY_MODE").unwrap_or_default();
            parse_proxy_mode(&raw)
        })
    }
    #[cfg(any(test, debug_assertions))]
    {
        let raw = std::env::var("DITING_PROXY_MODE").unwrap_or_default();
        parse_proxy_mode(&raw)
    }
}

pub fn parse_proxy_mode(raw: &str) -> ProxyMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "all" | "always" => ProxyMode::All,
        "direct" | "off" | "none" => ProxyMode::Direct,
        _ => ProxyMode::Auto,
    }
}

#[cfg(all(not(test), not(debug_assertions)))]
struct CachedNoProxy {
    wildcard: bool,
    patterns: Vec<String>,
}

#[cfg(all(not(test), not(debug_assertions)))]
fn cached_no_proxy() -> &'static CachedNoProxy {
    static CACHE: std::sync::OnceLock<CachedNoProxy> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let env_val = std::env::var("DITING_NO_PROXY")
            .or_else(|_| std::env::var("NO_PROXY"))
            .or_else(|_| std::env::var("no_proxy"))
            .unwrap_or_default();
        let mut wildcard = false;
        let mut patterns = Vec::new();
        for entry in env_val.split(',') {
            let pat = entry.trim().to_ascii_lowercase();
            if pat.is_empty() {
                continue;
            }
            if pat == "*" {
                wildcard = true;
                break;
            }
            let pat = pat.split(':').next().unwrap_or("");
            let clean = pat.trim_start_matches('.');
            if !clean.is_empty() {
                patterns.push(clean.to_string());
            }
        }
        CachedNoProxy { wildcard, patterns }
    })
}

/// True when `host` is loopback, RFC1918/private IP, `.local`, or matched by
/// `DITING_NO_PROXY` / `NO_PROXY` / `no_proxy`.
pub fn is_no_proxy_host(host: &str) -> bool {
    let trimmed = host.trim().trim_matches(['[', ']']).trim_end_matches('.');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("localhost")
        || (trimmed.len() > 10 && trimmed[trimmed.len() - 10..].eq_ignore_ascii_case(".localhost"))
        || (trimmed.len() > 6 && trimmed[trimmed.len() - 6..].eq_ignore_ascii_case(".local"))
    {
        return true;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
            }
        };
    }
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        let np = cached_no_proxy();
        if np.wildcard {
            return true;
        }
        if np.patterns.is_empty() {
            return false;
        }
        let h = trimmed.to_ascii_lowercase();
        np.patterns.iter().any(|clean| {
            h == *clean
                || h.strip_suffix(clean.as_str())
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
    }
    #[cfg(any(test, debug_assertions))]
    {
        let h = trimmed.to_ascii_lowercase();
        let env_val = std::env::var("DITING_NO_PROXY")
            .or_else(|_| std::env::var("NO_PROXY"))
            .or_else(|_| std::env::var("no_proxy"))
            .unwrap_or_default();
        matches_no_proxy_list(&h, &env_val)
    }
}

pub fn matches_no_proxy_list(host_lower: &str, list: &str) -> bool {
    for entry in list.split(',') {
        let pat = entry.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" {
            return true;
        }
        let pat = pat.split(':').next().unwrap_or("");
        let clean = pat.trim_start_matches('.');
        if clean.is_empty() {
            continue;
        }
        if host_lower == clean
            || host_lower
                .strip_suffix(clean)
                .is_some_and(|prefix| prefix.ends_with('.'))
        {
            return true;
        }
    }
    false
}

/// Detect a regional geo-redirect on a direct leg: the caller requested a
/// non-`.cn` URL (without `/zh-cn`), and the server redirected to a `.cn` host
/// or `/zh-cn` / `/zh-hans` path.
pub fn is_cn_geo_redirect(requested_url: &str, final_url: &str) -> bool {
    let (Ok(req), Ok(fin)) = (url::Url::parse(requested_url), url::Url::parse(final_url)) else {
        return false;
    };
    let (Some(req_host), Some(fin_host)) = (req.host_str(), fin.host_str()) else {
        return false;
    };
    let req_h = req_host.to_ascii_lowercase();
    let fin_h = fin_host.to_ascii_lowercase();
    if req_h.ends_with(".cn") {
        return false;
    }
    let req_path = req.path().to_ascii_lowercase();
    if req_path.contains("/zh-cn")
        || req_path.contains("/zh_cn")
        || req_path.contains("/zh-hans")
        || req_path.contains("/zh_hans")
    {
        return false;
    }
    if fin_h.ends_with(".cn") {
        return true;
    }
    let fin_path = fin.path().to_ascii_lowercase();
    fin_path.starts_with("/zh-cn")
        || fin_path.contains("/zh-cn/")
        || fin_path.starts_with("/zh-hans")
        || fin_path.contains("/zh-hans/")
        || fin_path.starts_with("/cn-cn")
        || fin_path.contains("/cn-cn/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_modes() {
        assert_eq!(parse_proxy_mode(""), ProxyMode::Auto);
        assert_eq!(parse_proxy_mode("auto"), ProxyMode::Auto);
        assert_eq!(parse_proxy_mode("all"), ProxyMode::All);
        assert_eq!(parse_proxy_mode("direct"), ProxyMode::Direct);
    }

    #[test]
    fn matches_no_proxy_and_loopback() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(is_no_proxy_host("127.0.0.1"));
        assert!(is_no_proxy_host("localhost"));
        assert!(is_no_proxy_host("192.168.1.5"));
        assert!(matches_no_proxy_list(
            "api.internal.corp",
            ".internal.corp,foo.bar"
        ));
        assert!(matches_no_proxy_list("foo.bar", "foo.bar:8080"));
        assert!(!matches_no_proxy_list("notfoo.bar", "foo.bar"));
    }

    #[test]
    fn detects_cn_geo_redirects() {
        assert!(is_cn_geo_redirect(
            "https://microsoft.com/",
            "https://www.microsoft.com/zh-cn"
        ));
        assert!(is_cn_geo_redirect(
            "https://canva.com/",
            "https://www.canva.cn/en/?display-com-option=true"
        ));
        assert!(is_cn_geo_redirect(
            "https://www.elsevier.com/en-us",
            "https://www.elsevier.cn/"
        ));
        assert!(is_cn_geo_redirect(
            "https://cloud.microsoft/",
            "https://m365.cloud.microsoft/zh-hans/#r"
        ));
        assert!(!is_cn_geo_redirect(
            "https://m365.cloud.microsoft/zh-hans/",
            "https://m365.cloud.microsoft/zh-hans/"
        ));
        assert!(!is_cn_geo_redirect(
            "https://www.feishu.cn/hc/zh-CN/articles/1",
            "https://www.feishu.cn/hc/zh-CN/articles/1"
        ));
        assert!(!is_cn_geo_redirect(
            "https://www.taobao.com/",
            "https://www.taobao.com/"
        ));
    }

    #[test]
    fn subresource_inherits_proxy_from_learned_proxied_initiator() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let init_host = "proxied-init.invalid";
        let direct_cdn = "learned-direct-cdn.invalid";
        crate::route_table::note_proxy_win(init_host);
        crate::route_table::note_route_win(direct_cdn, false, 20);

        assert_eq!(
            decide_route_with_initiator(
                "https://unknown-cdn.invalid/app.js",
                Some(&format!("https://{init_host}/")),
            ),
            RouteDecision::Proxy
        );
        // Learned-direct CDN and loopback stay Direct even under a proxied initiator.
        assert_eq!(
            decide_route_with_initiator(
                &format!("https://{direct_cdn}/lib.js"),
                Some(&format!("https://{init_host}/")),
            ),
            RouteDecision::Direct
        );
        assert_eq!(
            decide_route_with_initiator(
                "http://127.0.0.1:8080/local.js",
                Some(&format!("https://{init_host}/")),
            ),
            RouteDecision::Direct
        );

        crate::route_table::note_route_win(init_host, false, 20);
    }

    #[test]
    fn no_proxy_handles_trailing_dot_localhost() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(is_no_proxy_host("localhost."));
        assert!(is_no_proxy_host("sub.localhost."));
        assert!(is_no_proxy_host("printer.local."));
    }
}
