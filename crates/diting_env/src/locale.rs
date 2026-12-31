//! Single-source-of-truth browser locale / `Accept-Language` resolution.
//!
//! Priority:
//! 1. Explicit `DITING_ACCEPT_LANGUAGE` env var (pinned — overrides all routes).
//! 2. Standard POSIX locale environment (`LC_ALL`, `LC_MESSAGES`, `LANG`),
//!    normalized from e.g. `en_US.UTF-8` -> `en-US,en;q=0.9` or
//!    `zh_CN.UTF-8` -> `zh-CN,zh;q=0.9` (ignoring `C` / `POSIX`).
//! 3. Neutral international fallback `en-US,en;q=0.9`.

pub const FALLBACK_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

fn has_explicit_locale_env_live() -> bool {
    if let Ok(pinned) = std::env::var("DITING_ACCEPT_LANGUAGE")
        && !pinned.trim().is_empty()
    {
        return true;
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(raw) = std::env::var(key)
            && accept_language_from_posix_locale(&raw).is_some()
        {
            return true;
        }
    }
    false
}

/// True when the process environment explicitly specifies a non-C/POSIX locale
/// via `DITING_ACCEPT_LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, or `LANG`.
pub fn has_explicit_locale_env() -> bool {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *CACHE.get_or_init(has_explicit_locale_env_live)
    }
    #[cfg(any(test, debug_assertions))]
    {
        has_explicit_locale_env_live()
    }
}

/// Read an explicit IANA timezone from the `TZ` environment variable (stripping
/// a leading POSIX `:` prefix), returning `None` if unset, empty, or malformed.
pub fn default_timezone_from_env() -> Option<String> {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        static CACHE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        CACHE
            .get_or_init(|| {
                let raw = std::env::var("TZ").ok()?;
                normalize_timezone_id(&raw)
            })
            .clone()
    }
    #[cfg(any(test, debug_assertions))]
    {
        let raw = std::env::var("TZ").ok()?;
        normalize_timezone_id(&raw)
    }
}

/// Validate and normalize an IANA timezone identifier (e.g. `Asia/Shanghai`,
/// `:Asia/Shanghai`, `Etc/GMT-8`), rejecting leading/trailing slashes, empty
/// path segments, control characters, or oversized values.
pub fn normalize_timezone_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches(':').trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("//")
    {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '/'))
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Normalize a user-supplied locale override (`"zh-CN"`, `"zh_CN.UTF-8"`, or a
/// full `Accept-Language` list like `"zh-CN,zh;q=0.9"`) into
/// `(primary_bcp47_tag, accept_language_header)`.
pub fn normalize_locale_override(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.contains(['\r', '\n', '\0']) {
        return None;
    }
    if trimmed.contains(',') {
        let first = trimmed.split(',').next()?.split(';').next()?.trim();
        let primary = accept_language_from_posix_locale(first)
            .and_then(|hdr| hdr.split(',').next().map(str::to_string))?;
        return Some((primary, trimmed.to_string()));
    }
    let header = accept_language_from_posix_locale(trimmed)?;
    let primary = header.split(',').next()?.to_string();
    Some((primary, header))
}

/// Infer a consistent IANA timezone from explicit geographic coordinates so
/// sessions supplying `geolocation` without an explicit `timezone` do not
/// silently fall back to `America/New_York` (13h off for East Asia).
pub fn infer_timezone_from_geo(lat: f64, lon: f64) -> &'static str {
    if !lat.is_finite() || !lon.is_finite() {
        return "UTC";
    }
    // East / Southeast Asia
    if (21.8..=25.4).contains(&lat) && (119.3..=122.1).contains(&lon) {
        return "Asia/Taipei";
    }
    if (22.1..=22.6).contains(&lat) && (113.5..=114.5).contains(&lon) {
        return "Asia/Hong_Kong";
    }
    if (33.0..=39.0).contains(&lat) && (124.5..=131.0).contains(&lon) {
        return "Asia/Seoul";
    }
    if ((24.0..=46.0).contains(&lat) && (129.5..=146.0).contains(&lon))
        || ((24.0..=28.5).contains(&lat) && (122.9..=132.0).contains(&lon))
    {
        return "Asia/Tokyo";
    }
    if (18.0..=53.6).contains(&lat) && (73.5..=135.1).contains(&lon) {
        return "Asia/Shanghai";
    }
    if (1.1..=1.5).contains(&lat) && (103.5..=104.2).contains(&lon) {
        return "Asia/Singapore";
    }
    // UK & Western / Central Europe
    if (49.8..=61.0).contains(&lat) && (-8.5..=2.0).contains(&lon) {
        return "Europe/London";
    }
    if (41.3..=51.2).contains(&lat) && (-5.2..=8.2).contains(&lon) {
        return "Europe/Paris";
    }
    if (36.0..=55.5).contains(&lat) && (5.5..=24.0).contains(&lon) {
        return "Europe/Berlin";
    }
    // Continental United States
    if (24.5..=49.5).contains(&lat) && (-125.0..=-66.5).contains(&lon) {
        if lon < -114.5 {
            return "America/Los_Angeles";
        }
        if lon < -102.0 {
            return "America/Denver";
        }
        if lon < -86.0 {
            return "America/Chicago";
        }
        return "America/New_York";
    }
    // Eastern Australia
    if (-39.0..=-26.0).contains(&lat) && (140.0..=154.0).contains(&lon) {
        return "Australia/Sydney";
    }
    // Longitude-band fallback using POSIX/IANA Etc/GMT (inverted sign: UTC+8 = Etc/GMT-8).
    let offset_h = (lon / 15.0).round().clamp(-12.0, 14.0) as i32;
    match offset_h {
        -12 => "Etc/GMT+12",
        -11 => "Etc/GMT+11",
        -10 => "Etc/GMT+10",
        -9 => "Etc/GMT+9",
        -8 => "Etc/GMT+8",
        -7 => "Etc/GMT+7",
        -6 => "Etc/GMT+6",
        -5 => "Etc/GMT+5",
        -4 => "Etc/GMT+4",
        -3 => "Etc/GMT+3",
        -2 => "Etc/GMT+2",
        -1 => "Etc/GMT+1",
        0 => "Etc/GMT",
        1 => "Etc/GMT-1",
        2 => "Etc/GMT-2",
        3 => "Etc/GMT-3",
        4 => "Etc/GMT-4",
        5 => "Etc/GMT-5",
        6 => "Etc/GMT-6",
        7 => "Etc/GMT-7",
        8 => "Etc/GMT-8",
        9 => "Etc/GMT-9",
        10 => "Etc/GMT-10",
        11 => "Etc/GMT-11",
        12 => "Etc/GMT-12",
        13 => "Etc/GMT-13",
        _ => "Etc/GMT-14",
    }
}

fn default_accept_language_live() -> String {
    if let Ok(pinned) = std::env::var("DITING_ACCEPT_LANGUAGE") {
        let trimmed = pinned.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(raw) = std::env::var(key)
            && let Some(header) = accept_language_from_posix_locale(&raw)
        {
            return header;
        }
    }
    FALLBACK_ACCEPT_LANGUAGE.to_string()
}

/// Resolve the default `Accept-Language` header value for HTTP transports and
/// JS `navigator.language(s)`.
pub fn default_accept_language() -> String {
    #[cfg(all(not(test), not(debug_assertions)))]
    {
        static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        CACHE.get_or_init(default_accept_language_live).clone()
    }
    #[cfg(any(test, debug_assertions))]
    {
        default_accept_language_live()
    }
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
    if let Some(sub2) = parts.next()
        && sub2.chars().all(|c| c.is_ascii_alphanumeric())
        && (2..=4).contains(&sub2.len())
    {
        let sub2_is_script = sub2.len() == 4 && sub2.chars().all(|c| c.is_ascii_alphabetic());
        let sub2_fmt = if sub2.len() == 2 || sub2.chars().all(|c| c.is_ascii_digit()) {
            sub2.to_ascii_uppercase()
        } else {
            // Script subtag like Hans/Hant/Latn -> Title case.
            let mut chs = sub2.chars();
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
        if sub2_is_script
            && let Some(sub3) = parts.next()
            && ((sub3.len() == 2 && sub3.chars().all(|c| c.is_ascii_alphabetic()))
                || (sub3.len() == 3 && sub3.chars().all(|c| c.is_ascii_digit())))
        {
            let region_fmt = sub3.to_ascii_uppercase();
            return Some(format!("{lang}-{sub2_fmt}-{region_fmt},{lang};q=0.9"));
        }
        return Some(format!("{lang}-{sub2_fmt},{lang};q=0.9"));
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

    #[test]
    fn normalizes_locale_and_timezone_overrides() {
        assert_eq!(
            normalize_locale_override("zh-CN"),
            Some(("zh-CN".to_string(), "zh-CN,zh;q=0.9".to_string()))
        );
        assert_eq!(
            normalize_locale_override("zh_CN.UTF-8"),
            Some(("zh-CN".to_string(), "zh-CN,zh;q=0.9".to_string()))
        );
        assert_eq!(
            normalize_locale_override("zh-CN,zh;q=0.9,en;q=0.8"),
            Some(("zh-CN".to_string(), "zh-CN,zh;q=0.9,en;q=0.8".to_string()))
        );
        assert_eq!(normalize_locale_override("C.UTF-8"), None);
        assert_eq!(normalize_locale_override("zh-CN\r\nX-Bad: 1"), None);

        assert_eq!(
            normalize_timezone_id(":Asia/Shanghai").as_deref(),
            Some("Asia/Shanghai")
        );
        assert_eq!(
            normalize_timezone_id("Etc/GMT-8").as_deref(),
            Some("Etc/GMT-8")
        );
        assert_eq!(normalize_timezone_id("Asia/Shanghai;evil"), None);
        assert_eq!(normalize_timezone_id(""), None);
    }

    #[test]
    fn preserves_three_subtag_bcp47_locales_and_rejects_leading_slash_timezones() {
        assert_eq!(
            accept_language_from_posix_locale("zh-Hans-CN").as_deref(),
            Some("zh-Hans-CN,zh;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("zh_hans_cn.UTF-8").as_deref(),
            Some("zh-Hans-CN,zh;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("zh-Hant-TW").as_deref(),
            Some("zh-Hant-TW,zh;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("sr-Latn-RS").as_deref(),
            Some("sr-Latn-RS,sr;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("zh-Hans").as_deref(),
            Some("zh-Hans,zh;q=0.9")
        );
        assert_eq!(
            accept_language_from_posix_locale("es-419").as_deref(),
            Some("es-419,es;q=0.9")
        );
        assert_eq!(
            normalize_locale_override("zh-Hans-CN"),
            Some(("zh-Hans-CN".to_string(), "zh-Hans-CN,zh;q=0.9".to_string()))
        );
        assert_eq!(
            normalize_locale_override("zh-Hant-TW"),
            Some(("zh-Hant-TW".to_string(), "zh-Hant-TW,zh;q=0.9".to_string()))
        );
        assert_eq!(
            normalize_locale_override("en-US"),
            Some(("en-US".to_string(), "en-US,en;q=0.9".to_string()))
        );
        assert_eq!(
            normalize_locale_override("zh-Hans-CN,zh;q=0.9,en;q=0.8"),
            Some((
                "zh-Hans-CN".to_string(),
                "zh-Hans-CN,zh;q=0.9,en;q=0.8".to_string()
            ))
        );

        assert_eq!(normalize_timezone_id("/etc/passwd"), None);
        assert_eq!(normalize_timezone_id("/UTC"), None);
        assert_eq!(normalize_timezone_id(":/etc/passwd"), None);
        assert_eq!(normalize_timezone_id("Asia/"), None);
        assert_eq!(normalize_timezone_id("Asia//Shanghai"), None);
        assert_eq!(
            normalize_timezone_id("America/Argentina/Buenos_Aires").as_deref(),
            Some("America/Argentina/Buenos_Aires")
        );

        // Verify env-backed timezone lookup under the crate-wide ENV_LOCK.
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct TzRestore(Option<std::ffi::OsString>);
        impl Drop for TzRestore {
            fn drop(&mut self) {
                match &self.0 {
                    // SAFETY: serialized under `crate::ENV_LOCK`.
                    Some(v) => unsafe { std::env::set_var("TZ", v) },
                    None => unsafe { std::env::remove_var("TZ") },
                }
            }
        }
        let _restore = TzRestore(std::env::var_os("TZ"));
        // SAFETY: serialized under `crate::ENV_LOCK`.
        unsafe { std::env::set_var("TZ", "/etc/passwd") };
        assert_eq!(default_timezone_from_env(), None);
        // SAFETY: serialized under `crate::ENV_LOCK`.
        unsafe { std::env::set_var("TZ", ":Asia/Shanghai") };
        assert_eq!(
            default_timezone_from_env().as_deref(),
            Some("Asia/Shanghai")
        );
    }

    #[test]
    fn infers_consistent_timezone_from_geolocation() {
        assert_eq!(infer_timezone_from_geo(32.0603, 118.7969), "Asia/Shanghai"); // Nanjing
        assert_eq!(infer_timezone_from_geo(31.2304, 121.4737), "Asia/Shanghai"); // Shanghai
        assert_eq!(infer_timezone_from_geo(22.3193, 114.1694), "Asia/Hong_Kong"); // Hong Kong
        assert_eq!(infer_timezone_from_geo(25.0330, 121.5654), "Asia/Taipei"); // Taipei
        assert_eq!(infer_timezone_from_geo(35.6762, 139.6503), "Asia/Tokyo"); // Tokyo
        assert_eq!(infer_timezone_from_geo(37.5665, 126.9780), "Asia/Seoul"); // Seoul
        assert_eq!(infer_timezone_from_geo(1.3521, 103.8198), "Asia/Singapore"); // Singapore
        assert_eq!(infer_timezone_from_geo(51.5074, -0.1278), "Europe/London"); // London
        assert_eq!(infer_timezone_from_geo(48.8566, 2.3522), "Europe/Paris"); // Paris
        assert_eq!(infer_timezone_from_geo(52.5200, 13.4050), "Europe/Berlin"); // Berlin
        assert_eq!(
            infer_timezone_from_geo(37.7749, -122.4194),
            "America/Los_Angeles"
        );
        assert_eq!(
            infer_timezone_from_geo(40.7128, -74.0060),
            "America/New_York"
        );
    }
}
