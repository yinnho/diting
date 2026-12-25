//! Session HTTP Basic Authentication credential store, 401 challenge detection,
//! and W3C Mixed Content §4.1 check for `fetch_url_walk`.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use url::Url;

/// Per-session HTTP Basic authentication credential cache keyed by origin and
/// directory path prefix (RFC 7617 / Fetch §4.4).
#[derive(Default, Debug)]
pub(crate) struct BasicAuthStore {
    /// `origin -> [(dir_prefix, username, password)]`
    entries: HashMap<String, Vec<(String, String, String)>>,
}

impl BasicAuthStore {
    pub(crate) fn store(&mut self, url_str: &str, user: &str, pass: &str) {
        let Ok(u) = Url::parse(url_str) else {
            return;
        };
        let origin = u.origin().ascii_serialization();
        if origin == "null" {
            return;
        }
        let dir = dir_prefix_for(&u);
        let list = self.entries.entry(origin).or_default();
        if let Some(existing) = list.iter_mut().find(|(p, _, _)| p == &dir) {
            existing.1 = user.to_string();
            existing.2 = pass.to_string();
        } else {
            if list.len() >= 64 {
                list.remove(0);
            }
            list.push((dir, user.to_string(), pass.to_string()));
        }
    }

    pub(crate) fn lookup(&self, url_str: &str) -> Option<(String, String)> {
        let u = Url::parse(url_str).ok()?;
        let origin = u.origin().ascii_serialization();
        let list = self.entries.get(&origin)?;
        let path = u.path();
        list.iter()
            .filter(|(dir, _, _)| path.starts_with(dir.as_str()))
            .max_by_key(|(dir, _, _)| dir.len())
            .map(|(_, user, pass)| (user.clone(), pass.clone()))
    }
}

fn dir_prefix_for(url: &Url) -> String {
    let path = url.path();
    match path.rfind('/') {
        Some(idx) => path[..=idx].to_string(),
        None => "/".to_string(),
    }
}

pub(crate) fn store_basic_auth(
    store: &Arc<Mutex<BasicAuthStore>>,
    url_str: &str,
    user: &str,
    pass: &str,
) {
    if let Ok(mut guard) = store.lock() {
        guard.store(url_str, user, pass);
    }
}

pub(crate) fn lookup_basic_auth(
    store: &Arc<Mutex<BasicAuthStore>>,
    url_str: &str,
) -> Option<(String, String)> {
    store.lock().ok().and_then(|g| g.lookup(url_str))
}

pub(crate) fn encode_basic_header(user: &str, pass: &str) -> String {
    let creds = format!("{user}:{pass}");
    format!("Basic {}", BASE64.encode(creds.as_bytes()))
}

/// Decode internal `BASE64(user):BASE64(pass)` marker passed from XHR.
pub(crate) fn decode_explicit_auth(raw: &str) -> Option<(String, String)> {
    let (u_b64, p_b64) = raw.split_once(':')?;
    let u_bytes = BASE64.decode(u_b64.as_bytes()).ok()?;
    let p_bytes = BASE64.decode(p_b64.as_bytes()).ok()?;
    Some((
        String::from_utf8_lossy(&u_bytes).into_owned(),
        String::from_utf8_lossy(&p_bytes).into_owned(),
    ))
}

/// True when any `WWW-Authenticate` response header advertises the `Basic` scheme.
pub(crate) fn has_basic_challenge(headers: &diting_net::wire::header::HeaderMap) -> bool {
    headers
        .get_all(diting_net::wire::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|val| {
            val.split(',').any(|part| {
                part.trim_start()
                    .split(|c: char| c.is_ascii_whitespace() || c == '=')
                    .next()
                    .is_some_and(|tok| tok.eq_ignore_ascii_case("basic"))
            })
        })
}

fn is_potentially_trustworthy_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    if h.eq_ignore_ascii_case("localhost") || h.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    if let Ok(v4) = h.parse::<Ipv4Addr>() {
        return v4.is_loopback();
    }
    if let Ok(v6) = h.parse::<Ipv6Addr>() {
        return v6.is_loopback();
    }
    false
}

/// W3C Mixed Content §4.1: block insecure `http://` subresource/fetch requests
/// (including redirects) initiated from an `https://` origin unless the target
/// host is potentially trustworthy (`localhost` / loopback).
pub(crate) fn is_mixed_content_blocked(page_origin: &str, target_url: &str) -> bool {
    if !page_origin
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        return false;
    }
    let Ok(u) = Url::parse(target_url) else {
        return false;
    };
    if !u.scheme().eq_ignore_ascii_case("http") {
        return false;
    }
    !u.host_str().is_some_and(is_potentially_trustworthy_host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_auth_store_matches_longest_directory_prefix_per_origin() {
        let mut store = BasicAuthStore::default();
        store.store("https://example.test/api/v1/item", "u1", "p1");
        store.store("https://example.test/api/item", "u0", "p0");
        assert_eq!(
            store.lookup("https://example.test/api/v1/other"),
            Some(("u1".to_string(), "p1".to_string()))
        );
        assert_eq!(
            store.lookup("https://example.test/api/other"),
            Some(("u0".to_string(), "p0".to_string()))
        );
        assert_eq!(store.lookup("https://other.test/api/v1/other"), None);
    }

    #[test]
    fn explicit_auth_decode_and_mixed_content_policy() {
        let encoded = format!("{}:{}", BASE64.encode(b"alice"), BASE64.encode(b"s:ecret"));
        assert_eq!(
            decode_explicit_auth(&encoded),
            Some(("alice".to_string(), "s:ecret".to_string()))
        );
        assert_eq!(
            encode_basic_header("alice", "s:ecret"),
            format!("Basic {}", BASE64.encode(b"alice:s:ecret"))
        );

        let mut hdrs = diting_net::wire::header::HeaderMap::new();
        hdrs.insert(
            diting_net::wire::header::WWW_AUTHENTICATE,
            "Bearer realm=\"x\", Basic realm=\"test\"".parse().unwrap(),
        );
        assert!(has_basic_challenge(&hdrs));

        assert!(is_mixed_content_blocked(
            "https://app.example.test",
            "http://remote.example.test/data"
        ));
        assert!(!is_mixed_content_blocked(
            "https://app.example.test",
            "http://127.0.0.1:8080/data"
        ));
        assert!(!is_mixed_content_blocked(
            "https://app.example.test",
            "http://sub.localhost/data"
        ));
        assert!(!is_mixed_content_blocked(
            "http://app.example.test",
            "http://remote.example.test/data"
        ));
    }
}
