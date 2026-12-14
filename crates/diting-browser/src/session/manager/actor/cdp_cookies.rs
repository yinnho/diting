//! `SessionCommand::CdpCookies` on the session thread — backs CDP
//! `Network.{getCookies,getAllCookies,setCookie,setCookies,deleteCookies,clearBrowserCookies}`
//! and `Storage.{getCookies,setCookies,clearCookies}` against the page's live
//! `CookieJar`. Split from actor.rs for the god-file cap.

use diting::diting_net::cookies::CookieInfo;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use url::Url;

use super::super::super::commands::CdpCookieOp;
use super::SessionActor;

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let cd = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    if cd.is_empty() {
        return false;
    }
    if host == cd {
        return true;
    }
    host.ends_with(&format!(".{cd}"))
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path.is_empty() || cookie_path == "/" {
        return true;
    }
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/')
            || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn is_trustworthy_cookie_url(url: &Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost" || h.ends_with(".localhost") || h == "127.0.0.1" || h == "[::1]" || h == "::1"
}

fn cookie_matches_url(cookie: &CookieInfo, url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if !domain_matches(host, &cookie.domain) {
        return false;
    }
    if cookie.secure && !is_trustworthy_cookie_url(url) {
        return false;
    }
    path_matches(url.path(), &cookie.path)
}

fn to_cdp_cookie(c: &CookieInfo) -> Value {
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
) {
    let now = now_f64();
    let max_exp = now + diting::diting_net::cookies::MAX_COOKIE_LIFETIME_SECS as f64;
    let parsed_fallback = Url::parse(fallback_url).ok();
    let mut to_set = Vec::with_capacity(cookies.len());
    for mut c in cookies {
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
                jar.delete_cookies_filtered(&c.name, &c.domain, Some(&c.path));
                continue;
            }
            if exp > max_exp {
                c.expires_f64 = Some(max_exp);
                c.expires = Some(max_exp.floor() as i64);
            }
        }
        to_set.push(c);
    }
    if !to_set.is_empty() {
        jar.set_cookies_from_cdp(to_set);
    }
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
                    let explicit_urls = urls.is_some();
                    let filter_urls: Vec<Url> = match urls {
                        Some(list) => list.iter().filter_map(|u| Url::parse(u).ok()).collect(),
                        None => Url::parse(&current_url).into_iter().collect(),
                    };
                    if filter_urls.is_empty() {
                        if explicit_urls {
                            Vec::new()
                        } else {
                            cookies.iter().map(to_cdp_cookie).collect()
                        }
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
                apply_cookies(jar, vec![cookie], &current_url);
                Ok(json!({ "success": true }))
            }
            CdpCookieOp::SetMany(cookies) => {
                apply_cookies(jar, cookies, &current_url);
                Ok(json!({}))
            }
            CdpCookieOp::Delete {
                name,
                url,
                domain,
                path,
            } => {
                let resolved_domain = domain
                    .filter(|d| !d.is_empty())
                    .or_else(|| {
                        url.as_deref()
                            .and_then(|u| Url::parse(u).ok())
                            .and_then(|u| u.host_str().map(str::to_string))
                    })
                    .unwrap_or_default();
                let resolved_path = path.filter(|p| !p.is_empty());
                jar.delete_cookies_filtered(&name, &resolved_domain, resolved_path.as_deref());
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
    }
}
