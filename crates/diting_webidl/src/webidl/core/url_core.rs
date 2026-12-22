//! Pure-Rust WHATWG URL parse / set / resolve core for `diting_runtime`.
//!
//! Eliminates `_OPS.op_url_{parse,set,resolve}` round-trips and JSON
//! stringify/parse overhead on every `new URL(...)`, URL setter, and
//! `HTMLAnchorElement.href` resolution.

use crate::webidl::core::v8_util::set_prop_bool;
use std::borrow::Cow;
use v8::{self, Local};

use crate::webidl::fetch::blob_form::{set_prop, v8_str};

/// Parsed WHATWG URL components matching the shape consumed by `url_doc_d1g`.
pub(crate) struct UrlComponents {
    pub(crate) href: String,
    pub(crate) protocol: String,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) host: String,
    pub(crate) hostname: String,
    pub(crate) port: String,
    pub(crate) pathname: String,
    pub(crate) search: String,
    pub(crate) hash: String,
    pub(crate) origin: String,
}

fn url_components(u: &url::Url) -> UrlComponents {
    let port = u.port().map(|p| p.to_string()).unwrap_or_default();
    let hostname = u.host_str().unwrap_or("").to_string();
    let host = if hostname.is_empty() {
        String::new()
    } else if port.is_empty() {
        hostname.clone()
    } else {
        format!("{hostname}:{port}")
    };
    // WHATWG search/hash getters return "" for a null OR empty component.
    let search = match u.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match u.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    UrlComponents {
        href: u.as_str().to_string(),
        protocol: format!("{}:", u.scheme()),
        username: u.username().to_string(),
        password: u.password().unwrap_or("").to_string(),
        host,
        hostname,
        port,
        pathname: u.path().to_string(),
        search,
        hash,
        origin: diting_runtime::whatwg_url_origin(u),
    }
}

pub(crate) fn url_components_from_url(u: &url::Url) -> UrlComponents {
    url_components(u)
}

/// Parse `href` (optionally resolved against `base`) with the WHATWG `url`
/// crate + WHATWG URL §3.3/§4.3 compliance extensions. Catches internal `url`
/// panics on pathological inputs.
pub(crate) fn parse_url(href: &str, base: &str) -> Option<UrlComponents> {
    std::panic::catch_unwind(|| {
        if let Some(c) = super::url_core_compat::try_parse_file_url(href, base) {
            return Some(c);
        }
        if let Some(c) = super::url_core_compat::try_parse_special_triple_slash(href, base) {
            return Some(c);
        }
        if let Some(c) = super::url_core_compat::try_parse_non_special_relative(href, base) {
            return Some(c);
        }
        let parsed = if base.is_empty() {
            url::Url::parse(href)
        } else {
            url::Url::parse(base).and_then(|b| b.join(href))
        };
        match parsed {
            Ok(mut u) => {
                super::url_core_compat::fix_opaque_trailing_space(&mut u);
                Some(url_components(&u))
            }
            Err(_) => super::url_core_compat::try_parse_ascii_xn_fallback(href, base),
        }
    })
    .ok()
    .flatten()
}

fn strip_ascii_tab_newline(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        Cow::Owned(
            s.chars()
                .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
                .collect(),
        )
    } else {
        Cow::Borrowed(s)
    }
}

fn url_set_inner(href: &str, part: &str, value: &str) -> Option<UrlComponents> {
    let mut u = match url::Url::parse(href) {
        Ok(u) => u,
        Err(_) => {
            if part == "href" {
                return parse_url(value, "");
            }
            return None;
        }
    };
    match part {
        "href" => {
            return parse_url(value, "");
        }
        "protocol" => {
            let clean = strip_ascii_tab_newline(value);
            let _ = url::quirks::set_protocol(&mut u, &clean);
        }
        "username" => {
            let _ = url::quirks::set_username(&mut u, value);
        }
        "password" => {
            let _ = url::quirks::set_password(&mut u, value);
        }
        "host" => {
            let clean = strip_ascii_tab_newline(value);
            if u.scheme() == "file" {
                let cut = clean.split(['/', '?', '#', '\\']).next().unwrap_or(&clean);
                if !cut.contains(':')
                    && url::quirks::set_hostname(&mut u, cut).is_ok()
                    && u.host_str()
                        .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
                {
                    let _ = url::quirks::set_hostname(&mut u, "");
                }
            } else if let Some(c) =
                super::url_core_compat::try_set_non_special_host_drop_dot(href, &u, &clean, true)
            {
                return Some(c);
            } else if url::quirks::set_host(&mut u, &clean).is_err() {
                if let Some(c) = super::url_core_compat::try_set_ascii_xn_host(&u, &clean, true) {
                    return Some(c);
                }
            }
        }
        "hostname" => {
            let clean = strip_ascii_tab_newline(value);
            if u.scheme() == "file" {
                let cut = clean.split(['/', '?', '#', '\\']).next().unwrap_or(&clean);
                if !cut.contains(':')
                    && url::quirks::set_hostname(&mut u, cut).is_ok()
                    && u.host_str()
                        .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
                {
                    let _ = url::quirks::set_hostname(&mut u, "");
                }
            } else if let Some(c) =
                super::url_core_compat::try_set_non_special_host_drop_dot(href, &u, &clean, false)
            {
                return Some(c);
            } else if url::quirks::set_hostname(&mut u, &clean).is_err() {
                if let Some(c) = super::url_core_compat::try_set_ascii_xn_host(&u, &clean, false) {
                    return Some(c);
                }
            }
        }
        "port" => {
            if value.is_empty() {
                let _ = url::quirks::set_port(&mut u, "");
            } else {
                let clean = strip_ascii_tab_newline(value);
                if !clean.is_empty() {
                    let _ = url::quirks::set_port(&mut u, &clean);
                }
            }
        }
        "pathname" => {
            let clean = strip_ascii_tab_newline(value);
            if u.scheme() == "file" {
                return Some(super::url_core_compat::set_file_pathname(&u, &clean));
            }
            if let Some(c) = super::url_core_compat::try_set_non_special_pathname(href, &u, &clean)
            {
                return Some(c);
            }
            url::quirks::set_pathname(&mut u, &clean);
        }
        "search" => {
            if value.is_empty() {
                u.set_query(None);
            } else {
                let stripped = value.strip_prefix('?').unwrap_or(value);
                let clean = strip_ascii_tab_newline(stripped);
                u.set_query(Some(&clean));
            }
            super::url_core_compat::fix_opaque_trailing_space(&mut u);
        }
        "hash" => {
            let raw_opaque_path = if u.cannot_be_a_base() && value.is_empty() {
                u.path().ends_with(' ').then(|| u.path().to_string())
            } else {
                None
            };
            if value.is_empty() {
                u.set_fragment(None);
            } else {
                let stripped = value.strip_prefix('#').unwrap_or(value);
                let clean = strip_ascii_tab_newline(stripped);
                u.set_fragment(Some(&clean));
            }
            if let Some(p) = raw_opaque_path {
                if let Some(prefix) = p.strip_suffix(' ') {
                    let q = u.query().map(|q| format!("?{q}")).unwrap_or_default();
                    let rebuilt = format!("{}:{prefix}%20{q}", u.scheme());
                    if let Ok(nu) = url::Url::parse(&rebuilt) {
                        u = nu;
                    }
                }
            } else {
                super::url_core_compat::fix_opaque_trailing_space(&mut u);
            }
        }
        _ => {}
    }
    Some(url_components(&u))
}

/// Apply a WHATWG URL setter to `href`. On invalid inputs or panics inside the
/// `url` crate, leaves `href` unchanged (matching WHATWG "do nothing on invalid").
pub(crate) fn set_url_part(href: &str, part: &str, value: &str) -> Option<UrlComponents> {
    match std::panic::catch_unwind(|| url_set_inner(href, part, value)) {
        Ok(Some(c)) => Some(c),
        _ => parse_url(href, ""),
    }
}

/// Resolve `href` against optional `base`, returning the serialized absolute URL.
pub(crate) fn resolve_url(href: &str, base: &str) -> Option<String> {
    parse_url(href, base)
        .map(|c| c.href)
        .filter(|s| !s.is_empty())
}

/// Materialize [`UrlComponents`] directly into a V8 object with zero JSON.
pub(crate) fn components_to_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    c: &UrlComponents,
) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    set_prop_bool(scope, obj, "ok", true);
    for (k, v) in [
        ("href", c.href.as_str()),
        ("protocol", c.protocol.as_str()),
        ("username", c.username.as_str()),
        ("password", c.password.as_str()),
        ("host", c.host.as_str()),
        ("hostname", c.hostname.as_str()),
        ("port", c.port.as_str()),
        ("pathname", c.pathname.as_str()),
        ("search", c.search.as_str()),
        ("hash", c.hash.as_str()),
        ("origin", c.origin.as_str()),
    ] {
        let vs = v8_str(scope, v);
        set_prop(scope, obj, k, vs.into());
    }
    obj
}
