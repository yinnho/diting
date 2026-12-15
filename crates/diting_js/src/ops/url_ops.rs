// URL op 面：parse/set/resolve + 部件写回 — split out of the god file (ratchet, #75).
use diting_ops::diting_op;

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

/// Serialize a parsed URL into the WHATWG IDL component shape consumed by the
/// `URL` class in bootstrap.js. Getters read these fields directly so no op
/// call happens per property access.
pub(super) fn url_components(u: &url::Url) -> serde_json::Value {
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
    serde_json::json!({
        "ok": true,
        "href": u.as_str(),
        "protocol": format!("{}:", u.scheme()),
        "username": u.username(),
        "password": u.password().unwrap_or(""),
        "host": host,
        "hostname": hostname,
        "port": port,
        "pathname": u.path(),
        "search": search,
        "hash": hash,
        "origin": whatwg_url_origin(u),
    })
}

/// Parse `href` (optionally resolved against `base`) with the WHATWG-compliant
/// `url` crate. Returns the component JSON, or `{"ok":false}` when the input is
/// not a valid URL (the JS side turns that into a TypeError, per spec).
#[diting_op]
#[string]
pub(super) fn op_url_parse(#[string] href: &str, #[string] base: &str) -> String {
    // The url crate can panic on a few pathological inputs (internal range
    // slicing); catch it so a bad URL never aborts the process.
    std::panic::catch_unwind(|| {
        let parsed = if base.is_empty() {
            url::Url::parse(href)
        } else {
            url::Url::parse(base).and_then(|b| b.join(href))
        };
        match parsed {
            Ok(u) => url_components(&u).to_string(),
            Err(_) => "{\"ok\":false}".to_string(),
        }
    })
    .unwrap_or_else(|_| "{\"ok\":false}".to_string())
}

fn strip_ascii_tab_newline(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        std::borrow::Cow::Owned(
            s.chars()
                .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Apply a WHATWG URL setter (`part` = href/protocol/username/password/host/
/// hostname/port/pathname/search/hash) to `href` and return the new components.
pub(super) fn url_set_inner(href: &str, part: &str, value: &str) -> Option<serde_json::Value> {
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
                // WHATWG file-host state: stop at '/', '?', '#', '\\'; reject port
                // (':'), normalize ASCII-case-insensitive "localhost" to empty host.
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

#[diting_op]
#[string]
pub(super) fn op_url_set(
    #[string] href: &str,
    #[string] part: &str,
    #[string] value: &str,
) -> String {
    // Some url-crate setters panic on pathological inputs (the url-setters WPT
    // tests exercise these). Catch the unwind and treat it as a no-op setter,
    // returning the URL unchanged, which matches WHATWG "do nothing on invalid".
    match std::panic::catch_unwind(|| url_set_inner(href, part, value)) {
        Ok(Some(v)) => v.to_string(),
        _ => match url::Url::parse(href) {
            Ok(u) => url_components(&u).to_string(),
            Err(_) => "{\"ok\":false}".to_string(),
        },
    }
}

/// Resolve `href` against optional `base` and return only the serialized
/// absolute URL (no component breakdown). Used by the hot `a.href`/`area.href`
/// getter, which only needs the resolved string, so it avoids building and
/// re-parsing the full component JSON. Returns "" when the input is invalid.
#[diting_op]
#[string]
pub(super) fn op_url_resolve(#[string] href: &str, #[string] base: &str) -> String {
    std::panic::catch_unwind(|| {
        let parsed = if base.is_empty() {
            url::Url::parse(href)
        } else {
            url::Url::parse(base).and_then(|b| b.join(href))
        };
        parsed.map(|u| u.as_str().to_string()).unwrap_or_default()
    })
    .unwrap_or_default()
}
