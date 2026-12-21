//! Shared URL and cookie validation rules enforced uniformly across all
//! product faces (REST, CDP, WebDriver, MCP, Firecrawl).

use url::Url;

/// Maximum accepted length for standard URLs (`http:`, `https:`, `about:`, `file:`).
pub(crate) const MAX_STANDARD_URL_LEN: usize = 64 * 1024;
/// Maximum accepted length for `data:` URLs (2 MiB).
pub(crate) const MAX_DATA_URL_LEN: usize = 2 * 1024 * 1024;
/// Maximum accepted length for a cookie `Path` attribute.
pub(crate) const MAX_COOKIE_PATH_LEN: usize = 4096;

/// True when `s` contains ASCII control bytes (`< 0x20` or `0x7f`).
#[inline]
pub(crate) fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Validates basic URL framing (no control characters and within scheme length
/// ceiling). Used by CDP `Target.createTarget` and all face navigation checks.
pub(crate) fn validate_url_framing(raw: &str) -> Result<(), &'static str> {
    let max_len = if raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        MAX_DATA_URL_LEN
    } else {
        MAX_STANDARD_URL_LEN
    };
    if raw.len() > max_len || has_control_chars(raw) {
        return Err("invalid URL: exceeds length limit or contains control characters");
    }
    Ok(())
}

/// True only when `raw` parses as an `http:` or `https:` URL with valid
/// framing (blocks `file://`, `data:`, `javascript:`, `vbscript:`, etc.).
pub(crate) fn is_http_or_https(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || validate_url_framing(trimmed).is_err() {
        return false;
    }
    Url::parse(trimmed).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Validates a top-level navigation URL across REST, MCP, and WebDriver faces.
///
/// Permits `about:blank` (including `#fragment`), `http:`, `https:`, `data:`,
/// and optionally `file:` when `allow_file_if_enabled` is true and the
/// process-wide `--allow-file-access` / `DITING_ALLOW_FILE_ACCESS` gate is on.
pub(crate) fn validate_nav_url(raw: &str, allow_file_if_enabled: bool) -> Result<(), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("navigation URL must not be empty");
    }
    validate_url_framing(trimmed)?;
    if trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed
            .get(..12)
            .is_some_and(|p| p.eq_ignore_ascii_case("about:blank#"))
    {
        return Ok(());
    }
    let parsed = Url::parse(trimmed).map_err(|_| "invalid navigation URL")?;
    match parsed.scheme() {
        "http" | "https" | "data" => Ok(()),
        "file" if allow_file_if_enabled && diting::diting_net::client::allow_file_access() => {
            Ok(())
        }
        "file" => Err("file:// navigation is disabled"),
        _ => Err("unsupported URL scheme: only http, https, data, and about:blank are allowed"),
    }
}

/// RFC 6265 domain-match check between an active document host and a cookie's
/// `Domain` attribute (never allows IP literal subdomain suffix matches).
pub(crate) fn cookie_host_matches(host: &str, cookie_domain: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let d = cookie_domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if h.is_empty() || d.is_empty() {
        return false;
    }
    if h == d {
        return true;
    }
    let unbracketed = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    if unbracketed.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    diting::diting_net::cookies::domain_matches_host(&h, &d)
}

/// Syntax-level cookie check (control characters, header delimiters, and path
/// length) shared by CDP and WebDriver parameter parsers.
pub(crate) fn validate_cookie_syntax(
    name: &str,
    value: &str,
    domain: &str,
    path: &str,
) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("cookie name must be a non-empty string");
    }
    if has_control_chars(name)
        || has_control_chars(value)
        || has_control_chars(path)
        || has_control_chars(domain)
        || name.contains(';')
        || name.contains('=')
        || name.bytes().any(|b| b.is_ascii_whitespace())
        || value.contains(';')
        || path.contains(';')
        || domain.contains(';')
        || path.len() > MAX_COOKIE_PATH_LEN
    {
        return Err("cookie contains invalid characters");
    }
    Ok(())
}

/// Error category returned by [`validate_cookie_fields`] so WebDriver can map
/// domain rejections to `"invalid cookie domain"` and syntax/flag errors to
/// `"invalid argument"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CookieValidationError {
    InvalidArgument(&'static str),
    InvalidDomain(&'static str),
}

/// Full RFC 6265 + WebDriver/face cookie validation. Returns the normalized
/// lowercase domain (without leading dot) on success.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_cookie_fields(
    name: &str,
    value: &str,
    raw_domain: &str,
    path: &str,
    secure: bool,
    host_only: bool,
    same_site: &str,
    active_host: Option<&str>,
) -> Result<String, CookieValidationError> {
    validate_cookie_syntax(name, value, raw_domain, path)
        .map_err(CookieValidationError::InvalidArgument)?;
    let domain = raw_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() || diting::diting_net::site::is_known_public_suffix(&domain) {
        return Err(CookieValidationError::InvalidDomain(
            "cookie domain is missing, malformed, or a public suffix",
        ));
    }
    if let Some(active) = active_host {
        if !cookie_host_matches(active, &domain) {
            return Err(CookieValidationError::InvalidDomain(
                "cookie domain does not match active document host",
            ));
        }
    }
    if same_site.eq_ignore_ascii_case("none") && !secure {
        return Err(CookieValidationError::InvalidArgument(
            "SameSite=None cookies require Secure",
        ));
    }
    if name
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("__Secure-"))
        && !secure
    {
        return Err(CookieValidationError::InvalidArgument(
            "__Secure- cookies require Secure",
        ));
    }
    if name
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("__Host-"))
        && (!secure || !host_only || path != "/")
    {
        return Err(CookieValidationError::InvalidArgument(
            "__Host- cookies require Secure, Path=/, and no Domain attribute",
        ));
    }
    Ok(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_and_http_url_validation_rejects_dangerous_schemes_and_control_bytes() {
        assert!(is_http_or_https("https://example.com/path"));
        assert!(is_http_or_https("HTTP://example.com/"));
        assert!(!is_http_or_https("file:///etc/passwd"));
        assert!(!is_http_or_https("javascript:alert(1)"));
        assert!(!is_http_or_https("https://example.com/\r\nX-Injected: 1"));

        assert!(validate_nav_url("about:blank", false).is_ok());
        assert!(validate_nav_url("about:blank#step1", false).is_ok());
        assert!(validate_nav_url("https://example.com/", false).is_ok());
        assert!(validate_nav_url("data:text/html,<h1>hi</h1>", false).is_ok());
        assert!(validate_nav_url("javascript:alert(1)", true).is_err());
        assert!(validate_nav_url("file:///etc/passwd", false).is_err());
        assert!(validate_nav_url("https://example.com/\0bad", true).is_err());
    }

    #[test]
    fn shared_cookie_validation_enforces_psl_prefixes_samesite_and_host_match() {
        assert_eq!(
            validate_cookie_fields(
                "sid",
                "abc",
                ".example.com",
                "/",
                true,
                false,
                "Lax",
                Some("sub.example.com"),
            ),
            Ok("example.com".to_string())
        );
        assert!(matches!(
            validate_cookie_fields(
                "sid",
                "v; evil=1",
                "example.com",
                "/",
                false,
                true,
                "",
                None
            ),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_cookie_fields("sid", "1", "com", "/", false, false, "", None),
            Err(CookieValidationError::InvalidDomain(_))
        ));
        assert!(matches!(
            validate_cookie_fields(
                "sid",
                "1",
                "other.com",
                "/",
                false,
                false,
                "",
                Some("example.com"),
            ),
            Err(CookieValidationError::InvalidDomain(_))
        ));
        assert!(matches!(
            validate_cookie_fields("sid", "1", "example.com", "/", false, true, "None", None),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_cookie_fields(
                "__Secure-id",
                "1",
                "example.com",
                "/",
                false,
                true,
                "",
                None,
            ),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_cookie_fields(
                "__Host-id",
                "1",
                "example.com",
                "/sub",
                true,
                true,
                "",
                None,
            ),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_cookie_fields(
                "__host-id",
                "1",
                "example.com",
                "/sub",
                true,
                true,
                "",
                None,
            ),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(matches!(
            validate_cookie_fields(
                "__SECURE-id",
                "1",
                "example.com",
                "/",
                false,
                true,
                "",
                None,
            ),
            Err(CookieValidationError::InvalidArgument(_))
        ));
        assert!(!cookie_host_matches("127.0.0.1", "0.0.1"));
    }
}
