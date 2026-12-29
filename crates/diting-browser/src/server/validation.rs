//! Shared URL, cookie, and filesystem-path validation rules enforced uniformly
//! across all product faces (REST, CDP, WebDriver, BiDi, MCP, Firecrawl).

use std::path::{Path, PathBuf};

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
    if let Some(active) = active_host
        && !cookie_host_matches(active, &domain)
    {
        return Err(CookieValidationError::InvalidDomain(
            "cookie domain does not match active document host",
        ));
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

const DOWNLOAD_DIR_REJECTED: &str = "invalid destination directory: must be an absolute path inside the allowed download root (set DITING_ALLOW_FILE_ACCESS=1 or DITING_DOWNLOAD_DIR)";

/// Collect allowed download/screencast roots:
/// - `lexical`: raw and canonicalized roots for pre-stat lexical containment
/// - `canonical`: canonicalized roots for symlink-safe post-resolution checks
fn allowed_download_roots() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut raw_roots = vec![std::env::temp_dir()];
    #[cfg(unix)]
    raw_roots.push(PathBuf::from("/tmp"));
    if let Some(d) = diting::env_knobs::download_dir_override() {
        raw_roots.push(d);
    }
    let mut lexical = Vec::with_capacity(raw_roots.len() * 2);
    let mut canonical = Vec::with_capacity(raw_roots.len());
    for root in raw_roots {
        if !root.as_os_str().is_empty() {
            if !lexical.contains(&root) {
                lexical.push(root.clone());
            }
            if let Ok(c) = std::fs::canonicalize(&root) {
                if !lexical.contains(&c) {
                    lexical.push(c.clone());
                }
                if !canonical.contains(&c) {
                    canonical.push(c);
                }
            }
        }
    }
    (lexical, canonical)
}

/// Validate that `raw` is a safe download or screencast destination directory:
/// - Non-empty, no NUL bytes, absolute path, and no `..` (`ParentDir`) segments.
/// - Unless `--allow-file-access` / `DITING_ALLOW_FILE_ACCESS` is enabled:
///   1. Rejects lexically BEFORE any filesystem stat/metadata probe on `raw`,
///      preventing host path existence/permission leaks outside allowed roots.
///   2. Resolves symlinks along the longest existing ancestor (rejecting
///      dangling symlinks) and enforces containment within canonical
///      `std::env::temp_dir()`, `/tmp` (Unix), or `DITING_DOWNLOAD_DIR`.
///   3. Returns a uniform error string for all rejected paths.
pub(crate) fn validate_download_dir(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(DOWNLOAD_DIR_REJECTED.to_string());
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(DOWNLOAD_DIR_REJECTED.to_string());
    }
    let allow_all = diting::diting_net::client::allow_file_access();
    let canonical_roots = if allow_all {
        Vec::new()
    } else {
        let (lexical_roots, canonical_roots) = allowed_download_roots();
        // Check lexical root containment BEFORE any filesystem syscall on `path`
        // so rejected paths outside allowed roots never leak existence/permissions.
        if !lexical_roots.iter().any(|r| path.starts_with(r)) {
            return Err(DOWNLOAD_DIR_REJECTED.to_string());
        }
        canonical_roots
    };

    // Resolve symlinks via the longest existing ancestor without creating dirs.
    let mut cur = path;
    let mut suffix = Vec::new();
    let base = loop {
        match std::fs::canonicalize(cur) {
            Ok(c) => break c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Reject dangling symlinks (symlink exists, target does not).
                if let Ok(meta) = std::fs::symlink_metadata(cur)
                    && meta.file_type().is_symlink()
                {
                    return Err(DOWNLOAD_DIR_REJECTED.to_string());
                }
                let Some(name) = cur.file_name() else {
                    return Err(DOWNLOAD_DIR_REJECTED.to_string());
                };
                suffix.push(name.to_os_string());
                cur = cur
                    .parent()
                    .ok_or_else(|| DOWNLOAD_DIR_REJECTED.to_string())?;
            }
            Err(_) => return Err(DOWNLOAD_DIR_REJECTED.to_string()),
        }
    };
    let mut resolved = base;
    for seg in suffix.into_iter().rev() {
        resolved.push(seg);
    }

    if !allow_all && !canonical_roots.iter().any(|r| resolved.starts_with(r)) {
        return Err(DOWNLOAD_DIR_REJECTED.to_string());
    }
    Ok(resolved)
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

    #[test]
    fn validate_download_dir_sandboxes_paths_uniformly_without_existence_leak() {
        let tmp_sub = std::env::temp_dir().join("diting-validation-dl-test");
        assert!(validate_download_dir(tmp_sub.to_str().unwrap()).is_ok());

        let traversal = format!("{}/../etc", std::env::temp_dir().display());
        let err_traversal = validate_download_dir(&traversal).unwrap_err();
        let err_nul = validate_download_dir("/tmp/bad\0dir").unwrap_err();
        let err_rel = validate_download_dir("relative/path").unwrap_err();
        let err_tilde = validate_download_dir("~/.ssh").unwrap_err();
        assert_eq!(err_traversal, err_nul);
        assert_eq!(err_nul, err_rel);
        assert_eq!(err_rel, err_tilde);

        if !diting::diting_net::client::allow_file_access() {
            let err_etc = validate_download_dir("/etc").unwrap_err();
            let err_nonexistent =
                validate_download_dir("/definitely-nonexistent-host-dir-12345").unwrap_err();
            assert_eq!(
                err_etc, err_nonexistent,
                "existing and nonexistent out-of-sandbox paths must return identical errors"
            );

            #[cfg(unix)]
            {
                let td = tempfile::tempdir().unwrap();
                let esc = td.path().join("esc-etc");
                std::os::unix::fs::symlink("/etc", &esc).unwrap();
                assert_eq!(
                    validate_download_dir(esc.to_str().unwrap()).unwrap_err(),
                    err_etc
                );
                let dangling = td.path().join("dangling");
                std::os::unix::fs::symlink("/etc/definitely-missing-sub-999", &dangling).unwrap();
                assert_eq!(
                    validate_download_dir(dangling.to_str().unwrap()).unwrap_err(),
                    err_etc
                );
            }
        }
    }
}
