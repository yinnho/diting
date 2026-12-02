//! Single-source-of-truth browser locale / `Accept-Language` resolution.
//!
//! Priority:
//! 1. Explicit `DITING_ACCEPT_LANGUAGE` env var (pinned — overrides all routes).
//! 2. Standard POSIX locale environment (`LC_ALL`, `LC_MESSAGES`, `LANG`),
//!    normalized from e.g. `en_US.UTF-8` -> `en-US,en;q=0.9` or
//!    `zh_CN.UTF-8` -> `zh-CN,zh;q=0.9` (ignoring `C` / `POSIX`).
//! 3. Neutral international fallback `en-US,en;q=0.9`.

pub const FALLBACK_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// Resolve the default `Accept-Language` header value for HTTP transports and
/// JS `navigator.language(s)`.
pub fn default_accept_language() -> String {
    if let Ok(pinned) = std::env::var("DITING_ACCEPT_LANGUAGE") {
        let trimmed = pinned.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(raw) = std::env::var(key) {
            if let Some(header) = accept_language_from_posix_locale(&raw) {
                return header;
            }
        }
    }
    FALLBACK_ACCEPT_LANGUAGE.to_string()
}

/// Convert a POSIX locale tag like `en_US.UTF-8`, `zh_CN.UTF-8`, `ja_JP`,
/// or `fr-CA` into an `Accept-Language` header value (`en-US,en;q=0.9`).
/// Returns `None` for empty, `C`, or `POSIX` locales.
pub fn accept_language_from_posix_locale(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip encoding (.UTF-8) and modifier (@euro).
    let base = trimmed.split(['.', '@']).next().unwrap_or("").trim();
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        return None;
    }
    let bcp47 = base.replace('_', "-");
    let mut parts = bcp47.split('-');
    let lang = parts.next()?.to_ascii_lowercase();
    if !lang.chars().all(|c| c.is_ascii_alphabetic()) || !(2..=3).contains(&lang.len()) {
        return None;
    }
    if let Some(region) = parts.next() {
        if region.chars().all(|c| c.is_ascii_alphanumeric()) && (2..=4).contains(&region.len()) {
            let region_fmt = if region.len() == 2 {
                region.to_ascii_uppercase()
            } else {
                // Script subtag like Hans/Hant -> Title case.
                let mut chs = region.chars();
                match chs.next() {
                    Some(first) => {
                        format!(
                            "{}{}",
                            first.to_ascii_uppercase(),
                            chs.as_str().to_ascii_lowercase()
                        )
                    }
                    None => String::new(),
                }
            };
            return Some(format!("{lang}-{region_fmt},{lang};q=0.9"));
        }
    }
    Some(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_posix_locales_into_bcp47_accept_language() {
        assert_eq!(
            accept_language_from_posix_locale("en_US.UTF-8").as_deref(),
            Some("en-US,en;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("zh_CN.UTF-8").as_deref(),
            Some("zh-CN,zh;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("ja_JP").as_deref(),
            Some("ja-JP,ja;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("fr").as_deref(),
            Some("fr")
        );
        assert_eq!(accept_language_from_posix_locale("C.UTF-8"), None);
        assert_eq!(accept_language_from_posix_locale("POSIX"), None);
        assert_eq!(accept_language_from_posix_locale(""), None);
    }
}
