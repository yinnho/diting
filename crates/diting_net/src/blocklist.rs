use std::collections::HashSet;
use std::sync::OnceLock;

const PGL_LIST: &str = include_str!("pgl_domains.txt");

fn blocklist() -> &'static HashSet<&'static str> {
    static BLOCKLIST: OnceLock<HashSet<&str>> = OnceLock::new();
    BLOCKLIST.get_or_init(|| {
        let mut set = HashSet::with_capacity(4000);
        for line in PGL_LIST.lines() {
            let domain = line.trim();
            if !domain.is_empty() && !domain.starts_with('#') {
                set.insert(domain);
            }
        }
        for domain in EXTRA_DOMAINS {
            set.insert(*domain);
        }
        set
    })
}

pub fn is_blocked(host: &str) -> bool {
    let bl = blocklist();

    if bl.contains(host) {
        return true;
    }

    let mut domain = host;
    while let Some(pos) = domain.find('.') {
        domain = &domain[pos + 1..];
        if bl.contains(domain) {
            return true;
        }
    }

    false
}

/// Whether transports that default tracker blocking on (the stealth client;
/// stealth contexts also flip HttpClient's `block_trackers`) should consult
/// the blocklist. `DITING_BLOCK_TRACKERS=0|false|no|off` unwelds
/// tracker blocking from stealth TLS: auditing what a page actually loads,
/// or reproducing a bug that only happens with analytics present, needs the
/// blocklist off while the stealth transport stays on (obscura#995).
pub fn block_trackers_from_env() -> bool {
    match std::env::var("DITING_BLOCK_TRACKERS") {
        Ok(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Err(_) => true,
    }
}

static EXTRA_DOMAINS: &[&str] = &[
    // Pure analytics, telemetry, APM, and cookie-consent CMP endpoints that
    // never produce primary document content and frequently stall page load.
    "analytics.python.org",
    "collector.github.com",
    "ibytedapm.com",
    "mon.snssdk.com",
    "mcs.snssdk.com",
    "cdn.cookielaw.org",
    "geolocation.onetrust.com",
    "static.fastcmp.com",
    "flashb.id",
    "sparteo.com",
    "prebid.a-mo.net",
    "bliink.io",
    "browser.sentry-cdn.com",
    "sentry.io",
    "plausible.io",
    "us.i.posthog.com",
    "eu.i.posthog.com",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exact_match() {
        assert!(is_blocked("google-analytics.com"));
        assert!(is_blocked("doubleclick.net"));
    }

    #[test]
    fn test_subdomain_match() {
        assert!(is_blocked("www.google-analytics.com"));
        assert!(is_blocked("ssl.google-analytics.com"));
    }

    #[test]
    fn test_not_blocked() {
        assert!(!is_blocked("google.com"));
        assert!(!is_blocked("example.com"));
        assert!(!is_blocked("github.com"));
    }

    #[test]
    fn test_pgl_domains() {
        assert!(is_blocked("adnxs.com"));
        assert!(is_blocked("criteo.com"));
    }

    #[test]
    fn test_blocklist_size() {
        assert!(blocklist().len() > 3500);
    }

    struct BlockTrackersGuard(Option<std::ffi::OsString>);

    impl Drop for BlockTrackersGuard {
        fn drop(&mut self) {
            match &self.0 {
                // SAFETY: serialized under `crate::ENV_LOCK`.
                Some(v) => unsafe { std::env::set_var("DITING_BLOCK_TRACKERS", v) },
                None => unsafe { std::env::remove_var("DITING_BLOCK_TRACKERS") },
            }
        }
    }

    #[test]
    fn block_trackers_env_off_values_release_the_gate() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = BlockTrackersGuard(std::env::var_os("DITING_BLOCK_TRACKERS"));
        // SAFETY: serialized under `crate::ENV_LOCK`.
        unsafe { std::env::remove_var("DITING_BLOCK_TRACKERS") };
        assert!(
            block_trackers_from_env(),
            "unset keeps the documented stealth default"
        );

        for off in ["0", "false", "no", "off", " OFF ", "No"] {
            // SAFETY: serialized under `crate::ENV_LOCK`.
            unsafe { std::env::set_var("DITING_BLOCK_TRACKERS", off) };
            assert!(
                !block_trackers_from_env(),
                "value {off:?} must release the gate"
            );
        }
        for on in ["1", "yes", "true", "on"] {
            // SAFETY: serialized under `crate::ENV_LOCK`.
            unsafe { std::env::set_var("DITING_BLOCK_TRACKERS", on) };
            assert!(block_trackers_from_env(), "value {on:?} keeps blocking");
        }
    }
}
