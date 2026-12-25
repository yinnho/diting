//! The colocated cookie-jar contract suite (split out of cookies.rs
//! riding the god-file ratchet cap — same shape as diting_layout's
//! text.rs + text/tests.rs).
use super::*;

#[test]
fn export_set_cookie_line_keeps_domain_and_flags() {
    let line = CookieInfo {
        name: "sid".into(),
        value: "1".into(),
        domain: ".example.com".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        same_site: "None".into(),
        expires: Some(0),
        expires_f64: None,
        host_only: None,
    }
    .to_set_cookie_line();
    assert_eq!(
        line,
        "sid=1; Domain=.example.com; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Secure; HttpOnly; SameSite=None"
    );
    assert_eq!(http_date(-1), None);
    assert_eq!(http_date(253_402_300_800), None);
}

#[test]
fn test_set_and_get_cookie() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/path").unwrap();
    jar.set_cookie("session=abc123; Path=/; Secure; HttpOnly", &url);

    let header = jar.get_cookie_header(&url);
    assert!(header.contains("session=abc123"));
}

/// #102: the metadata face carries every attribute an operator reasons
/// about — scoping, flags, expiry, host-anchoring — and never a value.
/// `value` must not merely be empty: the serialized face has no such
/// key at all, so no downstream surface can grow one by accident.
#[test]
fn metadata_face_carries_attributes_but_never_values() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/login").unwrap();
    jar.set_cookie(
        "sess=TOPSECRET-VALUE; Domain=example.com; Path=/; Secure; \
         HttpOnly; SameSite=None; Max-Age=3600",
        &url,
    );
    // Host-anchored (no Domain attribute): the host_only=true shape.
    jar.set_cookie("tracker=hunter2", &url);
    // Expired on arrival: the walk must skip it like get_all_cookies.
    jar.set_cookie("dead=zzz; Max-Age=0", &url);

    let meta = jar.get_all_cookie_metadata();
    assert_eq!(meta.len(), 2, "expired-on-arrival must be filtered");

    let sess = meta.iter().find(|m| m.name == "sess").unwrap();
    assert_eq!(sess.domain, "example.com");
    assert_eq!(sess.path, "/");
    assert!(sess.secure);
    assert!(sess.http_only);
    assert_eq!(sess.same_site, "None");
    assert!(sess.expires.is_some(), "Max-Age must land as expiry");
    assert!(!sess.host_only, "Domain= cookies are not host-anchored");

    let tracker = meta.iter().find(|m| m.name == "tracker").unwrap();
    assert!(tracker.host_only, "no Domain attr = host-anchored");

    let face = serde_json::to_string(&meta).unwrap();
    assert!(
        !face.contains("value"),
        "the metadata face must not even carry a value key: {face}"
    );
    assert!(!face.contains("TOPSECRET"), "{face}");
    assert!(!face.contains("hunter2"), "{face}");
}

// obscura #855 perms half: the store file and its directory must not
// inherit the process umask — 0600 file, 0700 dir, set explicitly.

#[cfg(unix)]
#[test]
fn save_to_file_sets_explicit_permissions() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("store");
    let path = dir.join("cookie-store.json");

    // A hostile umask must not leak into the store.
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("session=abc; Path=/", &url);
    jar.save_to_file(&path).unwrap();

    use std::os::unix::fs::PermissionsExt;
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600, "store file must be owner-only");
    assert_eq!(dir_mode, 0o700, "store dir must be owner-only");

    // Overwriting an existing (loose) file still lands 0600 — the rename
    // must not preserve the old inode's permissions.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    jar.save_to_file(&path).unwrap();
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(file_mode, 0o600, "re-save must re-tighten a loose file");
}

// obscura #855 item 1 error-surfacing half: an unwritable store location
// must return Err, never silently succeed. A file where the parent
// directory should be is a deterministic failure that also works when
// tests run as root (where a chmod-0 directory would still be writable).

#[test]
fn save_to_file_errors_when_parent_is_not_a_directory() {
    let base = tempfile::tempdir().unwrap();
    let blocker = base.path().join("not-a-dir");
    std::fs::write(&blocker, b"x").unwrap();

    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("session=abc; Path=/", &url);

    assert!(
        jar.save_to_file(&blocker.join("cookie-store.json"))
            .is_err(),
        "unwritable store path must surface an error (obscura#855)"
    );
}

// obscura #915: RFC 6265 §5.3 — a non-HTTP (document.cookie) write must
// not overwrite or evict a cookie whose http_only flag is set.

#[test]
fn document_cookie_cannot_overwrite_httponly_cookie() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/app/page").unwrap();
    jar.set_cookie("session=server; Path=/app; HttpOnly", &url);

    jar.set_cookie_from_js("session=pwned; Path=/app", &url);

    let header = jar.get_cookie_header(&url);
    assert!(
        header.contains("session=server"),
        "HttpOnly cookie survives the document.cookie overwrite: {header}"
    );
    assert!(
        !header.contains("pwned"),
        "the JS payload value must not land: {header}"
    );
    // Still invisible to document.cookie reads.
    let js_view = jar.get_js_visible_cookies(&url);
    assert!(
        !js_view.contains("session="),
        "HttpOnly stays hidden from JS reads: {js_view}"
    );
}

#[test]
fn document_cookie_cannot_delete_httponly_cookie_via_expiry() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("session=server; HttpOnly", &url);

    jar.set_cookie_from_js("session=; Path=/; Max-Age=0", &url);
    jar.set_cookie_from_js("session=; Expires=Thu, 01 Jan 1970 00:00:00 GMT", &url);

    let header = jar.get_cookie_header(&url);
    assert!(
        header.contains("session=server"),
        "the expiry-delete form must not evict an HttpOnly cookie either: {header}"
    );
}

#[test]
fn document_cookie_still_overwrites_non_httponly_cookie() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("pref=old", &url);

    jar.set_cookie_from_js("pref=new", &url);

    let header = jar.get_cookie_header(&url);
    assert!(
        header.contains("pref=new") && !header.contains("old"),
        "non-HttpOnly cookies keep their normal overwrite semantics: {header}"
    );
}

#[test]
fn test_cookie_domain_matching() {
    let jar = CookieJar::new();
    let url = Url::parse("https://www.example.com/").unwrap();
    jar.set_cookie("token=xyz; Domain=example.com", &url);

    let header = jar.get_cookie_header(&url);
    assert!(header.contains("token=xyz"));

    let sub_url = Url::parse("https://api.example.com/").unwrap();
    let header2 = jar.get_cookie_header(&sub_url);
    assert!(header2.contains("token=xyz"));

    let other_url = Url::parse("https://other.com/").unwrap();
    let header3 = jar.get_cookie_header(&other_url);
    assert!(header3.is_empty());
}

#[test]
fn test_cdp_cookie_with_leading_dot_domain_matches_requests() {
    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "token".to_string(),
        value: "xyz".to_string(),
        domain: ".example.com".to_string(),
        path: "/".to_string(),
        secure: false,
        http_only: false,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);

    let apex_url = Url::parse("https://example.com/").unwrap();
    let apex_header = jar.get_cookie_header(&apex_url);
    assert!(apex_header.contains("token=xyz"));

    let subdomain_url = Url::parse("https://api.example.com/").unwrap();
    let subdomain_header = jar.get_cookie_header(&subdomain_url);
    assert!(subdomain_header.contains("token=xyz"));

    let other_url = Url::parse("https://other.com/").unwrap();
    let other_header = jar.get_cookie_header(&other_url);
    assert!(other_header.is_empty());
}

#[test]
fn test_secure_cookie_not_sent_over_http() {
    let jar = CookieJar::new();
    let https_url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("secure_token=secret; Secure", &https_url);

    let http_url = Url::parse("http://example.com/").unwrap();
    let header = jar.get_cookie_header(&http_url);
    assert!(header.is_empty());
}

#[test]
fn test_max_age_zero_deletes_cookie() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("session=abc", &url);
    assert!(jar.get_cookie_header(&url).contains("session=abc"));

    jar.set_cookie("session=abc; Max-Age=0", &url);
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn test_max_age_sets_expiry() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("token=xyz; Max-Age=3600", &url);
    assert!(jar.get_cookie_header(&url).contains("token=xyz"));
}

#[test]
fn test_expired_cookie_not_sent() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("old=gone; Expires=Thu, 01 Jan 2020 00:00:00 GMT", &url);
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn test_samesite_parsed() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("strict_cookie=val; SameSite=Strict", &url);
    assert!(jar.get_cookie_header(&url).contains("strict_cookie=val"));
}

#[test]
fn test_clear_cookies() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("a=1", &url);
    assert!(!jar.get_cookie_header(&url).is_empty());

    jar.clear();
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn test_set_cookies_from_cdp_preserves_same_site_and_expires() {
    let jar = CookieJar::new();
    let future_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600;
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "sid".to_string(),
        value: "abc".to_string(),
        domain: "example.com".to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: true,
        same_site: "Strict".to_string(),
        expires: Some(future_expiry),
        expires_f64: None,
        host_only: None,
    }]);

    let cookies = jar.get_all_cookies();
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].same_site, "Strict");
    assert_eq!(cookies[0].expires, Some(future_expiry));
}

#[test]
fn test_set_cookies_from_cdp_session_when_expires_none() {
    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "n".to_string(),
        value: "v".to_string(),
        domain: "example.com".to_string(),
        path: "/".to_string(),
        secure: false,
        http_only: false,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);
    let cookies = jar.get_all_cookies();
    assert_eq!(cookies[0].expires, None);
    assert_eq!(cookies[0].same_site, DEFAULT_SAME_SITE);
}

#[test]
fn test_delete_cookies_filtered_path_mismatch_preserves_cookie() {
    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "sid".to_string(),
        value: "v".to_string(),
        domain: "example.com".to_string(),
        path: "/admin".to_string(),
        secure: false,
        http_only: false,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);
    jar.delete_cookies_filtered("sid", "example.com", Some("/other"));
    assert_eq!(jar.get_all_cookies().len(), 1);

    jar.delete_cookies_filtered("sid", "example.com", Some("/admin"));
    assert!(jar.get_all_cookies().is_empty());
}

#[test]
fn test_delete_cookies_filtered_no_path_deletes_regardless() {
    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "sid".to_string(),
        value: "v".to_string(),
        domain: "example.com".to_string(),
        path: "/admin".to_string(),
        secure: false,
        http_only: false,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);
    jar.delete_cookies_filtered("sid", "example.com", None);
    assert!(jar.get_all_cookies().is_empty());
}

#[test]
fn test_set_cookies_from_cdp_expired_does_not_persist() {
    let jar = CookieJar::new();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "old".to_string(),
        value: "v".to_string(),
        domain: "example.com".to_string(),
        path: "/".to_string(),
        secure: false,
        http_only: false,
        same_site: String::new(),
        expires: Some(now - 1),
        expires_f64: None,
        host_only: None,
    }]);
    let url = Url::parse("https://example.com/").unwrap();
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn test_same_name_cookies_with_different_paths_coexist() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("n=a; Path=/", &url);
    jar.set_cookie("n=b; Path=/app", &url);

    let app_url = Url::parse("https://example.com/app/page").unwrap();
    let header = jar.get_cookie_header(&app_url);
    assert!(header.contains("n=a"), "root cookie missing in '{header}'");
    assert!(header.contains("n=b"), "app cookie missing in '{header}'");
}

#[test]
fn test_same_name_same_path_cookie_is_replaced() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("n=a; Path=/app", &url);
    jar.set_cookie("n=b; Path=/app", &url);

    let app_url = Url::parse("https://example.com/app/page").unwrap();
    let header = jar.get_cookie_header(&app_url);
    assert!(header.contains("n=b"));
    assert!(!header.contains("n=a"));
}

#[test]
fn test_max_age_zero_deletes_only_matching_path() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("n=root; Path=/", &url);
    jar.set_cookie("n=app; Path=/app", &url);

    jar.set_cookie("n=gone; Path=/app; Max-Age=0", &url);

    let app_url = Url::parse("https://example.com/app/page").unwrap();
    let header = jar.get_cookie_header(&app_url);
    assert!(header.contains("n=root"), "root-path cookie must survive");
    assert!(!header.contains("n=app"), "app-path cookie must be deleted");
}

#[test]
fn test_expired_update_deletes_existing_cookie() {
    // An expired Set-Cookie is a deletion, not a no-op: previously the old
    // cookie survived because exp<now just returned early.
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/app/login").unwrap();
    jar.set_cookie("s=old", &url);
    let app_url = Url::parse("https://example.com/app/dashboard").unwrap();
    assert!(jar.get_cookie_header(&app_url).contains("s=old"));

    jar.set_cookie("s=new; Expires=Thu, 01 Jan 2020 00:00:00 GMT", &url);
    assert!(jar.get_cookie_header(&app_url).is_empty());
}

#[test]
fn test_default_cookie_path_is_request_directory() {
    assert_eq!(default_cookie_path("/app/login"), "/app");
    assert_eq!(default_cookie_path("/app/"), "/app");
    assert_eq!(default_cookie_path("/"), "/");
    assert_eq!(default_cookie_path("/x"), "/");
    assert_eq!(default_cookie_path(""), "/");

    // Cookie set on /app/login must match /app/dashboard.
    let jar = CookieJar::new();
    let login = Url::parse("https://example.com/app/login").unwrap();
    jar.set_cookie("sess=1", &login);
    let dashboard = Url::parse("https://example.com/app/dashboard").unwrap();
    assert!(jar.get_cookie_header(&dashboard).contains("sess=1"));
}

#[test]
fn test_path_match_requires_slash_boundary() {
    assert!(path_matches("/admin", "/admin"));
    assert!(path_matches("/admin/users", "/admin"));
    assert!(path_matches("/admin/", "/admin/"));
    assert!(!path_matches("/administrator", "/admin"));
    assert!(!path_matches("/api", "/app"));

    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/admin").unwrap();
    jar.set_cookie("a=1; Path=/admin", &url);
    let sibling = Url::parse("https://example.com/administrator").unwrap();
    assert!(
        jar.get_cookie_header(&sibling).is_empty(),
        "Path=/admin must not leak to /administrator"
    );
}

#[test]
fn test_unrelated_domain_attr_falls_back_to_host_only() {
    // RFC 6265 §5.3 step 6: a response from sub.example.com claiming
    // Domain=other.com must be rejected entirely (neither stored for
    // other.com nor for sub.example.com).
    let jar = CookieJar::new();
    let url = Url::parse("https://sub.example.com/").unwrap();
    jar.set_cookie("evil=1; Domain=other.com", &url);

    assert!(
        jar.get_cookie_header(&Url::parse("https://other.com/").unwrap())
            .is_empty()
    );
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn test_host_only_cookie_not_sent_to_subdomain() {
    let jar = CookieJar::new();
    let apex = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("h=1", &apex); // no Domain attr → host-only

    assert!(jar.get_cookie_header(&apex).contains("h=1"));
    let sub = Url::parse("https://www.example.com/").unwrap();
    assert!(
        jar.get_cookie_header(&sub).is_empty(),
        "host-only cookie must not leak to subdomains"
    );
}

#[test]
fn test_samesite_normalized() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("a=1; SameSite=strict", &url);
    let cookies = jar.get_all_cookies();
    assert_eq!(cookies[0].same_site, "Strict");
}

#[test]
fn test_save_load_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cookies.json");

    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("session=abc123; Domain=example.com; Path=/", &url);
    jar.set_cookie("token=xyz; Secure; HttpOnly", &url);

    jar.save_to_file(&path).unwrap();
    assert!(path.exists());

    let jar2 = CookieJar::new();
    let count = jar2.load_from_file(&path).unwrap();
    assert_eq!(count, 2);

    let header = jar2.get_cookie_header(&url);
    assert!(header.contains("session=abc123"));
    assert!(header.contains("token=xyz"));
}

#[test]
fn test_load_nonexistent_file_returns_zero() {
    let jar = CookieJar::new();
    let count = jar
        .load_from_file(std::path::Path::new("/nonexistent/cookies.json"))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn test_domain_matches_subdomain_without_leading_dot() {
    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "session".to_string(),
        value: "abc".to_string(),
        domain: "xiaohongshu.com".to_string(),
        path: "/".to_string(),
        secure: false,
        http_only: true,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);
    let url = Url::parse("https://www.xiaohongshu.com/explore").unwrap();
    let header = jar.get_cookie_header(&url);
    assert!(
        header.contains("session=abc"),
        "Cookie header was: '{}'",
        header
    );
}

#[test]
fn test_cookie_from_file_load_then_send_in_request() {
    // Simulate what happens: load cookies from file → navigate → cookie should be in request
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("cookies.json");

    // Write cookies like we exported from Chrome
    let cookies = serde_json::json!([
        {"name": "a1", "value": "testval", "domain": "xiaohongshu.com", "path": "/", "secure": false, "httpOnly": false},
        {"name": "web_session", "value": "sess123", "domain": "xiaohongshu.com", "path": "/", "secure": false, "httpOnly": true},
    ]);
    std::fs::write(&path, serde_json::to_string(&cookies).unwrap()).unwrap();

    let jar = CookieJar::new();
    let count = jar.load_from_file(&path).unwrap();
    assert_eq!(count, 2, "Should load 2 cookies");

    let url = Url::parse("https://www.xiaohongshu.com/explore").unwrap();
    let header = jar.get_cookie_header(&url);
    assert!(header.contains("a1=testval"), "Missing a1 in: '{}'", header);
    assert!(
        header.contains("web_session=sess123"),
        "Missing web_session in: '{}'",
        header
    );
}

// #69: Expires is untrusted header input — range-check before arithmetic.

#[test]
fn test_parse_http_date_rejects_out_of_range_fields() {
    // An unbounded year turned the accumulation loop into a single-header
    // CPU burn (~10^11 iterations for year 99999999999).
    assert!(parse_http_date("Sat, 01 Jan 99999999999 00:00:00 GMT").is_err());
    // day=0 underflowed `day - 1` into a far-future "permanent" cookie.
    assert!(parse_http_date("Sat, 00 Jan 2030 00:00:00 GMT").is_err());
    assert!(parse_http_date("Sat, 32 Jan 2030 00:00:00 GMT").is_err());
    assert!(parse_http_date("Sat, 01 Jan 2030 99:00:00 GMT").is_err());
    assert!(parse_http_date("Sat, 01 Jan 2030 00:99:00 GMT").is_err());
    assert!(parse_http_date("Sat, 01 Jan 2030 00:00:99 GMT").is_err());
    // Boundaries still parse: the HTTP-date leap second and max year.
    assert!(parse_http_date("Sat, 01 Jan 9999 23:59:60 GMT").is_ok());
    assert!(parse_http_date("Sat, 01 Jan 1601 00:00:00 GMT").is_ok());
}

// #68: IP-literal origins never domain-widen (RFC 6265 §5.1.3).

#[test]
fn test_ip_literal_origin_never_widens_domain() {
    assert_eq!(
        resolve_cookie_domain("192.168.1.100", Some("168.1.100")),
        None,
        "a non-matching Domain attribute on an IP host is rejected (RFC 6265 §5.3 step 6)"
    );
    let (domain, host_only) =
        resolve_cookie_domain("192.168.1.100", Some("192.168.1.100")).unwrap();
    assert_eq!(domain, "192.168.1.100");
    assert!(host_only);

    // Suffix strings must not match across unrelated IPs.
    assert!(!domain_matches("10.168.1.100", "168.1.100"));
    assert!(domain_matches("192.168.1.100", "192.168.1.100"));
    // Regular host suffix matching is unchanged.
    assert!(domain_matches("sub.example.com", "example.com"));
}

#[test]
fn test_cookie_set_on_ip_host_stays_on_that_ip() {
    let jar = CookieJar::new();
    let url = Url::parse("http://192.168.1.100/").unwrap();
    // Invalid Domain attribute on an IP host is rejected; host-only cookie without Domain is stored.
    jar.set_cookie("bad=1; Domain=168.1.100", &url);
    assert!(jar.get_cookie_header(&url).is_empty());

    jar.set_cookie("s=1", &url);
    assert!(jar.get_cookie_header(&url).contains("s=1"));

    let other = Url::parse("http://10.168.1.100/").unwrap();
    assert!(
        jar.get_cookie_header(&other).is_empty(),
        "a host whose string merely ends in the suffix must not receive the cookie"
    );
}

#[test]
fn test_max_age_overflow_and_plus_prefix_rfc6265() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    // Huge positive Max-Age must be persistent (capped to 400 days), not dropped to session.
    jar.set_cookie("pos=1; Max-Age=999999999999999999999999999", &url);
    let pos = jar
        .get_all_cookies()
        .into_iter()
        .find(|c| c.name == "pos")
        .expect("pos stored");
    assert!(
        pos.expires.is_some(),
        "positive Max-Age overflow must remain persistent"
    );

    // Huge negative Max-Age must immediately expire/delete the cookie.
    jar.set_cookie("pos=1; Max-Age=-999999999999999999999999999", &url);
    assert!(
        jar.get_cookie_header(&url).is_empty(),
        "negative Max-Age overflow must delete cookie"
    );

    // Leading '+' is invalid per RFC 6265 §5.2.2 -> treated as session cookie.
    jar.set_cookie("plus=1; Max-Age=+60", &url);
    let plus = jar
        .get_all_cookies()
        .into_iter()
        .find(|c| c.name == "plus")
        .expect("plus stored as session");
    assert!(
        plus.expires.is_none(),
        "Max-Age=+60 must be ignored (session)"
    );
}

// #67: RFC 6265bis §4.1.3 cookie name prefixes, on both write paths.

#[test]
fn test_secure_prefix_requires_secure_attribute() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("__Secure-sid=1", &url);
    jar.set_cookie("__secure-sid=1", &url); // prefix match is case-insensitive
    assert!(
        jar.get_all_cookies().is_empty(),
        "__Secure- without the Secure attribute must be rejected"
    );
    jar.set_cookie("__Secure-sid=1; Secure", &url);
    assert!(jar.get_cookie_header(&url).contains("__Secure-sid=1"));
}

#[test]
fn test_host_prefix_requires_secure_hostonly_root_path() {
    let jar = CookieJar::new();
    let https = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("__Host-sid=1", &https); // missing Secure
    jar.set_cookie("__Host-sid=1; Secure; Domain=example.com", &https); // not host-only
    jar.set_cookie("__Host-sid=1; Secure; Path=/app", &https); // not root path
    assert!(
        jar.get_all_cookies().is_empty(),
        "all three __Host- violations must be rejected"
    );
    jar.set_cookie("__Host-sid=1; Secure; Path=/", &https);
    assert!(jar.get_cookie_header(&https).contains("__Host-sid=1"));
}

// #137 (obscura #1099): the __Host- Path rule reads the *attribute*,
// not the request path — a root URL with no Path attribute derives "/"
// but must not qualify; an explicit Path=/ on a deep URL must be honored.
#[test]
fn test_host_prefix_path_rule_reads_the_attribute_not_the_url() {
    let jar = CookieJar::new();
    let root = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("__Host-sid=1; Secure", &root);
    assert!(
        jar.get_all_cookies().is_empty(),
        "a derived '/' from the request URL is not an explicit Path=/ attribute"
    );
    let deep = Url::parse("https://example.com/a/b").unwrap();
    jar.set_cookie("__Host-sid=1; Secure; Path=/", &deep);
    assert!(
        jar.get_cookie_header(&root).contains("__Host-sid=1"),
        "an explicit Path=/ on a deep-URL response is a valid __Host- cookie"
    );
    let jar2 = CookieJar::new();
    jar2.set_cookie("__Host-sid=1; Secure", &deep); // derives path "/a"
    assert!(jar2.get_all_cookies().is_empty());
}

#[test]
fn test_cookie_prefixes_enforced_on_document_cookie_writes() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie_from_js("__Host-sid=1; Path=/", &url);
    assert!(
        jar.get_cookie_header(&url).is_empty(),
        "page JS must not be able to mint a __Host- cookie itself"
    );
    jar.set_cookie_from_js("__Secure-sid=1; Secure", &url);
    assert!(
        jar.get_cookie_header(&url).contains("__Secure-sid=1"),
        "a valid __Secure- cookie still stores from document.cookie"
    );
}

// obscura#1107: loopback HTTP is a trustworthy origin in Chromium —
// Secure cookies are set, stored and sent over http://localhost (and
// 127.0.0.1 / [::1]), while any other plain-HTTP host stays refused.

#[test]
fn test_secure_cookie_flows_on_loopback_http() {
    let jar = CookieJar::new();
    let local = Url::parse("http://localhost:8080/app").unwrap();
    jar.set_cookie("sess=abc; Secure; Path=/", &local);
    assert!(
        jar.get_cookie_header(&local).contains("sess=abc"),
        "Chrome sends Secure cookies to http://localhost"
    );
    assert!(
        jar.get_js_visible_cookies(&local).contains("sess=abc"),
        "document.cookie on localhost sees it too"
    );

    // The other loopback spellings, including IPv6.
    for raw in ["http://127.0.0.1:3000/", "http://[::1]:3000/"] {
        let url = Url::parse(raw).unwrap();
        jar.set_cookie("k=v; Secure", &url);
        assert!(
            jar.get_cookie_header(&url).contains("k=v"),
            "loopback host {raw} must accept Secure cookies"
        );
    }

    // A Secure cookie stored from https is also SENT to the loopback
    // http form of the same host — Chrome's trust, not the scheme.
    let https_local = Url::parse("https://localhost/").unwrap();
    jar.set_cookie("cross=1; Secure", &https_local);
    let http_local = Url::parse("http://localhost/").unwrap();
    assert!(
        jar.get_cookie_header(&http_local).contains("cross=1"),
        "the trust follows the host, so http://localhost receives it"
    );
}

#[test]
fn test_secure_cookie_prefixes_unlock_on_loopback_http() {
    let jar = CookieJar::new();
    let local = Url::parse("http://dev.localhost/").unwrap();
    jar.set_cookie("__Host-sid=1; Secure; Path=/", &local);
    assert!(
        jar.get_cookie_header(&local).contains("__Host-sid=1"),
        "*.localhost is trustworthy — the prefix unlocks over plain HTTP"
    );
    jar.set_cookie_from_js("__Secure-sid=2; Secure", &local);
    assert!(
        jar.get_js_visible_cookies(&local)
            .contains("__Secure-sid=2"),
        "document.cookie can mint __Secure- on loopback http, as in Chrome"
    );

    // Control: a non-loopback http origin keeps refusing everything.
    let jar2 = CookieJar::new();
    let remote = Url::parse("http://example.com/").unwrap();
    jar2.set_cookie("__Host-sid=1; Secure; Path=/", &remote);
    jar2.set_cookie("plain=1; Secure", &remote);
    assert!(
        jar2.get_all_cookies().is_empty(),
        "plain HTTP on a public host must still refuse Secure cookies entirely"
    );
}

/// #203: the mutation ring answers "who deleted unb/sn" — every accepted
/// write and every expiry-delete lands as a metadata-only row carrying the
/// URL the write rode on and the source path. Rejected writes (bad Domain,
/// prefix violations) stay out: the ring records what the jar actually did.
#[test]
fn cookie_trace_records_http_write_and_expiry_delete() {
    let jar = CookieJar::new();
    let url = Url::parse("https://fxg.example.com/hop2").unwrap();
    jar.set_cookie("unb=REALTOKEN; Domain=example.com; Path=/; Secure", &url);
    // Different (name, domain) pair — a subdomain's host-only copy, the
    // taobao shape where host-only and domain-wide coexist.
    jar.set_cookie("unb=hostcopy; Path=/", &url);

    let trace = jar.cookie_trace();
    assert_eq!(trace.len(), 2, "one row per accepted write");

    let first = &trace[0];
    assert_eq!(first.source, "http");
    assert_eq!(first.request_url, "https://fxg.example.com/hop2");
    assert_eq!(first.name, "unb");
    assert_eq!(first.domain, "example.com");
    assert!(!first.host_only);
    assert!(first.secure);
    assert!(!first.deleted);
    assert!(first.ts_ms > 0, "rows are timestamped for timeline joins");

    let second = &trace[1];
    assert_eq!(second.domain, "fxg.example.com");
    assert!(second.host_only, "no Domain attr = host-anchored row");

    // The deleting write: past Max-Age on the domain-wide pair.
    jar.set_cookie("unb=x; Domain=example.com; Path=/; Max-Age=0", &url);
    let trace = jar.cookie_trace();
    assert_eq!(trace.len(), 3);
    let del = &trace[2];
    assert!(del.deleted, "past expiry is the delete row");
    assert_eq!(del.domain, "example.com");
    assert_eq!(del.source, "http");
    // The host-only copy survived — deletion is (name, domain, path)-scoped.
    assert!(
        jar.get_cookie_header(&url).contains("unb=hostcopy"),
        "delete must not take the host-only sibling down with it"
    );

    // Metadata-only contract: no value key, no value bytes, anywhere.
    let face = serde_json::to_string(&trace).unwrap();
    assert!(!face.contains("value"), "{face}");
    assert!(!face.contains("REALTOKEN"), "{face}");
    assert!(!face.contains("hostcopy"), "{face}");
}

/// The document.cookie write path lands in the ring tagged "js", deletes
/// included — the page's own session-clearing writes are as suspect as any
/// response's.
#[test]
fn cookie_trace_tags_document_cookie_writes_as_js() {
    let jar = CookieJar::new();
    let url = Url::parse("https://fxg.example.com/app").unwrap();
    jar.set_cookie_from_js("sdk_state=1; Path=/", &url);
    jar.set_cookie_from_js("sdk_state=; Path=/; Max-Age=0", &url);

    let trace = jar.cookie_trace();
    assert_eq!(trace.len(), 2);
    assert!(trace.iter().all(|t| t.source == "js"));
    assert!(!trace[0].deleted);
    assert!(trace[1].deleted);
    let face = serde_json::to_string(&trace).unwrap();
    assert!(!face.contains("value"), "{face}");
}

/// Seeded state (import/revival) is the ring's baseline: tagged "import",
/// no response URL. The jar's own load_from_file path must NOT re-trace —
/// a restart would otherwise drown the ring in a full re-seed.
#[test]
fn cookie_trace_tags_import_seeding_and_stays_empty_on_new_jar() {
    let jar = CookieJar::new();
    assert!(jar.cookie_trace().is_empty(), "fresh jar = empty ring");

    jar.set_cookies_from_cdp(vec![CookieInfo {
        name: "sso_passport".to_string(),
        value: "SEEDSECRET".to_string(),
        domain: ".example.com".to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: true,
        same_site: String::new(),
        expires: None,
        expires_f64: None,
        host_only: None,
    }]);
    let trace = jar.cookie_trace();
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].source, "import");
    assert_eq!(trace[0].request_url, "");
    assert_eq!(trace[0].name, "sso_passport");
    let face = serde_json::to_string(&trace).unwrap();
    assert!(!face.contains("SEEDSECRET"), "{face}");
}

/// SameSite send rules (Chrome, Lax-by-default). fetch()/XHR are
/// subresources: Lax and Strict never ride a cross-site hop, None does.
#[test]
fn same_site_send_gate_matches_chrome() {
    let jar = CookieJar::new();
    let u = |s: &str| Url::parse(s).unwrap();
    jar.set_cookie("lax1=v; SameSite=Lax", &u("https://everyhelp.taobao.com/"));
    jar.set_cookie(
        "strict1=v; SameSite=Strict",
        &u("https://everyhelp.taobao.com/"),
    );
    jar.set_cookie(
        "none1=v; SameSite=None; Secure",
        &u("https://everyhelp.taobao.com/"),
    );
    jar.set_cookie("unset1=v", &u("https://everyhelp.taobao.com/"));

    let same = u("https://everyhelp.taobao.com/x");
    let sub_same = SendContext::subresource(false);
    let got = jar.get_cookie_header_for(&same, &sub_same);
    for name in ["lax1", "strict1", "none1", "unset1"] {
        assert!(
            got.contains(&format!("{name}=")),
            "same-site subresource carries {name}: {got}"
        );
    }

    // Same target URL, but the initiating document is another site (say
    // mmstat.com) — cross-site lives in the context, not the target host.
    let sub_cross = SendContext::subresource(true);
    let got = jar.get_cookie_header_for(&same, &sub_cross);
    assert!(!got.contains("lax1") && !got.contains("strict1") && !got.contains("unset1"));
    assert!(
        got.contains("none1="),
        "None rides cross-site subresources: {got}"
    );
}

/// A cross-site top-level GET navigation is the one cross-site shape Lax
/// cookies ride (Chrome's SSO login shape); POST drops them again.
#[test]
fn lax_rides_cross_site_get_navigation_only() {
    let jar = CookieJar::new();
    let u = |s: &str| Url::parse(s).unwrap();
    jar.set_cookie("lax1=v; SameSite=Lax", &u("https://taobao.com/"));
    jar.set_cookie("strict1=v; SameSite=Strict", &u("https://taobao.com/"));

    let cross = u("https://taobao.com/");
    let get_nav = SendContext::navigation(true, true);
    assert!(
        jar.get_cookie_header_for(&cross, &get_nav)
            .contains("lax1=")
    );
    assert!(
        !jar.get_cookie_header_for(&cross, &get_nav)
            .contains("strict1=")
    );

    let post_nav = SendContext::navigation(true, false);
    assert!(
        !jar.get_cookie_header_for(&cross, &post_nav)
            .contains("lax1=")
    );
}

/// SameSite receive rules: a cross-site subresource response cannot set a
/// cookie that isn't `SameSite=None` — not even as an expiry-deletion.
/// `SameSite=None` without Secure is refused in every context.
#[test]
fn same_site_receive_gate_blocks_cross_site_subresource_sets() {
    let jar = CookieJar::new();
    let u = |s: &str| Url::parse(s).unwrap();
    let same_site_origin = u("https://everyhelp.taobao.com/");
    jar.set_cookie("unb=live", &same_site_origin);

    let sub_cross = SendContext::subresource(true);
    jar.set_cookie_in_context(
        "unb=; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        &same_site_origin,
        &sub_cross,
        "http",
    );
    jar.set_cookie_in_context("fresh=1", &same_site_origin, &sub_cross, "http");
    assert!(
        jar.get_cookie_header(&same_site_origin).contains("unb="),
        "a gated set must not act as a deletion"
    );
    assert!(!jar.get_cookie_header(&same_site_origin).contains("fresh"));

    jar.set_cookie_in_context(
        "none1=v; SameSite=None",
        &same_site_origin,
        &sub_cross,
        "http",
    );
    assert!(
        !jar.get_cookie_header(&same_site_origin).contains("none1"),
        "None without Secure is refused in any context"
    );

    jar.set_cookie_in_context(
        "optin=v; SameSite=None; Secure",
        &same_site_origin,
        &sub_cross,
        "http",
    );
    assert!(jar.get_cookie_header(&same_site_origin).contains("optin="));
}

/// #336: a panic while holding the jar's write lock (ops catch_unwind
/// keeps the process alive) poisons it; every later cookie access must
/// still work instead of re-panicking on the poison.
#[test]
fn jar_survives_a_panic_under_its_write_locks() {
    let jar = CookieJar::new();
    let url = Url::parse("https://example.com/").unwrap();
    jar.set_cookie("before=1; Path=/", &url);

    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _cookies = jar.cookies.write().unwrap();
        let _trace = jar.trace.write().unwrap();
        panic!("simulated op panic under the jar locks");
    }));
    assert!(poisoned.is_err());
    assert!(jar.cookies.is_poisoned() && jar.trace.is_poisoned());

    jar.set_cookie("after=2; Path=/", &url);
    jar.set_cookie_from_js("js=3", &url);
    let header = jar.get_cookie_header(&url);
    assert!(header.contains("before=1"), "{header}");
    assert!(header.contains("after=2"), "{header}");
    assert_eq!(jar.get_all_cookies().len(), 3);
    assert!(jar.cookie_trace().iter().any(|t| t.name == "js"));
    jar.delete_cookies_filtered("before", "example.com", None);
    jar.clear();
    assert!(jar.get_cookie_header(&url).is_empty());
}

#[test]
fn round21_psl_supercookie_rejection_max_age_precedence_path_fallback_and_ordering() {
    let jar = CookieJar::new();
    let gh_alice = Url::parse("https://alice.github.io/repo/index.html").unwrap();
    let gh_bob = Url::parse("https://bob.github.io/repo/index.html").unwrap();

    // 1. Public-suffix Domain supercookies (github.io, co.uk, com) are rejected outright.
    jar.set_cookie("super1=evil; Domain=github.io; Path=/", &gh_alice);
    jar.set_cookie("super2=evil; Domain=.io; Path=/", &gh_alice);
    jar.set_cookie_from_js("super3=evil; Domain=github.io; Path=/", &gh_alice);
    assert!(jar.get_cookie_header(&gh_alice).is_empty());
    assert!(jar.get_cookie_header(&gh_bob).is_empty());

    // Exact public-suffix origin ignores Domain and stores host-only.
    let gh_apex = Url::parse("https://github.io/").unwrap();
    jar.set_cookie("apex=ok; Domain=github.io; Path=/", &gh_apex);
    assert_eq!(jar.get_cookie_header(&gh_apex), "apex=ok");
    assert!(jar.get_cookie_header(&gh_alice).is_empty());

    // 2. Max-Age takes strict precedence over Expires even when Expires comes AFTER Max-Age.
    let app_url = Url::parse("https://app.example.com/dir/sub/page").unwrap();
    jar.set_cookie(
        "keep_alive=1; Max-Age=3600; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/",
        &app_url,
    );
    assert!(jar.get_cookie_header(&app_url).contains("keep_alive=1"));

    // Conversely, Max-Age=0 before a far-future Expires still deletes immediately.
    jar.set_cookie(
        "keep_alive=1; Max-Age=0; Expires=Wed, 01 Jan 2099 00:00:00 GMT; Path=/",
        &app_url,
    );
    assert!(!jar.get_cookie_header(&app_url).contains("keep_alive="));

    // 3. Empty or non-'/' Path falls back to default_cookie_path ("/dir/sub").
    jar.set_cookie("rel_path=v1; Path=relative", &app_url);
    jar.set_cookie("empty_path=v2; Path=", &app_url);
    let sibling_in_dir = Url::parse("https://app.example.com/dir/sub/other").unwrap();
    let parent_dir = Url::parse("https://app.example.com/dir/other").unwrap();
    let sub_hdr = jar.get_cookie_header(&sibling_in_dir);
    assert!(sub_hdr.contains("rel_path=v1") && sub_hdr.contains("empty_path=v2"));
    assert!(jar.get_cookie_header(&parent_dir).is_empty());

    // 4. RFC 6265 §5.4 ordering: longer path DESC, then creation_seq ASC (preserved across updates).
    let ord_jar = CookieJar::new();
    let deep = Url::parse("https://example.com/a/b/c").unwrap();
    ord_jar.set_cookie("root_first=1; Path=/", &deep);
    ord_jar.set_cookie("root_second=2; Path=/", &deep);
    ord_jar.set_cookie("mid=3; Path=/a", &deep);
    ord_jar.set_cookie("deep=4; Path=/a/b", &deep);
    // Overwriting root_first must preserve its earlier creation sequence before root_second.
    ord_jar.set_cookie("root_first=updated; Path=/", &deep);

    assert_eq!(
        ord_jar.get_cookie_header(&deep),
        "deep=4; mid=3; root_first=updated; root_second=2"
    );
    assert_eq!(
        ord_jar.get_js_visible_cookies(&deep),
        "deep=4; mid=3; root_first=updated; root_second=2"
    );

    // 5. Pre-1970 Expires dates (e.g. classic cookie-delete header in 1969) must
    //    parse as Unix timestamp 0 (already expired), never a bogus 1970 date.
    assert_eq!(parse_http_date("Wed, 31 Dec 1969 23:59:59 GMT"), Ok(0));
    assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Ok(0));
}

#[test]
fn round36_cookies_reject_ctl_empty_oversize_insecure_js_samesite_none_and_enforce_caps() {
    let jar = CookieJar::new();
    let https = Url::parse("https://example.com/app").unwrap();

    // 1. CTL / CRLF / NUL bytes in name, value, or path are rejected on both HTTP & JS paths.
    for bad in [
        "a=b\r\nX-Evil: 1",
        "a\x00=1",
        "a=1\x7f",
        "a=1; Path=/foo\r\nbar",
        "=",
    ] {
        jar.set_cookie(bad, &https);
        jar.set_cookie_from_js(bad, &https);
    }
    assert!(jar.get_cookie_header(&https).is_empty());

    // 2. SameSite=None without Secure is rejected on document.cookie just like HTTP Set-Cookie.
    jar.set_cookie_from_js("s=1; SameSite=None", &https);
    assert!(jar.get_cookie_header(&https).is_empty());
    jar.set_cookie_from_js("s=1; SameSite=None; Secure", &https);
    assert_eq!(jar.get_cookie_header(&https), "s=1");

    // 3. Oversized single cookie (> 16 KiB) is rejected.
    let huge = format!("big={}", "x".repeat(MAX_COOKIE_PAIR_BYTES + 1));
    jar.set_cookie(&huge, &https);
    jar.set_cookie_from_js(&huge, &https);
    assert_eq!(jar.get_cookie_header(&https), "s=1");

    // 4. Per-domain cookie cap evicts oldest creation_seq entries cleanly.
    let cap_jar = CookieJar::new();
    for i in 0..(MAX_COOKIES_PER_DOMAIN + 25) {
        cap_jar.set_cookie_from_js(&format!("k{i}=v{i}; Path=/"), &https);
    }
    assert!(
        cap_jar.get_all_cookies().len() <= MAX_COOKIES_PER_DOMAIN,
        "per-domain cookie count exceeded cap: {}",
        cap_jar.get_all_cookies().len()
    );
}

#[test]
fn round46_cdp_cookies_reject_ctl_enforce_caps_and_localhost_trustworthy() {
    assert!(is_trustworthy_origin(
        &Url::parse("http://localhost./").unwrap()
    ));
    assert!(is_trustworthy_origin(
        &Url::parse("http://sub.LOCALHOST./").unwrap()
    ));

    let jar = CookieJar::new();
    jar.set_cookies_from_cdp(vec![
        CookieInfo {
            name: "bad\r\n".to_string(),
            value: "1".to_string(),
            domain: "example.com".to_string(),
            path: "/".to_string(),
            secure: false,
            http_only: false,
            same_site: "Lax".to_string(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
        CookieInfo {
            name: "ok".to_string(),
            value: "v\nX-Inject: 1".to_string(),
            domain: "example.com".to_string(),
            path: "/".to_string(),
            secure: false,
            http_only: false,
            same_site: "Lax".to_string(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
    ]);
    assert!(jar.get_all_cookies().is_empty());

    let flood: Vec<CookieInfo> = (0..(MAX_COOKIES_PER_DOMAIN + 30))
        .map(|i| CookieInfo {
            name: format!("c{i}"),
            value: "1".to_string(),
            domain: "flood.example".to_string(),
            path: "/".to_string(),
            secure: false,
            http_only: false,
            same_site: "Lax".to_string(),
            expires: None,
            expires_f64: None,
            host_only: None,
        })
        .collect();
    jar.set_cookies_from_cdp(flood);
    assert!(jar.get_all_cookies().len() <= MAX_COOKIES_PER_DOMAIN);
}

#[test]
fn round60_leave_secure_cookies_alone_host_only_persist_and_path_caps() {
    let jar = CookieJar::new();
    let https_apex = Url::parse("https://victim.example/").unwrap();
    let http_apex = Url::parse("http://victim.example/").unwrap();
    let http_sub = Url::parse("http://sub.victim.example/").unwrap();
    let https_sub = Url::parse("https://sub.victim.example/").unwrap();

    // 1. Leave Secure Cookies Alone (RFC 6265bis §5.7): plain-HTTP overwrite,
    // expiry-delete, and document.cookie must not clobber HTTPS Secure cookies.
    jar.set_cookie("sid=good; Path=/; Secure; HttpOnly", &https_apex);
    jar.set_cookie("sid=evil; Path=/", &http_apex);
    jar.set_cookie("sid=; Path=/; Max-Age=0", &http_apex);
    jar.set_cookie("sid=subevil; Domain=victim.example; Path=/", &http_sub);
    jar.set_cookie_from_js("sid=jsevil; Path=/", &http_apex);
    assert_eq!(jar.get_cookie_header(&https_apex), "sid=good");

    // 2. Host-only cookies (including __Host-) preserve host_only across save/load.
    jar.set_cookie("__Host-tok=secret; Path=/; Secure; HttpOnly", &https_apex);
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("cookies.json");
    jar.save_to_file(&store).unwrap();
    let loaded = CookieJar::new();
    loaded.load_from_file(&store).unwrap();
    assert!(
        loaded
            .get_cookie_header(&https_apex)
            .contains("__Host-tok=secret")
    );
    assert!(
        !loaded.get_cookie_header(&https_sub).contains("__Host-tok"),
        "host-only cookie leaked to subdomain after save/load"
    );

    // 3. CDP import rejects PSL supercookies (including IDN Punycode) and `;`/`=` injection.
    loaded.set_cookies_from_cdp(vec![
        CookieInfo {
            name: "super".into(),
            value: "1".into(),
            domain: "com".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
        CookieInfo {
            name: "idn_super".into(),
            value: "1".into(),
            domain: "xn--55qx5d.cn".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
        CookieInfo {
            name: "inj".into(),
            value: "v; admin=1".into(),
            domain: "victim.example".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
        CookieInfo {
            name: "a=b".into(),
            value: "1".into(),
            domain: "victim.example".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: None,
        },
    ]);
    assert!(
        !loaded
            .get_all_cookies()
            .iter()
            .any(|c| matches!(c.name.as_str(), "super" | "idn_super" | "inj" | "a=b"))
    );

    // 4. Oversized Path (>1024 B) attribute is ignored per RFC 6265bis §5.6 so
    //    the cookie falls back to the bounded default path instead of storing a
    //    multi-KB path; CDP still rejects oversized paths outright.
    let huge_path = format!("/{}", "p".repeat(MAX_COOKIE_PATH_BYTES + 16));
    jar.set_cookie(&format!("bigp=1; Path={huge_path}"), &https_apex);
    jar.set_cookie_from_js(&format!("bigp2=1; Path={huge_path}"), &https_apex);
    for name in ["bigp", "bigp2"] {
        let c = jar
            .get_all_cookies()
            .into_iter()
            .find(|c| c.name == name)
            .expect("cookie stored with default path when oversized Path is ignored");
        assert_eq!(c.path, "/");
        assert!(c.path.len() <= MAX_COOKIE_ATTR_BYTES);
    }
    let cdp_huge = CookieJar::new();
    assert_eq!(
        cdp_huge.set_cookies_from_cdp_checked(vec![CookieInfo {
            name: "bigp_cdp".into(),
            value: "1".into(),
            domain: "victim.example".into(),
            path: huge_path,
            secure: false,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        }]),
        0
    );

    // 5. Plain-HTTP non-Secure flood across subdomains cannot evict HTTPS Secure cookie.
    for i in 0..(MAX_COOKIES_PER_DOMAIN + 40) {
        let u = Url::parse(&format!("http://s{}.victim.example/", i % 10)).unwrap();
        jar.set_cookie(&format!("junk{i}=1; Path=/"), &u);
    }
    assert!(
        jar.get_cookie_header(&https_apex).contains("sid=good"),
        "non-Secure flood evicted Secure cookie"
    );
    assert!(
        jar.get_all_cookies().len() <= MAX_COOKIES_PER_DOMAIN,
        "per-site cap exceeded across subdomains: {}",
        jar.get_all_cookies().len()
    );
}

#[test]
fn round62_secure_cookie_parent_domain_tossing_prefix_and_cdp_hardening() {
    let jar = CookieJar::new();
    let https_app = Url::parse("https://app.victim.example/").unwrap();
    let http_static = Url::parse("http://static.victim.example/").unwrap();

    // 1. Plain-HTTP parent-domain cookie tossing must not shadow HTTPS host-only Secure cookie.
    jar.set_cookie("sid=real_secret; Path=/; Secure; HttpOnly", &https_app);
    jar.set_cookie(
        "sid=attacker_fixed; Domain=victim.example; Path=/admin",
        &http_static,
    );
    let hdr = jar.get_cookie_header(&Url::parse("https://app.victim.example/admin").unwrap());
    assert_eq!(
        hdr, "sid=real_secret",
        "plain-HTTP parent-domain tossing shadowed HTTPS Secure cookie: {hdr}"
    );

    // 2. Explicit Domain=localhost on __Host- rejected; trailing-dot localhost. stays host_only.
    let http_localhost = Url::parse("http://localhost/").unwrap();
    jar.set_cookie(
        "__Host-tok=1; Secure; Path=/; Domain=localhost",
        &http_localhost,
    );
    assert!(
        !jar.get_all_cookies().iter().any(|c| c.name == "__Host-tok"),
        "__Host- with explicit Domain=localhost must be rejected"
    );
    let http_localhost_dot = Url::parse("http://localhost./").unwrap();
    jar.set_cookie("td=1; Domain=localhost.; Path=/", &http_localhost_dot);
    let td = jar
        .get_all_cookies()
        .into_iter()
        .find(|c| c.name == "td")
        .expect("localhost. cookie stored");
    assert_eq!(
        td.host_only,
        Some(true),
        "trailing-dot single-label host must stay host_only"
    );

    // 3. Nameless prefix cookie (=__Host-x=1) rejected.
    jar.set_cookie("=__Host-x=1; Path=/", &http_static);
    assert!(
        !jar.get_all_cookies().iter().any(|c| c.name.is_empty()),
        "nameless __Host- cookie must be rejected"
    );

    // 4. set_cookies_from_cdp_checked rejects SameSite injection, SameSite=None without Secure,
    // and __Host- without Secure/path='/', and delete_cookies_filtered is case-insensitive.
    let accepted = jar.set_cookies_from_cdp_checked(vec![
        CookieInfo {
            name: "bad_ss".into(),
            value: "1".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "Lax; Domain=victim.com\r\nX: 1".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        },
        CookieInfo {
            name: "bad_none".into(),
            value: "1".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: false,
            http_only: false,
            same_site: "None".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        },
        CookieInfo {
            name: "__Host-bad".into(),
            value: "1".into(),
            domain: "example.com".into(),
            path: "/sub".into(),
            secure: true,
            http_only: false,
            same_site: "Lax".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        },
        CookieInfo {
            name: "ok".into(),
            value: "v".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: "Strict".into(),
            expires: None,
            expires_f64: None,
            host_only: Some(true),
        },
    ]);
    assert_eq!(accepted, 1);
    jar.delete_cookies_filtered("ok", "EXAMPLE.COM", Some("/"));
    assert!(!jar.get_all_cookies().iter().any(|c| c.name == "ok"));

    // 5. cookie_header_value preserves valid obs-text non-ASCII cookie values
    //    (RFC 9110) while dropping individual pairs containing control bytes.
    let obs = cookie_header_value("utf8=你好; sid=ascii_ok").expect("obs-text preserved");
    assert_eq!(obs.as_bytes(), "utf8=你好; sid=ascii_ok".as_bytes());
    let sanitized =
        cookie_header_value("bad=a\r\nb; sid=ascii_ok").expect("CTL pair dropped, valid kept");
    assert_eq!(sanitized.to_str().unwrap(), "sid=ascii_ok");
}

#[test]
fn test_rfc6265_flexible_expires_ctl_nameless_and_localhost_domain() {
    let jar = CookieJar::new();
    let root = Url::parse("https://localhost/app").unwrap();
    let sub = Url::parse("https://www1.localhost/app").unwrap();

    // 1. Flexible RFC 6265 §5.1.1 Expires dates (including JS Date.toString() & 2-digit year).
    jar.set_cookie("a=1; Expires=Mon Jan 01 2035 00:00:00 GMT+0000", &root);
    jar.set_cookie("b=2; Expires=01-Jan-35 00:00:00 GMT", &root);
    // Invalid calendar date (Feb 30) is ignored so cookie becomes session cookie rather than expired.
    jar.set_cookie("c=3; Expires=30-Feb-2000 00:00:00 GMT", &root);
    let hdr = jar.get_cookie_header(&root);
    assert!(
        hdr.contains("a=1"),
        "JS Date.toString() Expires accepted: {hdr}"
    );
    assert!(hdr.contains("b=2"), "2-digit year Expires accepted: {hdr}");
    assert!(hdr.contains("c=3"), "invalid Feb 30 Expires ignored: {hdr}");
    // Past flexible Expires deletes existing cookie.
    jar.set_cookie("a=x; Expires=Jan 01 1970 00:00:00 GMT", &root);
    assert!(!jar.get_cookie_header(&root).contains("a=1"));

    // 2. Full-line CTL check rejects control characters anywhere in the Set-Cookie line.
    jar.set_cookie("bad_ctl=1; Path=/\x00x", &root);
    jar.set_cookie("bad_del=1; Max-Age=60\x7f", &root);
    jar.set_cookie_from_js("bad_js=1; Path=/\x0b", &root);
    let hdr2 = jar.get_cookie_header(&root);
    assert!(!hdr2.contains("bad_ctl"));
    assert!(!hdr2.contains("bad_del"));
    assert!(!hdr2.contains("bad_js"));

    // 3. Nameless cookie round-trips without a leading '='.
    jar.set_cookie("justvalue; Path=/", &root);
    let hdr3 = jar.get_cookie_header(&root);
    assert!(
        hdr3.split("; ").any(|p| p == "justvalue"),
        "nameless cookie must serialize without '=': {hdr3}"
    );

    // 4. Domain=localhost scopes across *.localhost while trailing dot remains host-only.
    jar.set_cookie("loc=shared; Domain=localhost; Path=/", &root);
    jar.set_cookie("dot=only; Domain=localhost.; Path=/", &root);
    assert!(jar.get_cookie_header(&sub).contains("loc=shared"));
    assert!(!jar.get_cookie_header(&sub).contains("dot=only"));
    assert!(crate::site::is_same_site(&root, &sub));
}

#[test]
fn test_rfc6265bis_size_limits_and_non_ascii_path() {
    let jar = CookieJar::new();
    let url = Url::parse("https://www.example.com/cookies/size/test.html").unwrap();
    let dir_url = Url::parse("https://www.example.com/cookies/size").unwrap();
    let other_url = Url::parse("https://www.example.com/other").unwrap();

    // 1. 4096-byte name+value boundary (RFC 6265bis §5.6).
    let max_ok = format!("{}={}", "n".repeat(2048), "v".repeat(2048));
    jar.set_cookie(&max_ok, &url);
    assert_eq!(jar.get_cookie_header(&url), max_ok);
    let too_big = format!("{}={}", "n".repeat(2048), "v".repeat(2049));
    jar.set_cookie(&too_big, &url);
    assert_eq!(jar.get_cookie_header(&url), max_ok);
    jar.clear();

    // 2. Attribute >1024 bytes is ignored without discarding prior valid attribute.
    let long_path = format!("/cookies/siz{}", "e".repeat(1024));
    jar.set_cookie(&format!("p1=1; Path=/cookies/size; Path={long_path}"), &url);
    assert_eq!(jar.get_cookie_header(&dir_url), "p1=1");
    assert_eq!(jar.get_cookie_header(&other_url), "");

    let exact_1024_path = format!("/{}", "a".repeat(1023));
    jar.set_cookie(&format!("p3=3; Path={exact_1024_path}"), &url);
    assert!(!jar.get_cookie_header(&url).contains("p3=3"));
    let over_1024_path = format!("/{}", "a".repeat(1024));
    jar.set_cookie(&format!("p4=4; Path={over_1024_path}"), &url);
    assert!(jar.get_cookie_header(&url).contains("p4=4"));

    // Domain >1024 ignored; domain ==1024 honored (and rejected for mismatch).
    jar.set_cookie(
        &format!("d5=5; Domain=example.com; Domain={}.com", "a".repeat(1024)),
        &url,
    );
    assert!(jar.get_cookie_header(&url).contains("d5=5"));
    jar.set_cookie(&format!("d7=7; Domain={}.com", "a".repeat(1020)), &url);
    assert!(!jar.get_cookie_header(&url).contains("d7=7"));
    jar.set_cookie(&format!("d8=8; Domain={}.com", "a".repeat(1021)), &url);
    assert!(jar.get_cookie_header(&url).contains("d8=8"));

    // Negative Max-Age ==1024 expires immediately; >1024 is ignored.
    jar.set_cookie(&format!("m13=13; Max-Age=-{}", "1".repeat(1023)), &url);
    assert!(!jar.get_cookie_header(&url).contains("m13=13"));
    jar.set_cookie(&format!("m14=14; Max-Age=-{}", "1".repeat(1024)), &url);
    assert!(jar.get_cookie_header(&url).contains("m14=14"));

    // 3. Winning non-ASCII Path rejects cookie; losing non-ASCII Path followed by ASCII Path succeeds.
    jar.clear();
    jar.set_cookie("na_win=1; Path=/cookies/size; Path=/cookies/size/中", &url);
    assert_eq!(jar.get_cookie_header(&url), "");
    assert!(jar.get_all_cookies().is_empty());

    jar.set_cookie("na_lose=1; Path=/cookies/size/中; Path=/cookies/size", &url);
    assert_eq!(jar.get_cookie_header(&url), "na_lose=1");

    // Non-ASCII value with ASCII Path is stored and serialized via cookie_header_value.
    jar.set_cookie("na_val=中; Path=/cookies/size", &url);
    let hdr = jar.get_cookie_header(&url);
    assert!(hdr.contains("na_val=中"), "got {hdr}");
    let hv = cookie_header_value(&hdr).expect("obs-text Cookie header value");
    assert_eq!(hv.as_bytes(), hdr.as_bytes());
}

#[test]
fn large_multi_domain_cookie_seed_avoids_quadratic_eviction() {
    let jar = CookieJar::new();
    let mut batch = Vec::with_capacity(2000);
    for d in 0..400usize {
        for c in 0..5usize {
            batch.push(CookieInfo {
                name: format!("k{c}"),
                value: format!("v{d}_{c}"),
                domain: format!("sub{}.shop{d}.example", c % 2),
                path: "/".into(),
                secure: true,
                http_only: true,
                same_site: "Lax".into(),
                expires: None,
                expires_f64: None,
                host_only: Some(false),
            });
        }
    }
    let t0 = std::time::Instant::now();
    let accepted = jar.set_cookies_from_cdp_checked(batch);
    let batch_elapsed = t0.elapsed();
    assert_eq!(accepted, 2000);
    assert_eq!(jar.get_all_cookies().len(), 2000);
    assert!(
        batch_elapsed < std::time::Duration::from_secs(2),
        "2000-cookie batch across 400 domains must avoid O(N^2) eviction (took {batch_elapsed:?})"
    );

    // Follow-up per-cookie writes against a 400+ domain jar must also stay fast
    // and enforce per-site caps accurately across subdomains.
    let t1 = std::time::Instant::now();
    for i in 0..200usize {
        let u = Url::parse(&format!("https://s{}.target.example/", i % 4)).unwrap();
        jar.set_cookie(
            &format!("c{i}=1; Domain=target.example; Path=/; Secure"),
            &u,
        );
    }
    let write_elapsed = t1.elapsed();
    assert!(
        write_elapsed < std::time::Duration::from_secs(2),
        "200 Set-Cookie writes against a populated jar must stay fast (took {write_elapsed:?})"
    );
    assert_eq!(jar.get_all_cookies().len(), 2200);
}

#[test]
fn concurrent_save_to_file_serializes_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cookie-store.json");
    let jar = std::sync::Arc::new(CookieJar::new());
    let u = Url::parse("https://concurrent.example/").unwrap();
    jar.set_cookie("seed=1; Path=/; Secure", &u);

    let mut handles = Vec::new();
    for tid in 0..8usize {
        let jar = jar.clone();
        let path = path.clone();
        handles.push(std::thread::spawn(move || {
            let u = Url::parse("https://concurrent.example/").unwrap();
            for i in 0..15usize {
                jar.set_cookie(&format!("k_{tid}_{i}=v{i}; Path=/; Secure"), &u);
                jar.save_to_file(&path)
                    .expect("concurrent save_to_file must never fail");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let reloaded = CookieJar::new();
    let n = reloaded
        .load_from_file(&path)
        .expect("saved cookie store must be valid JSON");
    assert!(n >= 1, "expected saved cookies, got {n}");
}
