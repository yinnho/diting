//! Site classification for Fetch-Metadata and SameSite enforcement.
//!
//! Chrome computes `Sec-Fetch-Site` and cookie send/receive permissions from
//! the *site* (registrable domain, eTLD+1) of the initiator vs the target —
//! not from full-origin equality. Comparing origins instead of sites labels
//! every sibling-subdomain request (`item.upload.taobao.com` →
//! `everyhelp.taobao.com`) as `cross-site`, a combination real Chrome never
//! produces (same-site Lax login cookies riding a self-declared cross-site
//! subrequest) and one taobao risk control punishes with a defensive logout
//! (#203). The embedded official public_suffix_list.dat is the same data
//! Chrome uses; the matcher below is the PSL's own three-rule algorithm —
//! longest matching suffix rule, `*` wildcards, `!` exceptions.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;
use url::Url;

const PSL_DATA: &str = include_str!("public_suffix_list.dat");

struct SuffixList {
    /// Rule key (lowercase, no `!` prefix, wildcards kept as `*` labels) →
    /// whether it is an exception rule. Borrows directly from `PSL_DATA` for
    /// already-lowercase lines, allocating only for Punycode IDN mirrors or
    /// uppercase rules.
    rules: HashMap<Cow<'static, str>, bool>,
    /// Maximum label count across all rules in `rules` (currently 7). Caps
    /// `suffix_match` to O(1) work even on adversarial thousand-label hosts.
    max_rule_labels: usize,
}

/// Convert any non-ASCII labels in a PSL rule to ASCII Punycode so rules like
/// `公司.cn` match `url::Url::host_str()` outputs (`xn--55qx5d.cn`), while
/// preserving `*` wildcards.
fn punycode_psl_rule(lc_rule: &str) -> Option<String> {
    if lc_rule.is_ascii() {
        return None;
    }
    let mut labels = Vec::new();
    for label in lc_rule.split('.') {
        if label == "*" || label.is_ascii() {
            labels.push(label.to_string());
        } else if let Ok(url::Host::Domain(ascii)) = url::Host::parse(label) {
            labels.push(ascii);
        } else {
            return None;
        }
    }
    let ascii_rule = labels.join(".");
    (ascii_rule != lc_rule).then_some(ascii_rule)
}

fn suffix_list() -> &'static SuffixList {
    static LIST: OnceLock<SuffixList> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut rules: HashMap<Cow<'static, str>, bool> = HashMap::new();
        let mut max_rule_labels = 1usize;
        for line in PSL_DATA.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with("//") {
                continue;
            }
            if let Some(rule) = line.split_whitespace().next() {
                let (rule, exception) = match rule.strip_prefix('!') {
                    Some(r) => (r, true),
                    None => (rule, false),
                };
                let key: Cow<'static, str> = if rule.is_ascii() {
                    if rule.bytes().any(|b| b.is_ascii_uppercase()) {
                        Cow::Owned(rule.to_ascii_lowercase())
                    } else {
                        Cow::Borrowed(rule)
                    }
                } else if rule.chars().any(char::is_uppercase) {
                    Cow::Owned(rule.to_lowercase())
                } else {
                    Cow::Borrowed(rule)
                };
                let label_count = key.split('.').count();
                max_rule_labels = max_rule_labels.max(label_count);
                if let Some(ascii_rule) = punycode_psl_rule(&key) {
                    max_rule_labels = max_rule_labels.max(ascii_rule.split('.').count());
                    rules.insert(Cow::Owned(ascii_rule), exception);
                }
                rules.insert(key, exception);
            }
        }
        rules.shrink_to_fit();
        SuffixList {
            rules,
            max_rule_labels,
        }
    })
}

/// Result of matching `labels` against `public_suffix_list.dat`: `(start_index, matched_explicit_rule)`.
fn suffix_match(labels: &[&str]) -> (usize, bool) {
    if labels.is_empty() {
        return (0, false);
    }
    let list = suffix_list();
    let mut best: Option<usize> = None; // start index of the longest matching rule
    let mut exception: Option<usize> = None;
    let first_start = labels.len().saturating_sub(list.max_rule_labels);
    for start in first_start..labels.len() {
        let mut candidates: Vec<String> = vec![labels[start..].join(".")];
        // Wildcard rules: any single label replaced by `*`.
        for k in start..labels.len() {
            let mut parts: Vec<&str> = labels[start..].to_vec();
            parts[k - start] = "*";
            candidates.push(parts.join("."));
        }
        for cand in candidates {
            match list.rules.get(cand.as_str()) {
                Some(&true) => exception = Some(start),
                // Longest rule wins: keep the smallest start index.
                Some(&false) if best.is_none_or(|b| start < b) => best = Some(start),
                _ => {}
            }
        }
    }
    // An exception rule wins: the public suffix is the rule minus its
    // leftmost label. No match at all → the default `*` rule: last label.
    match exception {
        Some(start) => (start + 1, true),
        None => match best {
            Some(start) => (start, true),
            None => (labels.len() - 1, false),
        },
    }
}

/// Index into `labels` where the public suffix begins (PSL algorithm). IPs
/// never get here — see [`registrable_domain`].
fn suffix_start(labels: &[&str]) -> usize {
    suffix_match(labels).0
}

/// True when `host` itself is a known public suffix in `public_suffix_list.dat`
/// (e.g. `com`, `co.uk`, `github.io`, or wildcard `b.ck` under `*.ck`, while
/// exception `www.ck` under `!www.ck` and unlisted single-label names like
/// `localhost` return `false`). Used by RFC 6265 §5.3 step 5 cookie `Domain`
/// supercookie rejection.
pub fn is_known_public_suffix(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_lowercase();
    let unbracketed = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    if h.is_empty() || unbracketed.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    let labels: Vec<&str> = h.split('.').collect();
    if labels.iter().any(|l| l.is_empty()) {
        return false;
    }
    let (start, is_known) = suffix_match(&labels);
    is_known && start == 0
}

/// Registrable domain (eTLD+1) of a bare host. Hosts with no registrable
/// domain — IPs, `localhost`, hosts that are themselves a public suffix —
/// are their own opaque site: equal only to themselves.
pub fn registrable_domain(host: &str) -> String {
    let h = host.trim_end_matches('.').to_lowercase();
    let unbracketed = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    if unbracketed.parse::<std::net::IpAddr>().is_ok() {
        return h;
    }
    if h == "localhost" || h.ends_with(".localhost") {
        return "localhost".to_string();
    }
    let labels: Vec<&str> = h.split('.').collect();
    let start = suffix_start(&labels);
    if start == 0 {
        h
    } else {
        labels[start - 1..].join(".")
    }
}

/// Schemeful same-site (Chrome): both http(s), same scheme, same registrable
/// domain. Port and path do not participate.
pub fn is_same_site(a: &Url, b: &Url) -> bool {
    if a.scheme() != b.scheme() || !matches!(a.scheme(), "http" | "https") {
        return false;
    }
    match (a.host_str(), b.host_str()) {
        (Some(ha), Some(hb)) => registrable_domain(ha) == registrable_domain(hb),
        _ => false,
    }
}

/// `Sec-Fetch-Site` value for a request from `initiator` to `target`, per the
/// Fetch spec's four-value vocabulary. `None` initiator = address-bar /
/// tool-initiated navigation → `"none"`.
pub fn sec_fetch_site(initiator: Option<&Url>, target: &Url) -> &'static str {
    let Some(init) = initiator else { return "none" };
    if init.origin() == target.origin() {
        "same-origin"
    } else if is_same_site(init, target) {
        "same-site"
    } else {
        "cross-site"
    }
}

/// `Sec-Fetch-Site` across a redirect chain given precomputed boundary flags
/// per W3C Fetch Metadata §2.1: the most restrictive relationship seen across
/// all hops (`cross-site` > `same-site` > `same-origin`, or `"none"` for a
/// direct navigation without a cross-site hop).
pub fn sec_fetch_site_with_chain_flags(
    initiator: Option<&Url>,
    target: &Url,
    crossed_site: bool,
    crossed_origin: bool,
) -> &'static str {
    if crossed_site {
        return "cross-site";
    }
    let base = sec_fetch_site(initiator, target);
    if crossed_origin && base == "same-origin" {
        "same-site"
    } else {
        base
    }
}

/// `Sec-Fetch-Site` across an explicit redirect URL chain (`redirects` are the
/// prior URLs in the chain before `target`), per W3C Fetch Metadata §2.1.
/// Downgrades `"same-origin"` → `"same-site"` on cross-origin same-site bounces
/// (`a.example.com` → `b.example.com` → `a.example.com`) and → `"cross-site"`
/// whenever any hop leaves the target's schemeful site.
pub fn sec_fetch_site_for_chain(
    initiator: Option<&Url>,
    redirects: &[Url],
    target: &Url,
) -> &'static str {
    let crossed_site = redirects.iter().any(|u| !is_same_site(u, target));
    let crossed_origin = redirects.iter().any(|u| u.origin() != target.origin());
    sec_fetch_site_with_chain_flags(initiator, target, crossed_site, crossed_origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn sibling_subdomains_are_same_site_not_cross() {
        // The #203 shape: item.upload.taobao.com → everyhelp.taobao.com.
        assert_eq!(
            sec_fetch_site(
                Some(&u("https://item.upload.taobao.com/sell/v2/publish.htm")),
                &u("https://everyhelp.taobao.com/version/getWidgetVersion")
            ),
            "same-site"
        );
    }

    #[test]
    fn same_origin_and_true_cross_site() {
        assert_eq!(
            sec_fetch_site(
                Some(&u("https://a.taobao.com/x")),
                &u("https://a.taobao.com/y")
            ),
            "same-origin"
        );
        assert_eq!(
            sec_fetch_site(
                Some(&u("https://item.upload.taobao.com/")),
                &u("https://g.alicdn.com/main.css")
            ),
            "cross-site"
        );
    }

    #[test]
    fn port_difference_is_same_site() {
        // Cross-origin (port), same-site: the loopback test stand-in for
        // sibling subdomains.
        assert_eq!(
            sec_fetch_site(
                Some(&u("http://localhost:8080/")),
                &u("http://localhost:8081/x")
            ),
            "same-site"
        );
    }

    #[test]
    fn second_level_suffixes_and_the_suffix_themselves() {
        // com.cn is a public suffix: a.baidu.com.cn vs b.baidu.com.cn are
        // same-site; baidu.com.cn vs baidu.com are cross-site.
        assert!(is_same_site(
            &u("https://a.baidu.com.cn/"),
            &u("https://b.baidu.com.cn/")
        ));
        assert!(!is_same_site(
            &u("https://baidu.com.cn/"),
            &u("https://www.baidu.com/")
        ));
        // github.io is a public suffix: user repos are distinct sites.
        assert!(!is_same_site(
            &u("https://alice.github.io/"),
            &u("https://bob.github.io/")
        ));
    }

    #[test]
    fn exception_and_wildcard_rules() {
        // PSL doc examples: *.ck is a wildcard, www.ck the exception — so
        // www.ck's suffix is ck (registrable www.ck), while a.b.ck's suffix
        // is b.ck (registrable a.b.ck itself, the wildcard rule's shape).
        assert_eq!(registrable_domain("www.ck"), "www.ck");
        assert_eq!(registrable_domain("a.b.ck"), "a.b.ck");
        assert_eq!(registrable_domain("x.y.www.ck"), "www.ck");
        assert_eq!(registrable_domain("test.example.com"), "example.com");
    }

    #[test]
    fn schemeful_and_opaque_hosts() {
        // http vs https are different sites (schemeful same-site).
        assert!(!is_same_site(
            &u("http://a.taobao.com/"),
            &u("https://b.taobao.com/")
        ));
        // IP and localhost have no registrable domain: opaque, equal only to
        // themselves.
        assert_eq!(
            sec_fetch_site(
                Some(&u("http://localhost:8080/")),
                &u("http://127.0.0.1:8080/x")
            ),
            "cross-site"
        );
        assert!(is_same_site(
            &u("http://127.0.0.1:8080/"),
            &u("http://127.0.0.1:9999/x")
        ));
        assert_eq!(registrable_domain("localhost"), "localhost");
    }

    #[test]
    fn no_initiator_is_none() {
        assert_eq!(sec_fetch_site(None, &u("https://taobao.com/")), "none");
    }

    #[test]
    fn sec_fetch_site_for_chain_downgrades_same_site_and_cross_site_bounces() {
        let a_init = u("https://a.example.com/start");
        let b_mid = u("https://b.example.com/bounce");
        let a_end = u("https://a.example.com/end");
        let evil = u("https://evil.test/bounce");

        // Same-origin -> same-site -> same-origin bounce must downgrade to "same-site".
        assert_eq!(
            sec_fetch_site_for_chain(Some(&a_init), &[a_init.clone(), b_mid.clone()], &a_end),
            "same-site"
        );
        // Any cross-site hop downgrades to "cross-site" even if landing back on origin A.
        assert_eq!(
            sec_fetch_site_for_chain(Some(&a_init), &[a_init.clone(), evil.clone()], &a_end),
            "cross-site"
        );
        // Pure same-origin redirect stays "same-origin".
        assert_eq!(
            sec_fetch_site_for_chain(Some(&a_init), std::slice::from_ref(&a_init), &a_end),
            "same-origin"
        );
        // Address-bar navigation (None initiator) stays "none" on same-site hop,
        // downgrades to "cross-site" on cross-site hop.
        assert_eq!(
            sec_fetch_site_for_chain(None, &[a_init.clone(), b_mid], &a_end),
            "none"
        );
        assert_eq!(
            sec_fetch_site_for_chain(None, &[a_init, evil], &a_end),
            "cross-site"
        );
    }

    #[test]
    fn known_public_suffix_distinguishes_listed_rules_from_unlisted_hosts() {
        assert!(is_known_public_suffix("com"));
        assert!(is_known_public_suffix("co.uk"));
        assert!(is_known_public_suffix("com.cn"));
        assert!(is_known_public_suffix("github.io"));
        assert!(is_known_public_suffix("b.ck"));
        assert!(!is_known_public_suffix("www.ck"));
        assert!(!is_known_public_suffix("example.com"));
        assert!(!is_known_public_suffix("localhost"));
        assert!(!is_known_public_suffix("intranet"));
        assert!(!is_known_public_suffix("127.0.0.1"));
    }

    #[test]
    fn psl_many_label_host_is_fast_and_exact() {
        let deep = format!("{}a.co.uk", "sub.".repeat(2_000));
        assert_eq!(registrable_domain(&deep), "a.co.uk");
        assert!(!is_known_public_suffix(&deep));
        assert_eq!(suffix_match(&[]), (0, false));
    }

    #[test]
    fn bracketed_ipv6_literals_stay_opaque_sites() {
        assert_eq!(registrable_domain("[::1]"), "[::1]");
        assert_eq!(
            registrable_domain("[::ffff:127.0.0.1]"),
            "[::ffff:127.0.0.1]"
        );
        assert!(!is_known_public_suffix("[::ffff:127.0.0.1]"));
    }

    #[test]
    fn round60_idn_punycode_psl_blocks_supercookies_and_same_site_bypass() {
        // Multi-label IDN public suffixes (`公司.cn` -> `xn--55qx5d.cn`,
        // `公司.hk` -> `xn--55qx5d.hk`) must match Punycode hosts emitted by `Url::host_str()`.
        assert!(is_known_public_suffix("xn--55qx5d.cn"));
        assert!(is_known_public_suffix("公司.cn"));
        assert!(is_known_public_suffix("xn--55qx5d.hk"));
        assert_eq!(
            registrable_domain("alice.xn--55qx5d.cn"),
            "alice.xn--55qx5d.cn"
        );
        assert_eq!(
            registrable_domain("sub.alice.xn--55qx5d.cn"),
            "alice.xn--55qx5d.cn"
        );
        assert_eq!(registrable_domain("bob.xn--55qx5d.cn"), "bob.xn--55qx5d.cn");
        assert!(!is_same_site(
            &u("https://alice.xn--55qx5d.cn/"),
            &u("https://bob.xn--55qx5d.cn/"),
        ));
    }

    #[test]
    fn psl_ascii_suffixes_use_zero_alloc_borrowed_keys() {
        let list = suffix_list();
        for suffix in ["com", "co.uk", "github.io"] {
            let (key, &is_exc) = list
                .rules
                .get_key_value(suffix)
                .unwrap_or_else(|| panic!("expected PSL rule for {suffix}"));
            assert!(!is_exc);
            assert!(
                matches!(key, Cow::Borrowed(_)),
                "expected zero-alloc Cow::Borrowed key for {suffix}, got Owned"
            );
        }
        let borrowed = list
            .rules
            .keys()
            .filter(|k| matches!(k, Cow::Borrowed(_)))
            .count();
        let owned = list.rules.len() - borrowed;
        assert!(
            borrowed > 9_500,
            "expected >9500 borrowed PSL keys, got {borrowed}"
        );
        assert!(
            owned < 1_000,
            "expected only IDN punycode keys to allocate, got {owned} owned keys"
        );
    }
}
