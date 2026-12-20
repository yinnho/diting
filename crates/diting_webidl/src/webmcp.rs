//! Pure algorithms of the WebMCP imperative API (`document.modelContext`).
//!
//! No V8 and no DOM in here: the engine binding lives in
//! `webidl::dom::webmcp_api`, which calls these helpers. Everything is derived from
//! the WebMCP draft and the observable behaviour pinned by the web-platform
//! tests, and is unit-tested below.

use std::cmp::Ordering;

/// Longest tool name the registry accepts.
pub const MAX_TOOL_NAME_LEN: usize = 128;

/// Why a tool name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolNameError {
    Empty,
    TooLong,
    BadChar,
}

/// A tool name is 1..=128 ASCII characters out of `[A-Za-z0-9_.-]`.
pub fn validate_tool_name(name: &str) -> Result<(), ToolNameError> {
    if name.is_empty() {
        return Err(ToolNameError::Empty);
    }
    if name.len() > MAX_TOOL_NAME_LEN {
        return Err(ToolNameError::TooLong);
    }
    if name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        Ok(())
    } else {
        Err(ToolNameError::BadChar)
    }
}

/// Registry order of `getTools()`: lexicographic by UTF-16 code units, which
/// for the ASCII-only names the registry admits is plain byte order.
pub fn compare_tool_names(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_end_matches('.');
    h == "localhost"
        || h.ends_with(".localhost")
        || h == "127.0.0.1"
        || h == "[::1]"
        || h.starts_with("127.")
            && h.split('.').count() == 4
            && h.split('.').all(|p| p.parse::<u8>().is_ok())
}

/// Parse an origin string handed to `exposedTo` / `fromOrigins`.
///
/// Returns the serialized origin when the input is a URL with a tuple origin
/// that is potentially trustworthy (https, or http on a loopback host), and
/// `None` for anything else: opaque origins, `*`, bare paths, `about:` URLs,
/// insecure schemes, unparsable hosts.
pub fn normalize_secure_origin(input: &str) -> Option<String> {
    let url = url::Url::parse(input).ok()?;
    let secure = match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(is_loopback_host),
        _ => false,
    };
    if !secure || url.host_str().is_none() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["a", "A", "0", "valid-name", "valid_name", "valid.name"] {
            assert_eq!(validate_tool_name(ok), Ok(()), "{ok}");
        }
        assert_eq!(validate_tool_name(&"a".repeat(128)), Ok(()));
        assert_eq!(validate_tool_name(""), Err(ToolNameError::Empty));
        assert_eq!(
            validate_tool_name(&"a".repeat(129)),
            Err(ToolNameError::TooLong)
        );
        for bad in ["a b", "a@", "a/", "a:", "\u{e9}", "a\\", "a~"] {
            assert_eq!(
                validate_tool_name(bad),
                Err(ToolNameError::BadChar),
                "{bad}"
            );
        }
    }

    #[test]
    fn ordering() {
        let mut v = vec!["c", "a", "B", "b"];
        v.sort_by(|a, b| compare_tool_names(a, b));
        assert_eq!(v, ["B", "a", "b", "c"]);
    }

    #[test]
    fn origins() {
        assert_eq!(
            normalize_secure_origin("https://example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            normalize_secure_origin("http://localhost:3000/x?y").as_deref(),
            Some("http://localhost:3000")
        );
        for bad in [
            "/",
            "*",
            "https://example:bogus",
            "https://\u{fffd}.com",
            "http://example.com",
            "ftp://example.com",
            "about:blank",
            "about:srcdoc",
            "about:blank#invalidOrigin",
            "",
        ] {
            assert_eq!(normalize_secure_origin(bad), None, "{bad}");
        }
    }
}
