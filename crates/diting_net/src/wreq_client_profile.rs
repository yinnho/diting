//! TLS profile / UA / fingerprint coherence helpers split out of
//! `wreq_client.rs` to stay under the 1,500-line cap.

use url::Url;

pub const STEALTH_USER_AGENT: &str = diting_env::chrome_target::UA_DEFAULT;

/// The TLS fingerprint stealth builds present by default. `with_proxy_and_os`
/// constructs the matching emulation and `/health` reports this string, so
/// the wire behavior and the reported name cannot drift apart.
pub const DEFAULT_TLS_FINGERPRINT: &str = diting_env::chrome_target::TLS_PROFILE_NAME;

/// Map a user-friendly TLS fingerprint name to a wreq-util `Profile` variant.
pub fn parse_tls_fingerprint(s: &str) -> Option<diting_profiles::Profile> {
    match s.to_ascii_lowercase().as_str() {
        "chrome" => Some(diting_env::chrome_target::target_tls_profile()),
        "chrome145" => Some(diting_profiles::Profile::Chrome145),
        "chrome157" => Some(diting_profiles::Profile::Chrome157),
        "chrome131" => Some(diting_profiles::Profile::Chrome131),
        "firefox133" | "firefox" => Some(diting_profiles::Profile::Firefox133),
        "firefox147" => Some(diting_profiles::Profile::Firefox147),
        "safari17_5" | "safari" => Some(diting_profiles::Profile::Safari17_5),
        "safari18" => Some(diting_profiles::Profile::Safari18),
        "edge145" | "edge" => Some(diting_profiles::Profile::Edge145),
        _ => None,
    }
}

/// Derive the TLS emulation's OS from an advertised User-Agent.
pub fn emulation_os_for_ua(ua: &str) -> diting_profiles::Platform {
    if ua.contains("Windows") {
        diting_profiles::Platform::Windows
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        diting_profiles::Platform::MacOS
    } else if ua.contains("Android") {
        diting_profiles::Platform::Android
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        diting_profiles::Platform::IOS
    } else {
        diting_profiles::Platform::Linux
    }
}

/// Browser family + major version from a User-Agent ("Chrome/152.0.0.0" ->
/// ("chrome", 152)).
pub fn ua_browser_version(ua: &str) -> Option<(&'static str, u32)> {
    let (family, marker) = if ua.contains("Edg/") {
        ("edge", "Edg/")
    } else if ua.contains("Firefox/") {
        ("firefox", "Firefox/")
    } else if ua.contains("Chrome/") {
        ("chrome", "Chrome/")
    } else if ua.contains("Safari/") {
        ("safari", "Version/")
    } else {
        return None;
    };
    let version = ua.split(marker).nth(1)?;
    let major = version.split('.').next()?.parse().ok()?;
    Some((family, major))
}

pub(super) fn fingerprint_family_version(name: &str) -> Option<(&'static str, u32)> {
    let lower = name.to_ascii_lowercase();
    let digits = lower.find(|c: char| c.is_ascii_digit())?;
    let family = match &lower[..digits] {
        "chrome" => "chrome",
        "firefox" => "firefox",
        "safari" => "safari",
        "edge" => "edge",
        _ => return None,
    };
    let major = lower[digits..].split(['_', '.']).next()?.parse().ok()?;
    Some((family, major))
}

/// The Chrome major the whole fleet claims in UA strings (and GL / uad /
/// sec-ch-ua), so UA and ClientHello agree.
pub const CLAIMED_CHROME_MAJOR: u32 = diting_env::chrome_target::CHROME_MAJOR;

/// Warn when the effective UA and the browser claim disagree on family or
/// major version.
pub fn warn_on_ua_tls_mismatch(ua: &str, tls_fingerprint: Option<&str>) -> bool {
    let Some((ua_family, ua_major)) = ua_browser_version(ua) else {
        return false;
    };
    let (tls_family, tls_major) = match tls_fingerprint {
        Some(name) => match fingerprint_family_version(name) {
            Some(v) => v,
            None => return false,
        },
        None => ("chrome", CLAIMED_CHROME_MAJOR),
    };
    if ua_family != tls_family || ua_major != tls_major {
        tracing::warn!(
            "fingerprint mismatch: UA advertises {}/{} but the TLS handshake emulates {}/{} — align DITING_UA with the tls_fingerprint (or drop the override)",
            ua_family,
            ua_major,
            tls_family,
            tls_major
        );
        true
    } else {
        false
    }
}

/// Resolve the effective User-Agent from `DITING_UA`, falling back to
/// `chrome_target::UA_DEFAULT` (macOS) so standalone clients never send a
/// mismatched Linux TLS fingerprint alongside the default macOS UA.
pub fn effective_env_ua() -> String {
    diting_env::env_knobs::default_user_agent()
}

/// Builder for the product tools' one-shot clients.
pub fn chrome_client_builder() -> diting_wire::ClientBuilder {
    let builder = crate::client::client_builder_no_env_proxy();
    if !diting_env::env_knobs::stealth_enabled() {
        return builder;
    }
    let profile = parse_tls_fingerprint(DEFAULT_TLS_FINGERPRINT)
        .unwrap_or_else(diting_env::chrome_target::target_tls_profile);
    let os = emulation_os_for_ua(&effective_env_ua());
    builder
        .emulation(
            diting_profiles::Emulation::builder()
                .profile(profile)
                .platform(os)
                .build(),
        )
        .http1_options(
            diting_wire::http1::Http1Options::builder()
                .allow_obsolete_multiline_headers_in_responses(true)
                .ignore_invalid_headers_in_responses(true)
                .build(),
        )
}

/// GETs are idempotent, so a connection reset mid-request is safe to retry once.
pub(crate) async fn send_get_with_connection_reset_retry(
    request: diting_wire::RequestBuilder,
    url: &Url,
) -> Result<diting_wire::Response, diting_wire::Error> {
    let retry = request.try_clone();
    match request.send().await {
        Err(error) if error.is_connection_reset() && url.scheme() == "https" => {
            let Some(retry) = retry else {
                return Err(error);
            };
            tracing::debug!(%url, "retrying GET after connection reset");
            retry.send().await
        }
        result => result,
    }
}

/// Merge Chrome's canonical header order with author-supplied `request_headers`
/// so HTTP/1.1 preserves the exact original casing of author header names.
pub(crate) fn merge_orig_header_order(
    base: diting_wire::header::OrigHeaderMap,
    request_headers: Option<&std::collections::HashMap<String, String>>,
) -> diting_wire::header::OrigHeaderMap {
    let Some(headers) = request_headers.filter(|h| !h.is_empty()) else {
        return base;
    };
    let mut merged = diting_wire::header::OrigHeaderMap::with_capacity(base.len() + headers.len());
    let mut seen = std::collections::HashSet::with_capacity(base.len() + headers.len());
    for (hname, case_name) in base.iter() {
        let lower = hname.as_str();
        if let Some((auth_k, _)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(lower)) {
            if seen.insert(lower.to_string()) {
                merged.insert(auth_k.clone());
            }
        } else {
            merged.insert(case_name.clone());
        }
    }
    for auth_k in headers.keys() {
        let lower = auth_k.to_ascii_lowercase();
        if seen.insert(lower) {
            merged.insert(auth_k.clone());
        }
    }
    merged
}

#[cfg(test)]
mod face_tripwire {
    #[test]
    fn fleet_face_is_one_coherent_pair() {
        let tail = super::DEFAULT_TLS_FINGERPRINT
            .strip_prefix("chrome")
            .expect("default preset is a chromeN name");
        let major: u32 = tail
            .parse()
            .unwrap_or_else(|_| panic!("default preset tail is numeric: {tail}"));
        assert_eq!(
            major,
            super::CLAIMED_CHROME_MAJOR,
            "TLS preset face and claimed UA major must move together"
        );
    }
}
