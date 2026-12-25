//! `SessionCommand::CdpCookies` on the session thread — backs CDP
//! `Network.{getCookies,getAllCookies,setCookie,setCookies,deleteCookies,clearBrowserCookies}`
//! and `Storage.{getCookies,setCookies,clearCookies}` against the page's live
//! `CookieJar`. Split from actor.rs for the god-file cap.

use diting::diting_net::cookies::CookieInfo;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use url::Url;

use super::super::super::commands::CdpCookieOp;
use super::SessionActor;

fn cookie_matches_url(cookie: &CookieInfo, url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let cd = cookie.domain.trim_start_matches('.');
    if cookie.host_only == Some(true) {
        if !host.eq_ignore_ascii_case(cd) {
            return false;
        }
    } else if !diting::diting_net::cookies::domain_matches_host(host, &cookie.domain) {
        return false;
    }
    if cookie.secure && !diting::diting_net::cookies::is_trustworthy_cookie_url(url) {
        return false;
    }
    diting::diting_net::cookies::path_matches_request(url.path(), &cookie.path)
}

pub(crate) fn to_cdp_cookie(c: &CookieInfo) -> Value {
    let (expires, session) = match c.expires_f64 {
        Some(ts) if ts.is_finite() && ts > 0.0 => (ts, false),
        _ => match c.expires {
            Some(ts) if ts > 0 => (ts as f64, false),
            _ => (-1.0, true),
        },
    };
    let same_site = if c.same_site.is_empty() {
        "Lax"
    } else {
        c.same_site.as_str()
    };
    let (source_scheme, source_port) = if c.secure {
        ("Secure", 443)
    } else {
        ("NonSecure", 80)
    };
    json!({
        "name": c.name,
        "value": c.value,
        "domain": c.domain,
        "path": if c.path.is_empty() { "/" } else { c.path.as_str() },
        "expires": expires,
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "session": session,
        "sameSite": same_site,
        "priority": "Medium",
        "sameParty": false,
        "sourceScheme": source_scheme,
        "sourcePort": source_port,
    })
}

fn now_f64() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn apply_cookies(
    jar: &diting::diting_net::CookieJar,
    cookies: Vec<CookieInfo>,
    fallback_url: &str,
) -> usize {
    let now = now_f64();
    let max_exp = now + diting::diting_net::cookies::MAX_COOKIE_LIFETIME_SECS as f64;
    let parsed_fallback = Url::parse(fallback_url).ok();
    let cap = cookies
        .len()
        .min(diting::diting_net::cookies::MAX_CDP_COOKIE_BATCH);
    let mut to_set = Vec::with_capacity(cap);
    let mut deleted = 0usize;
    for mut c in cookies
        .into_iter()
        .take(diting::diting_net::cookies::MAX_CDP_COOKIE_BATCH)
    {
        if c.domain.is_empty() {
            if let Some(host) = parsed_fallback.as_ref().and_then(|u| u.host_str()) {
                c.domain = host.to_ascii_lowercase();
            }
        } else {
            c.domain = c.domain.trim_start_matches('.').to_ascii_lowercase();
        }
        if c.path.is_empty() {
            c.path = "/".to_string();
        }
        let effective_exp = c
            .expires_f64
            .filter(|e| e.is_finite())
            .or_else(|| c.expires.map(|e| e as f64));
        if let Some(exp) = effective_exp {
            if exp > 0.0 && exp <= now {
                // Never wildcard-delete across all origins when domain is missing.
                if !c.domain.is_empty() {
                    jar.delete_cookies_filtered(&c.name, &c.domain, Some(&c.path));
                    deleted += 1;
                }
                continue;
            }
            if exp > max_exp {
                c.expires_f64 = Some(max_exp);
                c.expires = Some(max_exp.floor() as i64);
            }
        }
        to_set.push(c);
    }
    let set_count = if !to_set.is_empty() {
        jar.set_cookies_from_cdp_checked(to_set)
    } else {
        0
    };
    set_count + deleted
}

impl SessionActor {
    pub(super) fn on_cdp_cookies(
        &mut self,
        op: CdpCookieOp,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let jar = &self.page.context.cookie_jar;
        let current_url = self.page.url();
        let result = match op {
            CdpCookieOp::Get { urls, all } => {
                let cookies = jar.get_all_cookies();
                let filtered: Vec<Value> = if all {
                    cookies.iter().map(to_cdp_cookie).collect()
                } else {
                    let filter_urls: Vec<Url> = match urls {
                        Some(list) => list.iter().filter_map(|u| Url::parse(u).ok()).collect(),
                        None => Url::parse(&current_url).into_iter().collect(),
                    };
                    if filter_urls.is_empty() {
                        Vec::new()
                    } else {
                        cookies
                            .iter()
                            .filter(|c| filter_urls.iter().any(|u| cookie_matches_url(c, u)))
                            .map(to_cdp_cookie)
                            .collect()
                    }
                };
                Ok(json!({ "cookies": filtered }))
            }
            CdpCookieOp::SetOne(cookie) => {
                let ok = apply_cookies(jar, vec![cookie], &current_url) > 0;
                Ok(json!({ "success": ok }))
            }
            CdpCookieOp::SetMany(cookies) => {
                let _ = apply_cookies(jar, cookies, &current_url);
                Ok(json!({}))
            }
            CdpCookieOp::Delete {
                name,
                url,
                domain,
                path,
            } => {
                let resolved_domain = domain
                    .filter(|d| !d.trim().is_empty())
                    .or_else(|| {
                        url.as_deref()
                            .and_then(|u| Url::parse(u).ok())
                            .and_then(|u| u.host_str().map(str::to_string))
                    })
                    .or_else(|| {
                        Url::parse(&current_url)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_string))
                    });
                if let Some(dom) = resolved_domain.filter(|d| !d.is_empty()) {
                    let resolved_path = path.filter(|p| !p.is_empty());
                    jar.delete_cookies_filtered(&name, &dom, resolved_path.as_deref());
                }
                Ok(json!({}))
            }
            CdpCookieOp::Clear => {
                jar.clear();
                Ok(json!({}))
            }
        };
        let _ = reply.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting::diting_net::cookies::is_trustworthy_cookie_url;

    #[test]
    fn trustworthy_cookie_url_covers_ipv6_and_subdomain_localhost() {
        assert!(is_trustworthy_cookie_url(
            &Url::parse("http://[::1]:8080/").unwrap()
        ));
        assert!(is_trustworthy_cookie_url(
            &Url::parse("http://app.localhost/").unwrap()
        ));
        assert!(is_trustworthy_cookie_url(
            &Url::parse("http://localhost./").unwrap()
        ));
        assert!(!is_trustworthy_cookie_url(
            &Url::parse("http://example.com/").unwrap()
        ));
        assert!(!is_trustworthy_cookie_url(
            &Url::parse("ftp://localhost/").unwrap()
        ));
    }

    #[test]
    fn cdp_cookie_includes_chromiumoxide_required_fields() {
        let secure_cookie = CookieInfo {
            name: "sid".into(),
            value: "abc".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: String::new(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        };
        let v = to_cdp_cookie(&secure_cookie);
        assert_eq!(v["priority"], "Medium");
        assert_eq!(v["sameParty"], false);
        assert_eq!(v["sourceScheme"], "Secure");
        assert_eq!(v["sourcePort"], 443);
        assert_eq!(v["sameSite"], "Lax");

        let plain_cookie = CookieInfo {
            secure: false,
            ..secure_cookie
        };
        let v2 = to_cdp_cookie(&plain_cookie);
        assert_eq!(v2["priority"], "Medium");
        assert_eq!(v2["sameParty"], false);
        assert_eq!(v2["sourceScheme"], "NonSecure");
        assert_eq!(v2["sourcePort"], 80);
    }

    #[test]
    fn round62_cdp_cookies_enforces_host_only_ip_and_no_wildcard_delete() {
        let host_only_cookie = CookieInfo {
            name: "__Host-sid".into(),
            value: "secret".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        };
        assert!(cookie_matches_url(
            &host_only_cookie,
            &Url::parse("https://example.com/").unwrap()
        ));
        assert!(
            !cookie_matches_url(
                &host_only_cookie,
                &Url::parse("https://sub.example.com/").unwrap()
            ),
            "host-only cookie must not match subdomain"
        );

        let ip_cookie = CookieInfo {
            name: "ip".into(),
            value: "1".into(),
            domain: "168.1.100".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(false),
        };
        assert!(!cookie_matches_url(
            &ip_cookie,
            &Url::parse("http://10.168.1.100/").unwrap()
        ));

        let jar = diting::diting_net::CookieJar::new();
        assert_eq!(
            apply_cookies(&jar, vec![host_only_cookie.clone()], "about:blank"),
            1
        );
        // Expired cookie with empty domain on about:blank must NOT wildcard-delete example.com.
        let expired_blank = CookieInfo {
            name: "__Host-sid".into(),
            value: String::new(),
            domain: String::new(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: String::new(),
            expires: Some(1),
            expires_f64: Some(1.0),
            host_only: None,
        };
        assert_eq!(apply_cookies(&jar, vec![expired_blank], "about:blank"), 0);
        assert_eq!(jar.get_all_cookies().len(), 1);
    }
}
