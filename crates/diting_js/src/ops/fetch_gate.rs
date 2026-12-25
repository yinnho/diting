//! The page-reachable URL gate for fetch()/XHR/dynamic-import — scheme
//! allow-list plus the private-network checks. Split from the ops god file
//! (ratchet); pure function over `url::Url`, no OpState.
use diting_net::client::policy::PRIVATE_NETWORK_HINT;

/// What [`validate_fetch_url`]'s refusal of `url` was, as a value: a port a
/// browser will not speak to, or any other policy.
pub(crate) fn gate_failure(url: &url::Url) -> diting_net::NetFailure {
    if is_web(url) && diting_net::port::restricted_port(url).is_some() {
        diting_net::NetFailure::UnsafePort
    } else {
        diting_net::NetFailure::Other
    }
}

/// Also applied by the ES module loader (obscura #849): dynamic import() is
/// as page-reachable as fetch(), so it answers to the same scheme and
/// private-network policy. The cached client these paths share never
/// auto-follows redirects, so validating the resolved specifier covers
/// every hop a fetch can actually take.
pub fn validate_fetch_url(url: &url::Url) -> Result<(), String> {
    validate_fetch_url_with_private(url, false)
}

pub fn validate_fetch_url_with_private(
    url: &url::Url,
    allow_private_network: bool,
) -> Result<(), String> {
    let policy = check_fetch_url(url, allow_private_network);
    // A browser refuses a restricted port whoever the host is, so this does
    // not answer to the private-network switch. Where the URL is also
    // refused for another reason, that reason's words stay: they carry the
    // opt-in hint. The reason otherwise is Chrome's name for it, as the
    // scheme refusal is.
    if policy.is_ok() && is_web(url) && diting_net::port::restricted_port(url).is_some() {
        return Err("net::ERR_UNSAFE_PORT".to_string());
    }
    policy
}

fn is_web(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn check_fetch_url(url: &url::Url, allow_private_network: bool) -> Result<(), String> {
    let scheme = url.scheme();
    // file:// is rejected up front for page-reachable fetch/XHR, matching the
    // deny-by-default navigation posture (upstream obscura #708: the old gate
    // allowed the scheme through and short-circuited the SSRF checks; the
    // transports couldn't actually fetch it, but the inconsistency leaked an
    // "allowed" signal to probing scripts).
    if scheme != "http" && scheme != "https" {
        // Chrome parity for page-visible probes (xhs itemark fires many
        // chrome-extension:// fetches before publish_render; 300015 text
        // literally asks to uninstall 风险插件). JS already rejects as
        // TypeError Failed to fetch; keep the network-log reason Chrome-
        // shaped too — the old "Forbidden URL scheme '...'" string was an
        // engine tell if anything inspects js_network_event.error.
        return Err("net::ERR_FAILED".to_string());
    }

    if allow_private_network || diting_net::env_allows_private_network() {
        return Ok(());
    }

    if let Some(host) = url.host() {
        match host {
            url::Host::Ipv4(ip) => {
                // Shared deny-set with navigation (is_forbidden_base), not a
                // local re-listing: the hand-rolled loopback/RFC1918 checks
                // here missed the IANA special-purpose ranges (198.18.0.0/15
                // benchmarking, 100.64/10 CGNAT metadata, 0.0.0.0/8) and the
                // embedded-IPv4 forms (mapped, 6to4, NAT64), so a page could
                // fetch addresses the navigation gate blocks (obscura #852
                // family). Scoped allow-network subtraction is built into
                // is_forbidden_ip.
                if diting_net::client::is_forbidden_ip(std::net::IpAddr::V4(ip)) {
                    return Err(format!(
                        "Access to private/internal IP address {} is not allowed{}",
                        ip, PRIVATE_NETWORK_HINT
                    ));
                }
            }
            url::Host::Ipv6(ip) => {
                if diting_net::client::is_forbidden_ip(std::net::IpAddr::V6(ip)) {
                    return Err(format!(
                        "Access to private/internal IPv6 address {} is not allowed{}",
                        ip, PRIVATE_NETWORK_HINT
                    ));
                }
            }
            url::Host::Domain(domain) => {
                let lower_domain = domain.trim_end_matches('.').to_ascii_lowercase();
                if lower_domain == "localhost"
                    || lower_domain.ends_with(".localhost")
                    || lower_domain == "127.0.0.1"
                    || lower_domain == "::1"
                {
                    return Err(format!(
                        "Access to localhost domain '{}' is not allowed{}",
                        domain, PRIVATE_NETWORK_HINT
                    ));
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_gate_blocks_trailing_dot_localhost_fqdn() {
        let _guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
        assert!(validate_fetch_url(&url::Url::parse("http://localhost./").unwrap()).is_err());
        assert!(validate_fetch_url(&url::Url::parse("http://sub.localhost./").unwrap()).is_err());
    }
}
