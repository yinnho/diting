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

/// WHATWG URL §6 origin serialization: `blob:` only inherits its inner URL's
/// origin when the inner scheme is `http` or `https` (otherwise `"null"`).
fn whatwg_url_origin(u: &url::Url) -> String {
    if u.scheme() == "blob" {
        if let Ok(inner) = url::Url::parse(u.path()) {
            if matches!(inner.scheme(), "http" | "https") {
                return inner.origin().ascii_serialization();
            }
        }
        return "null".to_string();
    }
    u.origin().ascii_serialization()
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
        origin: whatwg_url_origin(u),
    }
}

/// Parse `href` (optionally resolved against `base`) with the WHATWG `url`
/// crate. Catches internal `url` panics on pathological inputs.
pub(crate) fn parse_url(href: &str, base: &str) -> Option<UrlComponents> {
    std::panic::catch_unwind(|| {
        let parsed = if base.is_empty() {
            url::Url::parse(href)
        } else {
            url::Url::parse(base).and_then(|b| b.join(href))
        };
        parsed.ok().map(|u| url_components(&u))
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
    let mut u = url::Url::parse(href).ok()?;
    match part {
        "href" => {
            let nu = url::Url::parse(value).ok()?;
            return Some(url_components(&nu));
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
            } else {
                let _ = url::quirks::set_host(&mut u, &clean);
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
            } else {
                let _ = url::quirks::set_hostname(&mut u, &clean);
            }
        }
        "port" => {
            let clean = strip_ascii_tab_newline(value);
            let _ = url::quirks::set_port(&mut u, &clean);
        }
        "pathname" => {
            let clean = strip_ascii_tab_newline(value);
            url::quirks::set_pathname(&mut u, &clean);
        }
        "search" => {
            let opaque_trailing_space =
                if u.cannot_be_a_base() && value.is_empty() && u.path().ends_with(' ') {
                    Some(u.path().to_string())
                } else {
                    None
                };
            if value.is_empty() {
                u.set_query(None);
            } else {
                let stripped = value.strip_prefix('?').unwrap_or(value);
                let clean = strip_ascii_tab_newline(stripped);
                u.set_query(Some(&clean));
            }
            if let Some(p) = opaque_trailing_space {
                if let Some(prefix) = p.strip_suffix(' ') {
                    let frag = u.fragment().map(|f| format!("#{f}")).unwrap_or_default();
                    let rebuilt = format!("{}:{prefix}%20{frag}", u.scheme());
                    if let Ok(nu) = url::Url::parse(&rebuilt) {
                        u = nu;
                    }
                }
            }
        }
        "hash" => {
            if value.is_empty() {
                u.set_fragment(None);
            } else {
                let stripped = value.strip_prefix('#').unwrap_or(value);
                let clean = strip_ascii_tab_newline(stripped);
                u.set_fragment(Some(&clean));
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
        _ => url::Url::parse(href).ok().map(|u| url_components(&u)),
    }
}

/// Resolve `href` against optional `base`, returning the serialized absolute URL.
pub(crate) fn resolve_url(href: &str, base: &str) -> Option<String> {
    std::panic::catch_unwind(|| {
        let parsed = if base.is_empty() {
            url::Url::parse(href)
        } else {
            url::Url::parse(base).and_then(|b| b.join(href))
        };
        parsed
            .ok()
            .map(|u| u.as_str().to_string())
            .filter(|s| !s.is_empty())
    })
    .ok()
    .flatten()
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
