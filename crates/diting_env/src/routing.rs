//! Proxy routing policy (`DITING_PROXY_MODE`), `NO_PROXY` bypass matching,
//! domestic-CN direct classification, and CN geo-redirect detection.

use std::net::IpAddr;

/// Concrete routing decision for a single HTTP request when `DITING_PROXY` is
/// available and no explicit per-context proxy was forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteDecision {
    /// Route directly (loopback, `NO_PROXY`, `ProxyMode::Direct`, explicit
    /// direct rule, learned direct win, or domestic CN host).
    Direct,
    /// Route via proxy (explicit proxy rule, `ProxyMode::All`, known-blocked
    /// host, or learned proxy sentence/win).
    Proxy,
    /// Unknown host in `Auto` mode (or explicit `race` rule): start direct,
    /// hedge proxy in parallel if headers don't arrive within
    /// `route_hedge_ms()` or connect fails.
    RacePreferDirect,
    /// Unknown foreign host in `Foreign` mode: start proxy at t=0 (avoiding
    /// CN geo-redirects), hedge direct in parallel if proxy stalls beyond
    /// `route_hedge_ms()` or fails to connect.
    RacePreferProxy,
}

/// Default delay (ms) before launching the backup leg in a hedged race.
pub const DEFAULT_ROUTE_HEDGE_MS: u64 = 600;

/// Configured hedged-race delay in milliseconds (`DITING_ROUTE_HEDGE_MS`).
/// `0` disables concurrent hedging (falls back to pure single-leg + failover).
pub fn route_hedge_ms() -> u64 {
    std::env::var("DITING_ROUTE_HEDGE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_ROUTE_HEDGE_MS)
}

/// Unified per-request routing policy, consulted by both transports
/// (`StealthHttpClient` and `HttpClient`) on every hop.
///
/// Precedence:
/// 1. Loopback / private IP / `NO_PROXY` → `Direct`
/// 2. User priority rules (`proxy_rules`) → `Direct` / `Proxy` / `RacePreferDirect`
/// 3. `ProxyMode::Direct` → `Direct`; `ProxyMode::All` → `Proxy`
/// 4. Known-blocked / geo-walled hosts → `Proxy`
/// 5. Learned `route_table` memory → `Direct` / `Proxy`
/// 6. Mode default for unknown hosts:
///    - CN domestic hosts → `Direct`
///    - `Foreign` → `RacePreferProxy`
///    - `Auto` → `RacePreferDirect`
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
            crate::proxy_rules::RuleAction::Race => RouteDecision::RacePreferDirect,
        };
    }
    let mode = proxy_mode();
    match mode {
        ProxyMode::Direct => return RouteDecision::Direct,
        ProxyMode::All => return RouteDecision::Proxy,
        ProxyMode::Auto | ProxyMode::Foreign => {}
    }
    if crate::env_knobs::is_known_proxy_domain(url) {
        return RouteDecision::Proxy;
    }
    if let Some(learned) = crate::route_table::learned_route(host) {
        return match learned {
            crate::route_table::LearnedRoute::Proxy => RouteDecision::Proxy,
            crate::route_table::LearnedRoute::Direct => RouteDecision::Direct,
        };
    }
    if is_cn_direct_host(host) {
        return RouteDecision::Direct;
    }
    match mode {
        ProxyMode::Foreign => RouteDecision::RacePreferProxy,
        ProxyMode::Auto => RouteDecision::RacePreferDirect,
        ProxyMode::Direct | ProxyMode::All => unreachable!(),
    }
}

/// Like [`decide_route`], additionally considering the initiating document's
/// URL for subresource requests.
///
/// When a subresource targets an unlearned non-CN, non-`NO_PROXY` host
/// (`RouteDecision::RacePreferDirect | RouteDecision::RacePreferProxy`) and its
/// initiating document routes strictly via proxy (`RouteDecision::Proxy`), keep
/// the subresource egress-coherent with the parent document (`Proxy`) so
/// blocked/proxy-sentenced origins never hedge their CDN JS/CSS/WASM onto a
/// body-throttled direct CN leg.
pub fn decide_route_with_initiator(url: &str, initiator_url: Option<&str>) -> RouteDecision {
    let decision = decide_route(url);
    if matches!(
        decision,
        RouteDecision::RacePreferDirect | RouteDecision::RacePreferProxy
    ) {
        if let Some(init) = initiator_url.filter(|s| !s.is_empty()) {
            if decide_route(init) == RouteDecision::Proxy {
                return RouteDecision::Proxy;
            }
        }
    }
    decision
}

/// Operator-controlled routing policy when `DITING_PROXY` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyMode {
    /// Default backward-compatible mode: known-blocked hosts + learned
    /// `route_table` sentences use the proxy; other hosts try direct first
    /// with starvation bail + fallback.
    Auto,
    /// Domestic CN hosts and loopback/private hosts go direct; all other
    /// (foreign) hosts route through `DITING_PROXY` from t=0, eliminating
    /// CN-IP geo-redirects and 12s direct starvation tails.
    Foreign,
    /// Route every non-loopback, non-`NO_PROXY` host through `DITING_PROXY`.
    All,
    /// Never auto-proxy unless the caller explicitly sets `use_proxy: true`.
    Direct,
}

/// Parse `DITING_PROXY_MODE` (`auto` | `foreign` / `direct-cn` | `all` | `direct`).
pub fn proxy_mode() -> ProxyMode {
    let raw = std::env::var("DITING_PROXY_MODE").unwrap_or_default();
    parse_proxy_mode(&raw)
}

pub fn parse_proxy_mode(raw: &str) -> ProxyMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "foreign" | "direct-cn" | "direct_cn" | "cn-direct" => ProxyMode::Foreign,
        "all" | "always" => ProxyMode::All,
        "direct" | "off" | "none" => ProxyMode::Direct,
        _ => ProxyMode::Auto,
    }
}

/// True when `host` is loopback, RFC1918/private IP, `.local`, or matched by
/// `DITING_NO_PROXY` / `NO_PROXY` / `no_proxy`.
pub fn is_no_proxy_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
            }
        };
    }
    let env_val = std::env::var("DITING_NO_PROXY")
        .or_else(|_| std::env::var("NO_PROXY"))
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    matches_no_proxy_list(&h, &env_val)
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
        // Strip optional :port suffix from pattern.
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

/// True for domestic CN hosts that should stay direct under `ProxyMode::Foreign`:
/// all `.cn` TLDs plus major domestic CN apex domains.
pub fn is_cn_direct_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h.ends_with(".cn") {
        return true;
    }
    const CN_APEX_DOMAINS: &[&str] = &[
        "baidu.com",
        "qq.com",
        "weixin.qq.com",
        "163.com",
        "126.com",
        "taobao.com",
        "tmall.com",
        "1688.com",
        "alicdn.com",
        "aliyun.com",
        "alipay.com",
        "jd.com",
        "weibo.com",
        "sina.com",
        "sohu.com",
        "bilibili.com",
        "zhihu.com",
        "douban.com",
        "douyin.com",
        "doubao.com",
        "toutiao.com",
        "feishu.cn",
        "dingtalk.com",
        "douyu.com",
        "huya.com",
        "eastmoney.com",
        "hao123.com",
        "360.com",
        "so.com",
        "qianwen.com",
        "volcengine.com",
        "yuque.com",
        "sspai.com",
        "csdn.net",
        "cnblogs.com",
        "jianshu.com",
        "mi.com",
        "xiaomi.com",
        "meituan.com",
        "ctrip.com",
        "pinduoduo.com",
        "xiaohongshu.com",
        "kuaishou.com",
        "iqiyi.com",
        "youku.com",
        "mgtv.com",
        "12306.cn",
        "3dmgame.com",
        "wedoany.com",
        "cctv.com",
        "2345.com",
        "cnki.net",
        // Major domestic CN static/image/video CDNs so Foreign mode routes
        // their subresources direct at t=0 without paying a 1.2s hedge delay.
        "zhimg.com",
        "hdslb.com",
        "bdstatic.com",
        "gtimg.com",
        "byteimg.com",
        "bytedstatic.com",
        "pstatp.com",
        "qhimg.com",
        "sinaimg.cn",
        "qpic.cn",
        "aliyuncs.com",
        "myqcloud.com",
        "baidustatic.com",
        "360buyimg.com",
        "tbcdn.cn",
        "mmcdn.cn",
    ];
    CN_APEX_DOMAINS.iter().any(|d| {
        h == *d
            || h.strip_suffix(d)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Detect CN-IP geo-redirect on a direct leg: the caller requested a non-`.cn`
/// URL (without `/zh-cn`), and the server 30x-redirected to a `.cn` host or
/// `/zh-cn` path (e.g. `microsoft.com` -> `www.microsoft.com/zh-cn`,
/// `canva.com` -> `www.canva.cn`, `elsevier.com/en-us` -> `www.elsevier.cn`).
pub fn is_cn_geo_redirect(requested_url: &str, final_url: &str) -> bool {
    let (Ok(req), Ok(fin)) = (url::Url::parse(requested_url), url::Url::parse(final_url)) else {
        return false;
    };
    let (Some(req_host), Some(fin_host)) = (req.host_str(), fin.host_str()) else {
        return false;
    };
    let req_h = req_host.to_ascii_lowercase();
    let fin_h = fin_host.to_ascii_lowercase();
    if req_h.ends_with(".cn") || is_cn_direct_host(&req_h) {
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
    if fin_h.ends_with(".cn") && !req_h.ends_with(".cn") {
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
        assert_eq!(parse_proxy_mode("foreign"), ProxyMode::Foreign);
        assert_eq!(parse_proxy_mode("direct-cn"), ProxyMode::Foreign);
        assert_eq!(parse_proxy_mode("all"), ProxyMode::All);
        assert_eq!(parse_proxy_mode("direct"), ProxyMode::Direct);
    }

    #[test]
    fn matches_no_proxy_and_loopback() {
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
    fn classifies_cn_direct_hosts() {
        assert!(is_cn_direct_host("www.kdocs.cn"));
        assert!(is_cn_direct_host("s.weibo.com"));
        assert!(is_cn_direct_host("1688.com"));
        assert!(!is_cn_direct_host("www.microsoft.com"));
        assert!(!is_cn_direct_host("www.canva.com"));
        assert!(!is_cn_direct_host("www.elsevier.com"));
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
    fn subresource_inherits_proxy_from_proxied_initiator_except_cn_and_loopback() {
        assert_eq!(
            decide_route_with_initiator(
                "https://cdn-unknown.example.org/app.js",
                Some("https://gemini.google.com/"),
            ),
            RouteDecision::Proxy
        );
        // Domestic CN CDNs and loopback stay Direct even under a proxied initiator.
        assert_eq!(
            decide_route_with_initiator(
                "https://g.alicdn.com/lib.js",
                Some("https://gemini.google.com/"),
            ),
            RouteDecision::Direct
        );
        assert_eq!(
            decide_route_with_initiator(
                "http://127.0.0.1:8080/local.js",
                Some("https://gemini.google.com/"),
            ),
            RouteDecision::Direct
        );
    }
}
