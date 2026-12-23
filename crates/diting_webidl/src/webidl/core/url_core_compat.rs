//! WHATWG URL spec compliance extensions over `url 2.5.9`:
//! - WHATWG URL §3.3 pure-ASCII domain fast-path (`beStrict=false`) for `xn--` labels
//! - WHATWG URL §4.3 `file:` state machine & `file:` pathname setter
//! - WHATWG URL §4.3 non-special URL opaque trailing-space encoding, `/.` path
//!   disambiguation, empty-host path clearing, and backslash/dot-segment resolution
//! - WHATWG URL §4.3 special relative `///...` authority handling

use super::url_core::{url_components_from_url, UrlComponents};

pub(crate) fn is_special_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn is_forbidden_domain_cp(b: u8) -> bool {
    b <= 0x20
        || b == 0x7F
        || matches!(
            b,
            b'%' | b'#'
                | b'/'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'^'
                | b'|'
        )
}

fn percent_decode_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// WHATWG URL §3.5 `ends in a number checker`.
fn ends_in_a_number(ascii_host: &str) -> bool {
    let mut parts: Vec<&str> = ascii_host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let Some(&last) = parts.last() else {
        return false;
    };
    if last.is_empty() {
        return false;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X")) {
        return hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

/// Validate a special-scheme domain under WHATWG URL §3.3 pure-ASCII fast-path
/// (`beStrict=false`): returns `Some(lowercased_host)` ONLY when percent-decoded
/// host is pure ASCII, contains no forbidden domain code points, does not end in
/// an IPv4 number, and contains at least one `xn--` label (which `idna 1.1.0`
/// rejects despite WHATWG URL §3.3 allowing pure-ASCII `xn--` when `beStrict=false`).
pub(crate) fn whatwg_ascii_xn_domain(raw_host: &str) -> Option<String> {
    if raw_host.is_empty() || raw_host.starts_with('[') {
        return None;
    }
    let decoded = percent_decode_bytes(raw_host);
    if !decoded.iter().all(|&b| b < 0x80) {
        return None;
    }
    if decoded.iter().any(|&b| is_forbidden_domain_cp(b)) {
        return None;
    }
    let lower: String = decoded
        .iter()
        .map(|&b| (b as char).to_ascii_lowercase())
        .collect();
    if ends_in_a_number(&lower) {
        return None;
    }
    let has_xn = lower.split('.').any(|lbl| lbl.starts_with("xn--"));
    if !has_xn {
        return None;
    }
    Some(lower)
}

fn find_scheme_prefix(s: &str) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'+' | b'-' | b'.'))
    {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b':' {
        Some((&s[..i], i))
    } else {
        None
    }
}

fn clean_url_input(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| c <= '\u{0020}');
    if trimmed.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        trimmed
            .chars()
            .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
            .collect()
    } else {
        trimmed.to_string()
    }
}

/// Swap the pure-ASCII `xn--` host span in `cleaned` with a collision-free valid
/// placeholder host, parse with `url::Url`, and splice the exact lowercased ASCII
/// host back into [`UrlComponents`].
pub(crate) fn try_parse_ascii_xn_fallback(raw_href: &str, raw_base: &str) -> Option<UrlComponents> {
    let cleaned = clean_url_input(raw_href);
    let (scheme_raw, colon_pos) = match find_scheme_prefix(&cleaned) {
        Some(pair) => pair,
        None => {
            if !raw_base.is_empty()
                && (cleaned.starts_with("//")
                    || cleaned.starts_with("\\\\")
                    || cleaned.starts_with("/\\")
                    || cleaned.starts_with("\\/"))
            {
                let b = url::Url::parse(raw_base).ok()?;
                if is_special_scheme(b.scheme()) {
                    let rebuilt = format!("{}:{}", b.scheme(), cleaned);
                    return try_parse_ascii_xn_fallback(&rebuilt, "");
                }
            }
            return None;
        }
    };
    let scheme_lower = scheme_raw.to_ascii_lowercase();
    if !is_special_scheme(&scheme_lower) || scheme_lower == "file" {
        return None;
    }
    let after_colon = &cleaned[colon_pos + 1..];
    let rest = after_colon.trim_start_matches(['/', '\\']);
    let auth_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let hostport_off = authority.rfind('@').map(|i| i + 1).unwrap_or(0);
    let hostport = &authority[hostport_off..];
    let host_end = hostport.find(':').unwrap_or(hostport.len());
    let raw_host = &hostport[..host_end];
    let lower_host = whatwg_ascii_xn_domain(raw_host)?;

    let placeholder = "diting-xn-host.invalid";
    let mut synthetic = String::with_capacity(cleaned.len() + placeholder.len());
    synthetic.push_str(&scheme_lower);
    synthetic.push_str("://");
    synthetic.push_str(&authority[..hostport_off]);
    synthetic.push_str(placeholder);
    synthetic.push_str(&hostport[host_end..]);
    synthetic.push_str(&rest[auth_end..]);

    let parsed = url::Url::parse(&synthetic).ok()?;
    let mut comps = url_components_from_url(&parsed);
    comps.hostname = lower_host.clone();
    comps.host = if comps.port.is_empty() {
        lower_host.clone()
    } else {
        format!("{lower_host}:{}", comps.port)
    };
    comps.href = comps.href.replacen(placeholder, &lower_host, 1);
    comps.origin = comps.origin.replacen(placeholder, &lower_host, 1);
    Some(comps)
}

/// Apply `host` or `hostname` setter when value is a pure-ASCII `xn--` domain.
pub(crate) fn try_set_ascii_xn_host(
    u: &url::Url,
    value: &str,
    include_port: bool,
) -> Option<UrlComponents> {
    if !is_special_scheme(u.scheme()) || u.scheme() == "file" {
        return None;
    }
    let cut = value.split(['/', '\\', '?', '#']).next().unwrap_or(value);
    let (raw_host, port_part) = if include_port {
        match cut.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (cut, None),
        }
    } else {
        if cut.contains(':') {
            return None;
        }
        (cut, None)
    };
    let lower_host = whatwg_ascii_xn_domain(raw_host)?;
    let placeholder = "diting-xn-host.invalid";
    let mut cloned = u.clone();
    if include_port {
        let synth = match port_part {
            Some(p) => format!("{placeholder}:{p}"),
            None => placeholder.to_string(),
        };
        if url::quirks::set_host(&mut cloned, &synth).is_err() {
            return None;
        }
    } else if url::quirks::set_hostname(&mut cloned, placeholder).is_err() {
        return None;
    }
    let mut comps = url_components_from_url(&cloned);
    comps.hostname = lower_host.clone();
    comps.host = if comps.port.is_empty() {
        lower_host.clone()
    } else {
        format!("{lower_host}:{}", comps.port)
    };
    comps.href = comps.href.replacen(placeholder, &lower_host, 1);
    comps.origin = comps.origin.replacen(placeholder, &lower_host, 1);
    Some(comps)
}

/// WHATWG URL §4.3 opaque path state: encode the single trailing ASCII space
/// before `?`, `#`, or EOF as `%20`.
pub(crate) fn fix_opaque_trailing_space(u: &mut url::Url) {
    if !u.cannot_be_a_base() || !u.path().ends_with(' ') {
        return;
    }
    let prefix = &u.path()[..u.path().len() - 1];
    let query = u.query().map(|q| format!("?{q}")).unwrap_or_default();
    let frag = u.fragment().map(|f| format!("#{f}")).unwrap_or_default();
    let rebuilt = format!("{}:{prefix}%20{query}{frag}", u.scheme());
    if let Ok(nu) = url::Url::parse(&rebuilt) {
        *u = nu;
    }
}

/// WHATWG URL §4.3 `special relative or authority state`: `///...` against a
/// special non-`file` base strips leading `/` and `\` and parses authority.
pub(crate) fn try_parse_special_triple_slash(
    raw_href: &str,
    raw_base: &str,
) -> Option<UrlComponents> {
    if raw_base.is_empty() {
        return None;
    }
    let cleaned = clean_url_input(raw_href);
    let b0 = cleaned.as_bytes().first().copied()?;
    let b1 = cleaned.as_bytes().get(1).copied()?;
    let b2 = cleaned.as_bytes().get(2).copied()?;
    if !matches!(b0, b'/' | b'\\') || !matches!(b1, b'/' | b'\\') || !matches!(b2, b'/' | b'\\') {
        return None;
    }
    let base = url::Url::parse(raw_base).ok()?;
    if !is_special_scheme(base.scheme()) || base.scheme() == "file" {
        return None;
    }
    let trimmed = cleaned.trim_start_matches(['/', '\\']);
    let rebuilt = format!("{}://{trimmed}", base.scheme());
    if let Ok(u) = url::Url::parse(&rebuilt) {
        return Some(url_components_from_url(&u));
    }
    try_parse_ascii_xn_fallback(&rebuilt, "")
}

/// Percent-encode a single non-special path segment (C0 controls, space, `"`,
/// `#`, `<`, `>`, `?`, `` ` ``, `{`, `}`, `>= 0x7F`).
fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.as_bytes() {
        let c = *b;
        if c <= 0x20
            || c >= 0x7F
            || matches!(
                c,
                b'"' | b'#' | b'<' | b'>' | b'?' | b'^' | b'`' | b'{' | b'}'
            )
        {
            out.push_str(&format!("%{:02X}", c));
        } else {
            out.push(c as char);
        }
    }
    out
}

fn is_single_dot_seg(s: &str) -> bool {
    s == "." || s.eq_ignore_ascii_case("%2e")
}

fn is_double_dot_seg(s: &str) -> bool {
    s == ".."
        || s.eq_ignore_ascii_case(".%2e")
        || s.eq_ignore_ascii_case("%2e.")
        || s.eq_ignore_ascii_case("%2e%2e")
}

fn normalize_non_special_segments(raw_path: &str, init_segs: Vec<String>) -> Vec<String> {
    let mut segs = init_segs;
    let parts: Vec<&str> = raw_path.split('/').collect();
    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if is_double_dot_seg(part) {
            segs.pop();
            if is_last {
                segs.push(String::new());
            }
        } else if is_single_dot_seg(part) {
            if is_last {
                segs.push(String::new());
            }
        } else {
            segs.push(encode_path_segment(part));
        }
    }
    segs
}

fn serialize_non_special_path(has_host: bool, segs: &[String]) -> (String, String) {
    if segs.is_empty() {
        return (String::new(), String::new());
    }
    let mut pathname = String::new();
    for seg in segs {
        pathname.push('/');
        pathname.push_str(seg);
    }
    let href_path = if !has_host && segs.len() > 1 && segs[0].is_empty() {
        format!("/.{pathname}")
    } else {
        pathname.clone()
    };
    (href_path, pathname)
}

#[allow(clippy::too_many_arguments)] // WHATWG URL manual component serializer taking raw parsed URL parts
fn build_components_manual_split(
    scheme: &str,
    username: &str,
    password: &str,
    host_opt: Option<&str>,
    port: Option<u16>,
    href_path: &str,
    pathname: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> UrlComponents {
    let mut href = format!("{scheme}:");
    if let Some(h) = host_opt {
        href.push_str("//");
        if !username.is_empty() || !password.is_empty() {
            href.push_str(username);
            if !password.is_empty() {
                href.push(':');
                href.push_str(password);
            }
            href.push('@');
        }
        href.push_str(h);
        if let Some(p) = port {
            href.push(':');
            href.push_str(&p.to_string());
        }
    }
    href.push_str(href_path);
    if let Some(q) = query {
        href.push('?');
        href.push_str(q);
    }
    if let Some(f) = fragment {
        href.push('#');
        href.push_str(f);
    }
    let port_s = port.map(|p| p.to_string()).unwrap_or_default();
    let hostname = host_opt.unwrap_or("").to_string();
    let host = if hostname.is_empty() {
        String::new()
    } else if port_s.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port_s}")
    };
    let search = match query {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match fragment {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    UrlComponents {
        href,
        protocol: format!("{scheme}:"),
        username: username.to_string(),
        password: password.to_string(),
        host,
        hostname,
        port: port_s,
        pathname: pathname.to_string(),
        search,
        hash,
        origin: "null".to_string(),
    }
}

#[allow(clippy::too_many_arguments)] // WHATWG URL manual builder forwarding parsed URL components directly
fn build_components_manual(
    scheme: &str,
    username: &str,
    password: &str,
    host_opt: Option<&str>,
    port: Option<u16>,
    pathname: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> UrlComponents {
    build_components_manual_split(
        scheme, username, password, host_opt, port, pathname, pathname, query, fragment,
    )
}

/// Handle non-special relative URLs where `url 2.5.9` diverges:
/// - backslashes (`\a`, `\/a`, `\\a`) against a non-special base (backslashes are
///   literal path characters, NOT path separators!)
/// - `..` popping a Windows-drive-like segment (`abc://x/y/z/C:/` + `..` → `abc://x/y/z/`)
pub(crate) fn try_parse_non_special_relative(
    raw_href: &str,
    raw_base: &str,
) -> Option<UrlComponents> {
    if raw_base.is_empty() {
        return None;
    }
    let cleaned = clean_url_input(raw_href);
    if find_scheme_prefix(&cleaned).is_some()
        || cleaned.starts_with("//")
        || cleaned.starts_with('?')
        || cleaned.starts_with('#')
    {
        return None;
    }
    let base = url::Url::parse(raw_base).ok()?;
    if is_special_scheme(base.scheme()) || base.cannot_be_a_base() {
        return None;
    }
    let has_bs = cleaned.contains('\\');
    let has_drive_dotdot = cleaned.contains("..")
        && base.path().split('/').any(|seg| {
            seg.len() == 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':'
        });
    if !has_bs && !has_drive_dotdot {
        return None;
    }
    let (before_frag, frag) = match cleaned.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (cleaned.as_str(), None),
    };
    let (path_in, query) = match before_frag.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (before_frag, None),
    };
    let mut init_segs: Vec<String> = if path_in.starts_with('/') {
        Vec::new()
    } else {
        let mut s: Vec<String> = base
            .path()
            .strip_prefix('/')
            .unwrap_or(base.path())
            .split('/')
            .map(str::to_string)
            .collect();
        s.pop();
        s
    };
    let effective_in = path_in.strip_prefix('/').unwrap_or(path_in);
    let segs = normalize_non_special_segments(effective_in, std::mem::take(&mut init_segs));
    let (href_path, pathname) = serialize_non_special_path(base.host().is_some(), &segs);
    Some(build_components_manual_split(
        base.scheme(),
        base.username(),
        base.password().unwrap_or(""),
        base.host_str(),
        base.port(),
        &href_path,
        &pathname,
        query,
        frag,
    ))
}

/// Non-special `pathname` setter per WHATWG URL §6.1 / §4.5:
/// - `<foo:///some/path>.pathname = ''` → `foo://`
/// - `<non-spec:/>.pathname = '/.//p' | '/..//p' | '//p'` → href `non-spec:/.//p`, pathname `//p`
/// - `<non-spec:/.//>.pathname = 'p'` → `non-spec:/p`
pub(crate) fn try_set_non_special_pathname(
    href: &str,
    u: &url::Url,
    clean_val: &str,
) -> Option<UrlComponents> {
    if is_special_scheme(u.scheme()) || u.cannot_be_a_base() {
        return None;
    }
    let after_scheme = href.get(u.scheme().len() + 1..).unwrap_or("");
    let has_authority = u.host().is_some() || after_scheme.starts_with("//");
    let host_opt = if has_authority {
        Some(u.host_str().unwrap_or(""))
    } else {
        None
    };
    if clean_val.is_empty() {
        if has_authority {
            return Some(build_components_manual(
                u.scheme(),
                u.username(),
                u.password().unwrap_or(""),
                host_opt,
                u.port(),
                "",
                u.query(),
                u.fragment(),
            ));
        }
        return None;
    }
    let trimmed = clean_val.strip_prefix('/').unwrap_or(clean_val);
    let segs = normalize_non_special_segments(trimmed, Vec::new());
    let (href_path, pathname) = serialize_non_special_path(has_authority, &segs);
    Some(build_components_manual_split(
        u.scheme(),
        u.username(),
        u.password().unwrap_or(""),
        host_opt,
        u.port(),
        &href_path,
        &pathname,
        u.query(),
        u.fragment(),
    ))
}

/// Non-special `host` / `hostname` setter when transitioning from `host == None`
/// with a `/.//` serialized path prefix (`<non-spec:/.//p>.hostname = 'h'` → `non-spec://h//p`).
pub(crate) fn try_set_non_special_host_drop_dot(
    href: &str,
    u: &url::Url,
    clean_val: &str,
    include_port: bool,
) -> Option<UrlComponents> {
    if is_special_scheme(u.scheme()) || u.cannot_be_a_base() || u.host().is_some() {
        return None;
    }
    let after_scheme = href.get(u.scheme().len() + 1..)?;
    let rest_after_dot = after_scheme.strip_prefix("/.")?;
    if !rest_after_dot.starts_with("//") {
        return None;
    }
    let stripped_path = rest_after_dot
        .split(['?', '#'])
        .next()
        .unwrap_or(rest_after_dot);
    if clean_val.is_empty() {
        return Some(build_components_manual(
            u.scheme(),
            u.username(),
            u.password().unwrap_or(""),
            Some(""),
            None,
            stripped_path,
            u.query(),
            u.fragment(),
        ));
    }
    // Parse host (and optional port) via a temporary non-special URL with authority.
    let mut temp = url::Url::parse(&format!("{}://placeholder{stripped_path}", u.scheme())).ok()?;
    let res = if include_port {
        url::quirks::set_host(&mut temp, clean_val)
    } else {
        url::quirks::set_hostname(&mut temp, clean_val)
    };
    if res.is_err() {
        return Some(url_components_from_url(u));
    }
    Some(build_components_manual(
        u.scheme(),
        u.username(),
        u.password().unwrap_or(""),
        Some(temp.host_str().unwrap_or("")),
        temp.port(),
        stripped_path,
        u.query(),
        u.fragment(),
    ))
}

// ---------------------------------------------------------------------------
// WHATWG URL §4.3 `file:` state machine & `file:` pathname setter
// ---------------------------------------------------------------------------

fn is_win_drive_letter_pair(bytes: &[u8]) -> bool {
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && matches!(bytes[1], b':' | b'|')
}

fn is_norm_win_drive_letter(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn starts_with_win_drive_letter(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && matches!(b[1], b':' | b'|')
        && (b.len() == 2 || matches!(b[2], b'/' | b'\\' | b'?' | b'#'))
}

fn encode_file_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for &b in q.as_bytes() {
        if !(0x20..=0x7E).contains(&b) || matches!(b, b' ' | b'"' | b'#' | b'<' | b'>') {
            out.push_str(&format!("%{:02X}", b));
        } else {
            out.push(b as char);
        }
    }
    out
}

fn encode_file_fragment(f: &str) -> String {
    let mut out = String::with_capacity(f.len());
    for &b in f.as_bytes() {
        if !(0x20..=0x7E).contains(&b) || matches!(b, b' ' | b'"' | b'<' | b'>' | b'`') {
            out.push_str(&format!("%{:02X}", b));
        } else {
            out.push(b as char);
        }
    }
    out
}

fn push_file_path(segs: &mut Vec<String>, raw_path: &str) {
    let parts: Vec<&str> = raw_path.split(['/', '\\']).collect();
    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        if is_double_dot_seg(part) {
            if !(segs.len() == 1 && is_norm_win_drive_letter(&segs[0])) {
                segs.pop();
            }
            if is_last {
                segs.push(String::new());
            }
        } else if is_single_dot_seg(part) {
            if is_last {
                segs.push(String::new());
            }
        } else {
            let mut seg = if segs.is_empty() && is_win_drive_letter_pair(part.as_bytes()) {
                format!("{}:", part.as_bytes()[0] as char)
            } else {
                encode_path_segment(part)
            };
            if segs.is_empty() && is_win_drive_letter_pair(seg.as_bytes()) {
                seg = format!("{}:", seg.as_bytes()[0] as char);
            }
            segs.push(seg);
        }
    }
}

fn parse_file_host(raw_host: &str) -> Option<String> {
    if raw_host.is_empty() {
        return Some(String::new());
    }
    if let Some(xn) = whatwg_ascii_xn_domain(raw_host) {
        return Some(xn);
    }
    // Parse host via `http://<host>/` using `url::Url` for IPv4/IPv6/IDNA/validation.
    let probe = format!("http://{raw_host}/");
    let parsed = url::Url::parse(&probe).ok()?;
    if parsed.port().is_some() || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let h = parsed.host_str().unwrap_or("");
    if h.eq_ignore_ascii_case("localhost") {
        Some(String::new())
    } else {
        Some(h.to_string())
    }
}

fn serialize_file_url(
    host: &str,
    segs: &[String],
    query: Option<&str>,
    frag: Option<&str>,
) -> UrlComponents {
    let mut pathname = String::new();
    if segs.is_empty() {
        pathname.push('/');
    } else {
        for s in segs {
            pathname.push('/');
            pathname.push_str(s);
        }
    }
    let q_enc = query.map(encode_file_query);
    let f_enc = frag.map(encode_file_fragment);
    build_components_manual(
        "file",
        "",
        "",
        Some(host),
        None,
        &pathname,
        q_enc.as_deref(),
        f_enc.as_deref(),
    )
}

/// WHATWG URL §4.3 `file:` parser (handles all `file:` URLs and relative
/// resolutions against a `file:` base where `url 2.5.9` diverges).
pub(crate) fn try_parse_file_url(raw_href: &str, raw_base: &str) -> Option<UrlComponents> {
    let cleaned = clean_url_input(raw_href);
    let has_file_scheme =
        find_scheme_prefix(&cleaned).is_some_and(|(sc, _)| sc.eq_ignore_ascii_case("file"));
    let base_url = if !raw_base.is_empty() {
        url::Url::parse(raw_base).ok()
    } else {
        None
    };
    let base_is_file = base_url.as_ref().is_some_and(|b| b.scheme() == "file");
    if !has_file_scheme && (!base_is_file || find_scheme_prefix(&cleaned).is_some()) {
        return None;
    }
    // Check if this input triggers any of the `url 2.5.9` file: divergences; if
    // not, let `url::Url` handle standard cases identically (like invalid hosts).
    let (after_scheme, from_scheme) = if has_file_scheme {
        (&cleaned[5..], true)
    } else {
        (cleaned.as_str(), false)
    };
    let (before_frag, frag) = match after_scheme.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (after_scheme, None),
    };
    let (body, query) = match before_frag.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (before_frag, None),
    };

    let base_host = base_url
        .as_ref()
        .filter(|b| b.scheme() == "file")
        .and_then(|b| b.host_str())
        .unwrap_or("")
        .to_string();
    let base_segs: Vec<String> = base_url
        .as_ref()
        .filter(|b| b.scheme() == "file")
        .map(|b| {
            b.path()
                .strip_prefix('/')
                .unwrap_or(b.path())
                .split('/')
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let bytes = body.as_bytes();
    let is_slash = |b: u8| b == b'/' || b == b'\\';

    if from_scheme {
        // File state:
        if bytes.first().copied().is_some_and(is_slash) {
            // File slash state:
            let rest1 = &body[1..];
            if rest1.as_bytes().first().copied().is_some_and(is_slash) {
                // `file://...` -> file host state (exact WHATWG: do NOT skip extra slashes!)
                let rest2 = &rest1[1..];
                let host_end = rest2.find(['/', '\\']).unwrap_or(rest2.len());
                let raw_host = &rest2[..host_end];
                let after_host = &rest2[host_end..];
                if is_win_drive_letter_pair(raw_host.as_bytes()) {
                    let mut segs = Vec::new();
                    push_file_path(&mut segs, rest2);
                    return Some(serialize_file_url("", &segs, query, frag));
                }
                let host = parse_file_host(raw_host)?;
                let mut segs = Vec::new();
                if let Some(path_tail) = after_host.strip_prefix(['/', '\\']) {
                    push_file_path(&mut segs, path_tail);
                }
                return Some(serialize_file_url(&host, &segs, query, frag));
            }
            // `file:/...`
            let mut segs = Vec::new();
            let mut host = String::new();
            if base_is_file {
                host = base_host;
                if !starts_with_win_drive_letter(rest1) {
                    if let Some(first) = base_segs.first() {
                        if is_norm_win_drive_letter(first) {
                            segs.push(first.clone());
                        }
                    }
                }
            }
            push_file_path(&mut segs, rest1);
            return Some(serialize_file_url(&host, &segs, query, frag));
        }
        // `file:foo` (no leading slash)
        if body.is_empty() {
            if base_is_file {
                let q = query.or_else(|| base_url.as_ref().and_then(|b| b.query()));
                let effective_q = if query.is_some() {
                    query
                } else if frag.is_some() {
                    base_url.as_ref().and_then(|b| b.query())
                } else {
                    q
                };
                return Some(serialize_file_url(
                    &base_host,
                    &base_segs,
                    effective_q,
                    frag,
                ));
            }
            return Some(serialize_file_url("", &[], query, frag));
        }
        let mut segs = Vec::new();
        let mut host = String::new();
        if base_is_file && !starts_with_win_drive_letter(body) {
            host = base_host;
            segs = base_segs;
            segs.pop();
        } else if base_is_file {
            // WHATWG URL: `file:C:/` against `file://host/` preserves `host`!
            host = base_host;
        }
        push_file_path(&mut segs, body);
        return Some(serialize_file_url(&host, &segs, query, frag));
    }

    // Relative URL against `file:` base:
    if body.is_empty() {
        let effective_q = if query.is_some() {
            query
        } else {
            base_url.as_ref().and_then(|b| b.query())
        };
        return Some(serialize_file_url(
            &base_host,
            &base_segs,
            effective_q,
            frag,
        ));
    }
    if bytes.first().copied().is_some_and(is_slash) {
        let rest1 = &body[1..];
        if rest1.as_bytes().first().copied().is_some_and(is_slash) {
            // `//...` relative to file: base -> file host state
            let rest2 = &rest1[1..];
            let host_end = rest2.find(['/', '\\']).unwrap_or(rest2.len());
            let raw_host = &rest2[..host_end];
            let after_host = &rest2[host_end..];
            if is_win_drive_letter_pair(raw_host.as_bytes()) {
                let mut segs = Vec::new();
                push_file_path(&mut segs, rest2);
                return Some(serialize_file_url("", &segs, query, frag));
            }
            let host = parse_file_host(raw_host)?;
            let mut segs = Vec::new();
            if let Some(path_tail) = after_host.strip_prefix(['/', '\\']) {
                push_file_path(&mut segs, path_tail);
            }
            return Some(serialize_file_url(&host, &segs, query, frag));
        }
        // `/...` relative to file: base (preserves `base_host` AND leading drive letter if not overridden!)
        let mut segs = Vec::new();
        if !starts_with_win_drive_letter(rest1) {
            if let Some(first) = base_segs.first() {
                if is_norm_win_drive_letter(first) {
                    segs.push(first.clone());
                }
            }
        }
        push_file_path(&mut segs, rest1);
        return Some(serialize_file_url(&base_host, &segs, query, frag));
    }
    // Relative path without leading slash against `file:` base:
    let mut segs = if starts_with_win_drive_letter(body) {
        Vec::new()
    } else {
        let mut s = base_segs;
        s.pop();
        s
    };
    push_file_path(&mut segs, body);
    Some(serialize_file_url(&base_host, &segs, query, frag))
}

/// WHATWG URL §6.1 `file:` `pathname` setter (preserves empty segments produced
/// by `/` and `\` in `file:` paths, e.g. `<file://monkey/>.pathname = '\\'` → `file://monkey//`).
pub(crate) fn set_file_pathname(u: &url::Url, clean_val: &str) -> UrlComponents {
    let trimmed = clean_val.strip_prefix(['/', '\\']).unwrap_or(clean_val);
    let mut segs = Vec::new();
    push_file_path(&mut segs, trimmed);
    serialize_file_url(u.host_str().unwrap_or(""), &segs, u.query(), u.fragment())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::core::url_core::parse_url;

    #[test]
    fn whatwg_ascii_xn_domain_accepts_pure_ascii_and_rejects_non_ascii_or_forbidden() {
        assert_eq!(whatwg_ascii_xn_domain("xn--"), Some("xn--".to_string()));
        assert_eq!(whatwg_ascii_xn_domain("XN--A"), Some("xn--a".to_string()));
        assert_eq!(
            whatwg_ascii_xn_domain("xn--ab-j1t.example"),
            Some("xn--ab-j1t.example".to_string())
        );
        // Non-ASCII bytes must go through real UTS46/IDNA validation and fail.
        assert_eq!(whatwg_ascii_xn_domain("xn--a.%C3%9F"), None);
        // Forbidden domain code points (e.g. ':' or '#') must fail.
        assert_eq!(whatwg_ascii_xn_domain("xn--a%3Ab"), None);
        // IPv4-shaped trailing number must fail.
        assert_eq!(whatwg_ascii_xn_domain("xn--a.123"), None);
    }

    #[test]
    fn parse_url_handles_ascii_xn_file_and_non_special_rules() {
        let xn = parse_url("http://xn--a/path", "").expect("pure-ascii xn--");
        assert_eq!(xn.hostname, "xn--a");
        assert_eq!(xn.href, "http://xn--a/path");
        assert!(parse_url("http://xn--a.\u{00DF}/", "").is_none());

        // WHATWG URL §4.3 file: Windows drive normalization & relative resolution
        let f1 = parse_url("file:///w|/a/b", "").expect("file drive pipe");
        assert_eq!(f1.href, "file:///w:/a/b");
        let f2 = parse_url("file:c:/d", "file://host/a").expect("file:c:/ preserves base host");
        assert_eq!(f2.href, "file://host/c:/d");
        let f2b = parse_url("//c|/d", "file://host/a").expect("file unc drive drops host");
        assert_eq!(f2b.href, "file:///c:/d");
        let f3 = parse_url("\\\\host\\c", "file:///a/b").expect("file unc backslash host");
        assert_eq!(f3.href, "file://host/c");

        // Non-special opaque trailing space before ?/# & /. path disambiguation
        let ns1 = parse_url("non-spec:a ?q", "").expect("non-spec trailing space before query");
        assert_eq!(ns1.href, "non-spec:a%20?q");
        let ns2 = parse_url("non-spec:/.//p", "").expect("non-spec /.//p");
        assert_eq!(ns2.href, "non-spec:/.//p");
        assert_eq!(ns2.pathname, "//p");

        let u_empty_host = url::Url::parse("foo:///some/path").unwrap();
        let cleared =
            try_set_non_special_pathname("foo:///some/path", &u_empty_host, "").expect("clear");
        assert_eq!(cleared.href, "foo://");
        assert_eq!(cleared.pathname, "");

        let u_dot = url::Url::parse("non-spec:/.//p").unwrap();
        let with_host = try_set_non_special_host_drop_dot("non-spec:/.//p", &u_dot, "h", false)
            .expect("drop /. on host set");
        assert_eq!(with_host.href, "non-spec://h//p");
        assert_eq!(with_host.pathname, "//p");

        // Invalid javascript:// authority URLs must fail URL parsing
        assert!(parse_url("javascript://:443", "https://example.test/").is_none());
        assert!(parse_url("javascript://[:1]", "https://example.test/").is_none());
    }
}
