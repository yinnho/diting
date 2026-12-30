//! The client module's tests, split from the module root (ARCHITECTURE.md
//! P2 god-file ratchet).
use super::*;
use std::net::IpAddr;

#[test]
fn derive_client_hints_chrome_version() {
    let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
    let (ch_ua, platform) = derive_client_hints(ua);
    assert!(ch_ua.contains(r#""Chromium";v="145""#));
    assert!(ch_ua.contains(r#""Google Chrome";v="145""#));
    assert_eq!(platform, r#""macOS""#);
}

#[test]
fn derive_client_hints_grease_matches_chromium_algorithm() {
    // Algorithm pins at the majors the fleet has claimed: exact grease
    // name, version, AND order, per Chromium user_agent_utils.cc
    // (seed = major; [grease, Chromium, browser] shuffled by seed % 6).
    // 154 → seed%11=0 → "Not A(Brand" v99, %6=4 → [Chromium, GC, grease].
    let ua154 = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/154.0.0.0 Safari/537.36";
    let (ch_ua, _) = derive_client_hints(ua154);
    assert_eq!(
        ch_ua,
        r#""Chromium";v="154", "Google Chrome";v="154", "Not A(Brand";v="99""#
    );
    // 155 regression pin (earlier fleet major): [GC, Chromium, "Not(A:Brand" v24].
    let ua155 = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
    let (ch_ua, _) = derive_client_hints(ua155);
    assert_eq!(
        ch_ua,
        r#""Google Chrome";v="155", "Chromium";v="155", "Not(A:Brand";v="24""#
    );
    // 145 (the fleet major since 2026-10-20 and our TLS shape's major):
    // "Not:A-Brand" v99, %6=1 → [grease, GC, Chromium] — matches
    // wreq-util's upstream v145 table.
    let ua145 = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
    let (ch_ua, _) = derive_client_hints(ua145);
    assert_eq!(
        ch_ua,
        r#""Not:A-Brand";v="99", "Google Chrome";v="145", "Chromium";v="145""#
    );
}

#[test]
fn derive_client_hints_windows() {
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
    let (ch_ua, platform) = derive_client_hints(ua);
    assert!(ch_ua.contains(r#""Chromium";v="131""#));
    assert_eq!(platform, r#""Windows""#);
}

#[test]
fn derive_client_hints_linux() {
    let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
    let (_, platform) = derive_client_hints(ua);
    assert_eq!(platform, r#""Linux""#);
}

#[test]
fn derive_client_hints_android() {
    let ua = "Mozilla/5.0 (Linux; Android 13; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Mobile Safari/537.36";
    let (_, platform) = derive_client_hints(ua);
    assert_eq!(platform, r#""Android""#);
}

#[test]
fn derive_client_hints_defaults_when_no_version() {
    // No Chrome/ token → the fleet major from chrome-target.
    // 157: seed%11 → "Not-A.Brand", seed%3 → v99, seed%6=1 → grease, GC, Chromium.
    let ua = "Mozilla/5.0 (Macintosh) Gecko Firefox/120.0";
    let (ch_ua, _) = derive_client_hints(ua);
    assert_eq!(
        ch_ua,
        r#""Not-A.Brand";v="99", "Google Chrome";v="157", "Chromium";v="157""#
    );
}

// Env- and flag-sensitive (1f7486c pattern): the lock serializes tests
// that touch the file-access switch; the drop-guard restores both halves
// even on panic so the off-by-default contract can't leak across tests.
use super::policy::file_access_test::file_access_guard;

fn temp_file(name: &str, body: &[u8]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("agx-file-url-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn file_url_for(path: &std::path::Path) -> Url {
    Url::from_file_path(path).unwrap()
}

#[tokio::test]
async fn file_url_gate_is_off_by_default_and_names_the_switch() {
    let _guard = file_access_guard(false);
    let url = Url::parse("file:///definitely/not/here.html").unwrap();
    let NetError::Network(msg) = fetch_file_url(&url).await.unwrap_err() else {
        panic!("expected a Network error for a gated file:// read");
    };
    assert!(msg.contains("--allow-file-access"), "msg: {msg}");
    assert!(msg.contains("DITING_ALLOW_FILE_ACCESS"), "msg: {msg}");
}

#[tokio::test]
async fn file_url_read_with_gate_open_sets_content_type() {
    let _guard = file_access_guard(true);
    let path = temp_file("page.html", b"<html><title>local</title></html>");
    let resp = fetch_file_url(&file_url_for(&path)).await.unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.headers.get("content-type").unwrap(), "text/html");
    assert_eq!(resp.body, b"<html><title>local</title></html>");

    let blob = temp_file("blob.bin", b"\x00\x01");
    let resp = fetch_file_url(&file_url_for(&blob)).await.unwrap();
    assert_eq!(
        resp.headers.get("content-type").unwrap(),
        "application/octet-stream"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&blob);
}

#[tokio::test]
async fn file_url_missing_file_is_a_read_error() {
    let _guard = file_access_guard(true);
    let url = Url::parse("file:///definitely/not/here.html").unwrap();
    let NetError::Network(msg) = fetch_file_url(&url).await.unwrap_err() else {
        panic!("expected a Network error for a missing file");
    };
    assert!(msg.contains("Failed to read file"), "msg: {msg}");
}

#[tokio::test]
async fn file_url_percent_decoding_survives_spaces_and_cjk() {
    let _guard = file_access_guard(true);
    let path = temp_file("a b 世界.html", b"<h1>ok</h1>");
    // Url::from_file_path percent-encodes; the loader must decode back.
    let url = file_url_for(&path);
    assert!(url.as_str().contains("%"), "expected encoding: {url}");
    let resp = fetch_file_url(&url).await.unwrap();
    assert_eq!(resp.body, b"<h1>ok</h1>");
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn file_url_rejects_remote_hosts() {
    let _guard = file_access_guard(true);
    // A file URL with a non-local host must not fall through to a local
    // path read; to_file_path refuses it and so do we.
    let url = Url::parse("file://example.com/etc/passwd").unwrap();
    let NetError::Network(msg) = fetch_file_url(&url).await.unwrap_err() else {
        panic!("expected a Network error for a remote-host file URL");
    };
    assert!(msg.contains("Invalid file URL"), "msg: {msg}");
}

// Env-sensitive: DITING_ALLOW_PRIVATE_NETWORK overrides rejection, so this
// runs under the crate-wide env lock with the variable cleared.
#[tokio::test]
async fn validate_url_ssrf_rules() {
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    for bad in [
        "http://127.0.0.1/",
        "http://127.1.2.3:8080/admin",
        "http://10.0.0.5/",
        "http://192.168.1.1/",
        "http://172.16.0.1/",
        "http://169.254.169.254/latest/meta-data",
        "http://[::1]/",
        "http://localhost:3000/",
    ] {
        let url = Url::parse(bad).unwrap();
        assert!(validate_url(&url, false).is_err(), "{bad} must be rejected");
    }

    for good in [
        "http://example.com/",
        "https://example.com:8443/a?b=c",
        "file:///tmp/x.html",
    ] {
        let url = Url::parse(good).unwrap();
        assert!(validate_url(&url, false).is_ok(), "{good} must be allowed");
    }
    let url = Url::parse("ftp://example.com/").unwrap();
    assert!(validate_url(&url, false).is_err(), "ftp must be rejected");
}

/// Drop-guard fixture for the scoped allow-network knob: clears
/// `DITING_ALLOW_NETWORK` and the CLI list even on panic, so the
/// deny-set-by-default contract can't leak across tests (1f7486c
/// pattern). Hold `ENV_LOCK` while asserting.
struct AllowNetworkGuard;
impl Drop for AllowNetworkGuard {
    fn drop(&mut self) {
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_ALLOW_NETWORK") };
        set_allow_network(None);
    }
}

#[test]
fn parse_scoped_cidrs_bare_ip_and_bounds() {
    use std::str::FromStr;
    let list = parse_scoped_cidrs("10.20.0.0/16, 127.0.0.1, ::1/128, banana, 10.0.0.0/33");
    // "banana" and the /33 are skipped (fail closed), never widened.
    assert_eq!(list.len(), 3, "parsed: {list:?}");
    assert_eq!(
        list[0],
        ScopedCidr {
            net: IpAddr::from_str("10.20.0.0").unwrap(),
            prefix: 16
        }
    );
    assert_eq!(
        list[1],
        ScopedCidr {
            net: IpAddr::from_str("127.0.0.1").unwrap(),
            prefix: 32
        }
    );
    assert_eq!(
        list[2],
        ScopedCidr {
            net: IpAddr::from_str("::1").unwrap(),
            prefix: 128
        }
    );
}

#[test]
fn scoped_allow_network_opens_only_listed_cidrs() {
    use std::str::FromStr;
    let _lock = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = AllowNetworkGuard;
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_NETWORK", "10.20.0.0/16, 127.0.0.1, ::1") };

    let f = |s: &str| is_forbidden_ip(IpAddr::from_str(s).unwrap());
    // Listed ranges open...
    assert!(!f("10.20.3.4"), "10.20.3.4 must pass the /16 entry");
    assert!(!f("127.0.0.1"), "bare-IP entry opens loopback");
    assert!(!f("::1"), "v6 entry opens ::1");
    // ...everything else stays shut, metadata endpoints included...
    assert!(f("10.21.0.1"), "outside the /16 stays forbidden");
    assert!(f("192.168.1.1"), "unlisted RFC1918 stays forbidden");
    assert!(f("169.254.169.254"), "cloud metadata stays closed");
    assert!(f("100.100.100.200"), "CGNAT metadata stays closed");
    // ...and the embedded-IPv4 recursions respect the list at the leaf.
    assert!(!f("::ffff:10.20.3.4"), "mapped allow-listed v4 passes");
    assert!(f("::ffff:169.254.169.254"), "mapped metadata stays closed");
    assert!(
        !f("2002:0a14:0304::"),
        "6to4-wrapped allow-listed v4 passes"
    );
    assert!(f("2002:a9fe:a9fe::"), "6to4-wrapped metadata stays closed");
    assert!(
        !f("64:ff9b::a14:304"),
        "NAT64-wrapped allow-listed v4 passes"
    );
    // Teredo is the deliberate exception: the three-slot check (server,
    // client, XOR-obfuscated client) needs every slot individually
    // allowed, and a 10.20.0.0/16 client obfuscates to a public
    // 245.235.x.y — so the whole form stays blocked. Fail closed.
    assert!(
        f("2001:0:a14:304::"),
        "Teredo stays closed even with the server slot allow-listed"
    );
}

#[test]
fn validate_url_honors_scoped_allow_network() {
    let _lock = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = AllowNetworkGuard;
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_NETWORK", "10.20.0.0/16") };

    let url = Url::parse("http://10.20.3.4:3000/admin").unwrap();
    assert!(
        validate_url(&url, false).is_ok(),
        "listed /16 must pass validate_url without allow-private-network"
    );
    let url = Url::parse("http://169.254.169.254/latest/meta-data").unwrap();
    assert!(
        validate_url(&url, false).is_err(),
        "metadata endpoint stays rejected under a scoped list"
    );
}

#[test]
fn cli_allow_network_flag_and_clear_restore_gate() {
    use std::str::FromStr;
    let _lock = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = AllowNetworkGuard;
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_NETWORK") };

    set_allow_network(Some("10.0.0.0/8"));
    assert!(!is_forbidden_ip(IpAddr::from_str("10.20.3.4").unwrap()));
    set_allow_network(None);
    assert!(is_forbidden_ip(IpAddr::from_str("10.20.3.4").unwrap()));
}

#[test]
fn is_forbidden_ip_covers_mapped_and_unspecified() {
    use std::str::FromStr;
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for bad in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.0.1",
        "172.16.5.4",
        "169.254.169.254",
        "0.0.0.0",
        "255.255.255.255",
        "192.0.2.1", // documentation
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1", // IPv4-mapped
    ] {
        assert!(
            is_forbidden_ip(IpAddr::from_str(bad).unwrap()),
            "{bad} must be forbidden"
        );
    }
    for good in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
        assert!(
            !is_forbidden_ip(IpAddr::from_str(good).unwrap()),
            "{good} must be allowed"
        );
    }
}

#[test]
fn is_forbidden_ip_covers_iana_special_purposes() {
    use std::str::FromStr;
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for bad in [
        "0.0.0.0",
        "0.1.2.3", // 0.0.0.0/8 "this network"
        "100.64.0.1",
        "100.100.100.200", // 100.64.0.0/10 CGNAT (Alibaba metadata)
        "100.127.255.254", // CGNAT upper edge
        "192.0.0.192",     // 192.0.0.0/24 (Oracle)
        "192.31.196.1",
        "192.52.193.1", // AS112
        "192.88.99.1",  // 6to4 relay
        "192.175.48.1", // Portmap
        "198.18.0.1",
        "198.19.255.254", // 198.18.0.0/15 benchmarking
        "224.0.0.1",
        "239.1.1.1", // multicast
        "240.0.0.1",
        "250.1.2.3",   // reserved/future
        "2001:db8::1", // documentation v6
        "100::1",      // discard-only 100::/64
        "ff02::1",
        "ff0e::1", // ff00::/8
    ] {
        assert!(
            is_forbidden_ip(IpAddr::from_str(bad).unwrap()),
            "{bad} must be forbidden"
        );
    }
    // CGNAT lower/upper neighbors stay reachable.
    for good in [
        "100.63.255.254",
        "100.128.0.1",
        "198.17.255.254",
        "198.20.0.1",
        "223.255.255.254",
    ] {
        assert!(
            !is_forbidden_ip(IpAddr::from_str(good).unwrap()),
            "{good} must be allowed"
        );
    }
}

#[test]
fn is_forbidden_ip_unwraps_embedded_ipv4_from_6to4_and_nat64() {
    use std::str::FromStr;
    for bad in [
        // 6to4 2002::/16 wrapping forbidden v4 targets.
        "2002:a9fe:a9fe::", // 169.254.169.254 cloud metadata
        "2002:7f00:1::",    // 127.0.0.1 loopback
        "2002:a00:1::",     // 10.0.0.1 RFC1918
        "2002:6464:64c8::", // 100.100.100.200 Alibaba metadata
        "2002:c0a8:101::",  // 192.168.1.1
        // NAT64 well-known prefix 64:ff9b::/96.
        "64:ff9b::7f00:1",    // 127.0.0.1
        "64:ff9b::a9fe:a9fe", // 169.254.169.254
        "64:ff9b:1::7f00:1",  // local-use 64:ff9b:1::/48 (RFC 8215) → 127.0.0.1
        // IPv4-compatible and mapped re-checked through the v4 deny-set.
        "::127.0.0.1",
        "::ffff:169.254.169.254",
    ] {
        assert!(
            is_forbidden_ip(IpAddr::from_str(bad).unwrap()),
            "{bad} must be forbidden"
        );
    }
    // A 6to4/NAT64 wrapper around a PUBLIC v4 stays allowed — the guard
    // re-checks the embedded address, it does not blanket-ban the prefix.
    for good in ["2002:0808:0808::", /* 8.8.8.8 */ "64:ff9b::808:808"] {
        assert!(
            !is_forbidden_ip(IpAddr::from_str(good).unwrap()),
            "{good} must be allowed"
        );
    }
}

#[test]
fn is_forbidden_ip_unwraps_teredo_embedded_ipv4() {
    use std::str::FromStr;
    for bad in [
        // Client slot XOR-obfuscated with 0xffff (RFC 4380 wire format):
        // 80fe:fefe ^ ffff:ffff = 7f01:0101 = 127.1.1.1.
        "2001:0:4136:e378:8000:63bf:80fe:fefe",
        // Server slot (bits 32-63) is raw attacker bytes too.
        "2001:0:a9fe:a9fe::", // 169.254.169.254 cloud metadata
        "2001:0:7f00:1::",    // 127.0.0.1
        "2001:0:6464:64c8::", // 100.100.100.200 Alibaba metadata
        // Client slot written raw (unobfuscated).
        "2001:0:cf2e:d242::7f00:1",
        // Client slot obfuscated metadata: 5601:5601 ^ ffff = a9fe:a9fe.
        "2001:0:cf2e:d242:eb00:1234:5601:5601",
    ] {
        assert!(
            is_forbidden_ip(IpAddr::from_str(bad).unwrap()),
            "{bad} must be forbidden"
        );
    }
    // A Teredo wrapper with a public v4 in every slot stays allowed —
    // server 65.54.227.120 (real Teredo server), raw client 176.16.33.80,
    // de-obfuscated client 79.239.222.175.
    let good = "2001:0:4136:e378:8000:63bf:b010:2150";
    assert!(
        !is_forbidden_ip(IpAddr::from_str(good).unwrap()),
        "{good} must be allowed"
    );
}

#[test]
fn validate_url_rejects_embedded_ipv6_literal_hosts() {
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

    for bad in [
        "http://[2002:7f00:1::]/",                        // 6to4-wrapped loopback
        "http://[64:ff9b::7f00:1]/",                      // NAT64-wrapped loopback
        "http://[2002:a9fe:a9fe::]/latest/meta-data",     // 6to4-wrapped metadata
        "http://[2001:0:4136:e378:8000:63bf:80fe:fefe]/", // Teredo-obfuscated loopback
    ] {
        let url = Url::parse(bad).unwrap();
        assert!(validate_url(&url, false).is_err(), "{bad} must be rejected");
    }
}

/// Serve a canned 200 response on a NON-loopback local address.
///
/// The transport exempts loopback destinations from env-proxy matching (like
/// Chrome's implicit localhost bypass), so a 127.0.0.1 fixture is blind
/// to exactly the failure these tests pin — the first probe round here
/// reported "env ignored" purely because of that exemption. The LAN
/// address is discovered via a UDP connect (no packet leaves; it only
/// makes the routing table pick an interface).
async fn lan_http_origin(body: &'static str) -> Option<(Url, tokio::task::JoinHandle<()>)> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("8.8.8.8:80").ok()?;
    let ip = probe.local_addr().ok()?.ip();
    if ip.is_loopback() {
        return None;
    }
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.ok()?;
    let addr = listener.local_addr().ok()?;
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 1024];
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
                        .await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    Some((Url::parse(&format!("http://{addr}/")).unwrap(), handle))
}

fn set_dead_standard_proxy_env() {
    for (k, v) in [
        ("HTTP_PROXY", "http://127.0.0.1:1"),
        ("HTTPS_PROXY", "http://127.0.0.1:1"),
        ("ALL_PROXY", "http://127.0.0.1:1"),
        ("http_proxy", "http://127.0.0.1:1"),
        ("https_proxy", "http://127.0.0.1:1"),
        ("all_proxy", "http://127.0.0.1:1"),
    ] {
        unsafe { std::env::set_var(k, v) };
    }
}

fn clear_standard_proxy_env() {
    for k in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        unsafe { std::env::remove_var(k) };
    }
}

/// obscura#491 class: standard proxy env vars must not silently route
/// engine traffic through a proxy the operator never configured in the
/// engine. If they do, a dead HTTP_PROXY takes down every public fetch
/// with an error that never mentions a proxy. Runs under the crate env
/// lock because the env mutation is process-global.
#[allow(clippy::await_holding_lock)] // env guard must span the fixture fetch — that's the serialization
#[tokio::test]
async fn standard_proxy_env_cannot_hijack_engine_clients() {
    let Some((url, origin)) = lan_http_origin("env-proxy-hijack").await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_dead_standard_proxy_env();

    // proxy_url None + private-network allowed (the LAN fixture address is
    // RFC1918): the operator asked for a direct fetch.
    let client = HttpClient::with_full_options(std::sync::Arc::new(CookieJar::new()), None, true);
    let fetched = client.fetch(&url).await;

    clear_standard_proxy_env();
    origin.abort();

    match fetched {
        Ok(resp) => assert_eq!(resp.status, 200, "direct fetch must succeed"),
        Err(e) => panic!("standard proxy env hijacked a proxy-less client: {e:?}"),
    }
}

/// #664 lesson applied to the proxy path: when the configured upstream
/// proxy is unreachable, the error must name the proxy and its knob —
/// the reader should not have to go verbose-logging to learn a proxy is
/// involved at all (the original #491 debugging cost).
#[allow(clippy::await_holding_lock)] // env guard must span the fixture fetch — that's the serialization
#[tokio::test]
async fn dead_upstream_proxy_error_names_the_proxy() {
    let Some((url, origin)) = lan_http_origin("proxy-naming").await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let _guard = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_standard_proxy_env();

    let client = HttpClient::with_options(
        std::sync::Arc::new(CookieJar::new()),
        Some("http://127.0.0.1:1"),
    );
    // The engine's own proxy gate: RFC1918 target needs the opt-in even
    // though the dial actually goes to the dead proxy.
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
    let fetched = client.fetch(&url).await;
    // SAFETY: serialized test-only process env mutation.
    unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };
    origin.abort();

    let err = fetched.expect_err("dialing a dead proxy must fail");
    let msg = format!("{err:?}");
    assert!(
        msg.contains("upstream proxy") && msg.contains("http://127.0.0.1:1"),
        "error must name the unreachable proxy, got: {msg}"
    );
    assert!(
        msg.contains("DITING_PROXY"),
        "error must name the knob, got: {msg}"
    );
}

/// Same LAN placement as [`lan_http_origin`], but the response body is
/// the received request head (one `name: value` line per header). Let's
/// the tests assert exactly what went out on the wire.
async fn header_echo_origin() -> Option<(Url, tokio::task::JoinHandle<()>)> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("8.8.8.8:80").ok()?;
    let ip = probe.local_addr().ok()?.ip();
    if ip.is_loopback() {
        return None;
    }
    let listener = tokio::net::TcpListener::bind((ip, 0)).await.ok()?;
    let addr = listener.local_addr().ok()?;
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    let mut chunk = [0u8; 2048];
                    // Consume the body too, so small POSTs never hit a
                    // reset mid-write on the client side.
                    loop {
                        let n = stream.read(&mut chunk).await?;
                        buf.extend_from_slice(&chunk[..n]);
                        let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
                        if let Some(end) = head_end {
                            let head = String::from_utf8_lossy(&buf[..end]).to_string();
                            let claimed: usize = head
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= end + claimed {
                                break;
                            }
                        }
                        if buf.len() > 64 * 1024 {
                            break;
                        }
                    }
                    Ok::<(), std::io::Error>(())
                })
                .await;
                let head = String::from_utf8_lossy(&buf).to_string();
                let echo: Vec<String> = head
                    .lines()
                    .skip(1)
                    .take_while(|l| !l.is_empty())
                    .map(|l| l.to_ascii_lowercase())
                    .collect();
                let body = echo.join("\n");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    Some((Url::parse(&format!("http://{addr}/")).unwrap(), handle))
}

fn echoed<'a>(echo: &'a str, name: &str) -> Vec<&'a str> {
    echo.lines()
        .filter_map(|l| l.strip_prefix(&format!("{name}:")).map(|v| v.trim()))
        .collect()
}

fn referrer_client() -> HttpClient {
    HttpClient::with_full_options(std::sync::Arc::new(CookieJar::new()), None, true)
}

/// Page-subresource GETs carry the initiating document as Referer
/// (strict-origin-when-cross-origin: same-origin keeps the full URL
/// minus the fragment). Domain-whitelist service APIs reject bare
/// requests — this is the #268 wire contract.
#[tokio::test]
async fn subresource_get_carries_document_referer() {
    let Some((base, server)) = header_echo_origin().await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let doc = format!("{}doc/page.html?a=1#frag", base);
    let target = format!("{}img/pin.png", base);
    let fetched = referrer_client()
        .fetch_subresource(&Url::parse(&target).unwrap(), Some(&doc))
        .await;
    server.abort();

    let resp = fetched.expect("echo fetch must succeed");
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    let want = doc.split('#').next().unwrap().to_string();
    let refs = echoed(&echo, "referer");
    assert_eq!(refs.len(), 1, "exactly one Referer, echo: {echo}");
    assert_eq!(refs[0], want, "fragment must be trimmed, echo: {echo}");
}

/// Non-GET subresource loads carry Origin alongside Referer — same-origin
/// POSTs included (b744b9b fetch()-op semantics).
#[tokio::test]
async fn post_form_carries_origin_and_referer() {
    let Some((base, server)) = header_echo_origin().await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let doc = format!("{}doc/form.html", base);
    let fetched = referrer_client()
        .post_form_with_callbacks(&base, "a=1", None, ResourceType::Fetch, Some(&doc))
        .await;
    server.abort();

    let resp = fetched.expect("echo post must succeed");
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    let origins = echoed(&echo, "origin");
    assert_eq!(origins.len(), 1, "exactly one Origin, echo: {echo}");
    assert_eq!(
        origins[0],
        base.as_str().trim_end_matches('/'),
        "echo: {echo}"
    );
    assert!(!echoed(&echo, "referer").is_empty(), "echo: {echo}");
}

/// setExtraHTTPHeaders-style overrides win over the computed Referer —
/// a tool that pins a header must not be silently re-prefixed.
#[tokio::test]
async fn extra_headers_override_computed_referer() {
    let Some((base, server)) = header_echo_origin().await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let client = referrer_client();
    client
        .set_extra_headers(HashMap::from([(
            "Referer".to_string(),
            "https://override.example/page".to_string(),
        )]))
        .await;
    let doc = format!("{}doc/page.html", base);
    let fetched = client.fetch_subresource(&base.clone(), Some(&doc)).await;
    server.abort();

    let resp = fetched.expect("echo fetch must succeed");
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    let refs = echoed(&echo, "referer");
    assert_eq!(refs.len(), 1, "echo: {echo}");
    assert_eq!(refs[0], "https://override.example/page", "echo: {echo}");
}

/// Direct automation navs (tool-initiated fetch() with no referrer)
/// stay bare — edb1785 semantics preserved by the same code path.
#[tokio::test]
async fn untraced_fetch_stays_bare() {
    let Some((base, server)) = header_echo_origin().await else {
        eprintln!("skip: no non-loopback local address to serve on");
        return;
    };
    let fetched = referrer_client().fetch(&base.clone()).await;
    server.abort();

    let resp = fetched.expect("echo fetch must succeed");
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    assert!(
        echoed(&echo, "referer").is_empty(),
        "tool fetch must not invent a Referer, echo: {echo}"
    );
}

/// Loopback twin of `header_echo_origin`: the response body is the
/// received request head (lowercased `name: value` lines), so a test can
/// assert exactly what went out on the wire. Binds 127.0.0.1 — callers
/// need `allow_private_network: true` on the client, which every test
/// below builds.
async fn loopback_header_echo() -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    let mut chunk = [0u8; 2048];
                    loop {
                        let n = stream.read(&mut chunk).await?;
                        buf.extend_from_slice(&chunk[..n]);
                        let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4);
                        if let Some(end) = head_end {
                            let head = String::from_utf8_lossy(&buf[..end]).to_string();
                            let claimed: usize = head
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= end + claimed {
                                break;
                            }
                        }
                        if buf.len() > 64 * 1024 {
                            break;
                        }
                    }
                    Ok::<(), std::io::Error>(())
                })
                .await;
                let head = String::from_utf8_lossy(&buf).to_string();
                let echo: Vec<String> = head
                    .lines()
                    .skip(1)
                    .take_while(|l| !l.is_empty())
                    .map(|l| l.to_ascii_lowercase())
                    .collect();
                let body = echo.join("\n");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (Url::parse(&format!("http://{addr}/hop")).unwrap(), handle)
}

/// #116: the flag is the gate. A plain (non-stealth) context never sets
/// `rides_stealth`, so the hop answers `None` even against a
/// reachable URL and the caller keeps the plain client exactly as before.
#[tokio::test]
async fn scripted_stealth_hop_none_without_the_flag() {
    let (url, server) = loopback_header_echo().await;
    let client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    let hopped = client
        .scripted_stealth_hop(&Method::GET, &url, None, None, None, true)
        .await;
    server.abort();
    assert!(
        hopped.is_none(),
        "plain-context hop must stay on the plain transport, got: {hopped:?}"
    );
}

/// #116: with the flag set (a stealth context), the scripted hop rides
/// the wreq stack — and the request the server sees carries the client's
/// own identity: the synced UA and the hop's scripted headers, not the
/// transport's stock defaults.
#[tokio::test]
async fn scripted_stealth_hop_routes_flagged_client_with_identity() {
    let (url, server) = loopback_header_echo().await;
    let mut client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    client.rides_stealth = true;
    let persona_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
    *client.user_agent.write().await = persona_ua.to_string();
    let mut headers = std::collections::HashMap::new();
    headers.insert("X-Agx-Probe".to_string(), "stealth-hop".to_string());
    // The op path's hop set carries the fetch()-shaped Fetch-Metadata trio;
    // the wire must carry THESE, not (or duplicated with) the transport's
    // navigation-shaped defaults — sec-fetch-dest: empty on a scripted
    // fetch is what a real browser sends.
    headers.insert("sec-fetch-dest".to_string(), "empty".to_string());
    headers.insert("sec-fetch-mode".to_string(), "cors".to_string());
    headers.insert("sec-fetch-site".to_string(), "same-origin".to_string());
    let hopped = client
        .scripted_stealth_hop(&Method::GET, &url, None, None, Some(&headers), false)
        .await;
    server.abort();
    let resp = hopped
        .expect("flagged hop must produce an attempt")
        .expect("live echo server must answer");
    assert_eq!(resp.status, 200);
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    assert!(
        echoed(&echo, "user-agent")
            .iter()
            .any(|v| v.contains("windows nt 10.0")),
        "the hop must carry the client's synced UA, echo: {echo}"
    );
    assert!(
        echoed(&echo, "x-agx-probe").contains(&"stealth-hop"),
        "the hop must carry the scripted header, echo: {echo}"
    );
    assert_eq!(
        echoed(&echo, "sec-fetch-dest"),
        vec!["empty"],
        "fetch-shaped sec-fetch-dest must reach the wire alone, echo: {echo}"
    );
    assert_eq!(
        echoed(&echo, "sec-fetch-mode"),
        vec!["cors"],
        "fetch-shaped sec-fetch-mode must reach the wire alone, echo: {echo}"
    );
    assert_eq!(
        echoed(&echo, "sec-fetch-site"),
        vec!["same-origin"],
        "fetch-shaped sec-fetch-site must reach the wire alone, echo: {echo}"
    );
}

/// `Some(Err)` — not `None` — is the "tried and failed" answer: the walk
/// uses it to gate plain's own legacy fallback (at most two transports).
#[tokio::test]
async fn scripted_stealth_hop_err_on_closed_port() {
    let mut client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    client.rides_stealth = true;
    // A port that was open a moment ago and is closed now. Not port 1: a
    // browser refuses that one before it connects, which is a different
    // answer (`None`, the gate's) from the transport's.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = Url::parse(&format!("http://127.0.0.1:{port}/dead")).unwrap();
    match client
        .scripted_stealth_hop(&Method::GET, &url, None, None, None, true)
        .await
    {
        Some(Err(_)) => {}
        other => panic!("closed port must be Some(Err), got: {other:?}"),
    }
}

/// #97: the response carries the request's own outbound header snapshot —
/// the set this code built on the builder (defaults + extras + customs,
/// lowercased like `Response.headers`), so the network faces can report
/// what went out without a second round trip. The echo server is the
/// ground truth: every snapshot entry must appear on the wire as-is.
#[tokio::test]
async fn response_carries_request_header_snapshot() {
    let (url, server) = loopback_header_echo().await;
    let client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    let mut extra = std::collections::HashMap::new();
    extra.insert("x-agx-snap".to_string(), "probe-97".to_string());
    client.set_extra_headers(extra).await;
    let resp = client.fetch(&url).await.expect("echo must answer");
    server.abort();
    assert!(
        resp.request_headers.contains_key("user-agent"),
        "snapshot must carry the client's UA: {:?}",
        resp.request_headers
    );
    assert_eq!(
        resp.request_headers.get("x-agx-snap").map(String::as_str),
        Some("probe-97"),
        "context extras ride the snapshot: {:?}",
        resp.request_headers
    );
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    for (k, v) in &resp.request_headers {
        // The echo lowercases the whole line (keys AND values); the snapshot
        // preserves value case — compare case-insensitively.
        assert_eq!(
            echoed(&echo, k),
            vec![v.to_ascii_lowercase()],
            "snapshot entry {k} must match the wire the origin saw, echo: {echo}"
        );
    }
}

/// #203: Fetch-Metadata follows the resource class and the initiator's SITE
/// (registrable domain). Parser-loaded subresources are
/// `dest: style|script` / `mode: no-cors` — never the navigation's
/// `document`/`navigate` pair — and `sec-fetch-site` distinguishes
/// same-origin / same-site (sibling origin, same site: the loopback
/// stand-in is a different port on the same host) / cross-site / none.
#[tokio::test]
async fn fetch_metadata_follows_resource_type_and_site() {
    let (url, server) = loopback_header_echo().await;
    let client = referrer_client();

    let sibling_doc = format!("http://{}:1/doc.html", url.host_str().unwrap());
    let resp = client
        .fetch_with_callbacks(&url, None, ResourceType::Stylesheet, Some(&sibling_doc))
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    assert_eq!(echoed(&echo, "sec-fetch-dest"), vec!["style"], "{echo}");
    assert_eq!(echoed(&echo, "sec-fetch-mode"), vec!["no-cors"], "{echo}");
    assert_eq!(
        echoed(&echo, "sec-fetch-site"),
        vec!["same-site"],
        "sibling-origin stylesheet must self-describe same-site, echo:\n{echo}"
    );
    assert!(
        echoed(&echo, "sec-fetch-user").is_empty(),
        "sec-fetch-user is navigation-only, echo:\n{echo}"
    );
    assert!(
        echoed(&echo, "upgrade-insecure-requests").is_empty(),
        "upgrade-insecure-requests is navigation-only, echo:\n{echo}"
    );
    assert!(
        echoed(&echo, "accept")
            .iter()
            .any(|v| v.starts_with("text/css")),
        "stylesheet Accept is Chrome's text/css shape, echo:\n{echo}"
    );

    let resp = client
        .fetch_with_callbacks(
            &url,
            None,
            ResourceType::Stylesheet,
            Some("http://localhost:9/doc.html"),
        )
        .await
        .unwrap();
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    assert_eq!(
        echoed(&echo, "sec-fetch-site"),
        vec!["cross-site"],
        "localhost vs 127.0.0.1 are distinct sites, echo:\n{echo}"
    );

    let resp = client
        .fetch_with_callbacks(&url, None, ResourceType::Document, None)
        .await
        .unwrap();
    let echo = String::from_utf8_lossy(&resp.body).to_string();
    assert_eq!(echoed(&echo, "sec-fetch-dest"), vec!["document"], "{echo}");
    assert_eq!(echoed(&echo, "sec-fetch-mode"), vec!["navigate"], "{echo}");
    assert_eq!(
        echoed(&echo, "sec-fetch-site"),
        vec!["none"],
        "no referring document = address-bar shape, echo:\n{echo}"
    );
    assert_eq!(echoed(&echo, "sec-fetch-user"), vec!["?1"], "{echo}");
    assert_eq!(
        echoed(&echo, "upgrade-insecure-requests"),
        vec!["1"],
        "{echo}"
    );
    server.abort();
}

/// #309: the `in_flight` counter must survive cancellation. A navigation
/// that swaps realms mid-send drops the page's fetch() future — before
/// the Drop guard the paired fetch_sub never ran on that path, the
/// counter stranded at +1, and both settle fast paths (they require
/// `active_requests() == 0`) stayed dead for the session's remaining
/// life. In the 940-page crawl the leak climbed per session and every
/// settle window burned its full budget.
#[tokio::test]
async fn in_flight_counter_survives_cancelled_send() {
    // A TCP endpoint that accepts and never answers: the send future
    // parks awaiting response headers, the slow-subresource shape.
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind loopback sink");
    let addr = listener.local_addr().unwrap();
    let sink = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream); // hold the socket open, never respond
        }
    });
    let client = referrer_client();
    let url = Url::parse(&format!("http://{addr}/slow.json")).unwrap();

    let mut saw_in_flight = false;
    // Inner block scopes the stack-pinned future so dropping out of the block
    // drops the future mid-send — the realm-swap cancellation shape.
    {
        let mut fut = std::pin::pin!(client.fetch_subresource(&url, None));
        for _ in 0..100 {
            if client.active_requests() >= 1 {
                saw_in_flight = true;
                break;
            }
            tokio::select! {
                _ = fut.as_mut() => panic!("sink never answers; the fetch cannot complete"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
    }
    assert!(
        saw_in_flight,
        "the parked request must register as in flight"
    );
    assert_eq!(
        client.active_requests(),
        0,
        "a cancelled send must return its in-flight count (#309)"
    );
    sink.abort();
}

/// Module scripts are CORS-mode with credentials "same-origin", on both
/// transports: a cross-origin hop carries Origin and no cookies, a
/// same-origin one carries cookies and no Origin; dest/mode match Chrome.
#[tokio::test]
async fn module_script_fetch_is_cors_with_same_origin_credentials() {
    for stealth in [false, true] {
        let (url, server) = loopback_header_echo().await;
        let jar = Arc::new(CookieJar::new());
        jar.set_cookie("sid=1", &url);
        let mut client = HttpClient::with_full_options(jar, None, true);
        client.rides_stealth = stealth;

        let cross = client
            .fetch_with_callbacks(
                &url,
                None,
                ResourceType::ModuleScript,
                Some("http://other.test/app"),
            )
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&cross.body).to_string();
        assert_eq!(
            echoed(&echo, "sec-fetch-mode"),
            vec!["cors"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "sec-fetch-dest"),
            vec!["script"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "origin"),
            vec!["http://other.test"],
            "stealth={stealth}: {echo}"
        );
        assert!(
            echoed(&echo, "cookie").is_empty(),
            "stealth={stealth}: {echo}"
        );

        let same = client
            .fetch_with_callbacks(&url, None, ResourceType::ModuleScript, Some(url.as_str()))
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&same.body).to_string();
        assert!(
            echoed(&echo, "origin").is_empty(),
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "cookie"),
            vec!["sid=1"],
            "stealth={stealth}: {echo}"
        );
        server.abort();
    }
}

#[tokio::test]
async fn cors_script_and_stylesheet_send_origin_and_respect_credentials() {
    for stealth in [false, true] {
        let (url, server) = loopback_header_echo().await;
        let jar = Arc::new(CookieJar::new());
        jar.set_cookie("sid=1", &url);
        let mut client = HttpClient::with_full_options(jar, None, true);
        client.rides_stealth = stealth;
        // Different port on 127.0.0.1 is cross-origin but same-site, so the
        // SameSite cookie gate lets `use-credentials` prove Cookie inclusion
        // while `anonymous` omits it.
        let cross_origin_doc = "http://127.0.0.1:1/app";

        let anon_script = client
            .fetch_with_callbacks(&url, None, ResourceType::CorsScript, Some(cross_origin_doc))
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&anon_script.body).to_string();
        assert_eq!(
            echoed(&echo, "sec-fetch-mode"),
            vec!["cors"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "sec-fetch-dest"),
            vec!["script"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "origin"),
            vec!["http://127.0.0.1:1"],
            "stealth={stealth}: {echo}"
        );
        assert!(
            echoed(&echo, "cookie").is_empty(),
            "stealth={stealth}: {echo}"
        );

        let cred_script = client
            .fetch_with_callbacks(
                &url,
                None,
                ResourceType::CorsScriptCredentials,
                Some(cross_origin_doc),
            )
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&cred_script.body).to_string();
        assert_eq!(
            echoed(&echo, "sec-fetch-mode"),
            vec!["cors"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "origin"),
            vec!["http://127.0.0.1:1"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "cookie"),
            vec!["sid=1"],
            "stealth={stealth}: {echo}"
        );

        let anon_style = client
            .fetch_with_callbacks(
                &url,
                None,
                ResourceType::CorsStylesheet,
                Some(cross_origin_doc),
            )
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&anon_style.body).to_string();
        assert_eq!(
            echoed(&echo, "sec-fetch-mode"),
            vec!["cors"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "sec-fetch-dest"),
            vec!["style"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "origin"),
            vec!["http://127.0.0.1:1"],
            "stealth={stealth}: {echo}"
        );
        assert!(
            echoed(&echo, "cookie").is_empty(),
            "stealth={stealth}: {echo}"
        );

        let cred_style = client
            .fetch_with_callbacks(
                &url,
                None,
                ResourceType::CorsStylesheetCredentials,
                Some(cross_origin_doc),
            )
            .await
            .expect("echo answers");
        let echo = String::from_utf8_lossy(&cred_style.body).to_string();
        assert_eq!(
            echoed(&echo, "origin"),
            vec!["http://127.0.0.1:1"],
            "stealth={stealth}: {echo}"
        );
        assert_eq!(
            echoed(&echo, "cookie"),
            vec!["sid=1"],
            "stealth={stealth}: {echo}"
        );

        server.abort();
    }
}

/// Stealth GET responses with `Vary: Accept-Encoding` must hit the HTTP cache
/// on subsequent stealth fetches and across `clone_fresh_pool()` siblings
/// (sync XHR / Web Worker `importScripts`).
#[tokio::test]
async fn stealth_http_cache_hits_vary_accept_encoding_and_clone_fresh_pool() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits_c = hits_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let n = hits_c.fetch_add(1, Ordering::SeqCst) + 1;
                let body = format!("self.__chunkHit = {n};");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n\
                     Content-Type: application/javascript\r\n\
                     Cache-Control: public, max-age=3600\r\n\
                     Vary: Accept-Encoding\r\n\
                     Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let url = Url::parse(&format!("http://{addr}/assets/framework.chunk.js")).unwrap();
    let mut client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    client.rides_stealth = true;

    let first = client
        .fetch_with_callbacks(&url, None, ResourceType::Script, None)
        .await
        .expect("initial script fetch");
    assert!(!first.from_cache);
    assert_eq!(first.body, b"self.__chunkHit = 1;");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let second = client
        .fetch_with_callbacks(&url, None, ResourceType::Script, None)
        .await
        .expect("cached script fetch");
    assert!(second.from_cache, "Vary: Accept-Encoding must hit cache");
    assert_eq!(second.body, b"self.__chunkHit = 1;");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let sibling = client.clone_fresh_pool();
    let from_sync_worker = sibling
        .scripted_stealth_hop_with_initiator(&Method::GET, &url, None, None, None, None, true)
        .await
        .expect("stealth sibling returns Some")
        .expect("cached scripted hop succeeds");
    assert!(
        from_sync_worker.from_cache,
        "clone_fresh_pool must share parent HTTP cache"
    );
    assert_eq!(from_sync_worker.body, b"self.__chunkHit = 1;");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    server.abort();
}

#[cfg(feature = "stealth")]
#[test]
fn clone_fresh_pool_marks_fresh_pool_for_sync_runtime_isolation() {
    let client = HttpClient::with_full_options(
        Arc::new(CookieJar::new()),
        Some("http://127.0.0.1:8118"),
        true,
    );
    assert!(!client.fresh_pool);
    let sibling = client.clone_fresh_pool();
    assert!(
        sibling.fresh_pool,
        "clone_fresh_pool must opt out of process-global shared pools so sync XHR / importScripts cannot deadlock on a parked runtime's H2 pool"
    );
    assert_eq!(sibling.proxy_url.as_deref(), Some("http://127.0.0.1:8118"));

    let bg = client.clone_for_other_runtime();
    assert!(
        !bg.fresh_pool,
        "clone_for_other_runtime must keep fresh_pool=false so background runtime reuses its own runtime-keyed H2/TLS pools"
    );
    assert!(Arc::ptr_eq(&bg.cookie_jar, &client.cookie_jar));
    assert!(Arc::ptr_eq(&bg.http_cache, &client.http_cache));
    assert_eq!(bg.proxy_url.as_deref(), Some("http://127.0.0.1:8118"));
}

#[tokio::test]
async fn response_body_cap_rejects_oversize_http_and_special_file_urls() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for i in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await;
            if i == 0 {
                let body = vec![b'A'; 4096];
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            } else {
                // Chunked response without Content-Length exceeding the cap.
                let head =
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(head.as_bytes()).await;
                let chunk = format!("400\r\n{}\r\n", "B".repeat(1024));
                for _ in 0..4 {
                    let _ = sock.write_all(chunk.as_bytes()).await;
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
            }
        }
    });

    let raw_client = diting_wire::Client::builder().build().unwrap();
    let url = format!("http://{addr}/big");
    let r1 = raw_client.get(&url).send().await.unwrap();
    let res1 = crate::pipeline::read_response_body_capped(r1, 1024).await;
    assert!(
        matches!(
            res1,
            Err(crate::pipeline::BodyReadError::TooLarge { limit: 1024 })
        ),
        "declared Content-Length > cap must fail fast"
    );

    let r2 = raw_client.get(&url).send().await.unwrap();
    let res2 = crate::pipeline::read_response_body_capped(r2, 1024).await;
    assert!(
        matches!(
            res2,
            Err(crate::pipeline::BodyReadError::TooLarge { limit: 1024 })
        ),
        "chunked stream > cap must fail cleanly"
    );
    server.abort();

    #[cfg(unix)]
    {
        let _guard = super::policy::file_access_test::file_access_guard(true);
        let dev_zero = Url::parse("file:///dev/zero").unwrap();
        let err = super::policy::fetch_file_url(&dev_zero).await.unwrap_err();
        assert!(
            err.to_string().contains("regular file"),
            "unexpected error for /dev/zero: {err}"
        );
    }
}

#[tokio::test]
async fn round40_resolve_redirect_ignores_304_and_stealth_redirect_keeps_identity_headers() {
    use diting_wire::StatusCode;
    use diting_wire::header::{HeaderMap, HeaderValue, LOCATION};

    // 1. 304 Not Modified with a Location header must NOT be followed as an HTTP redirect.
    let base = Url::parse("http://127.0.0.1:8080/resource").unwrap();
    let mut hdrs = HeaderMap::new();
    hdrs.insert(LOCATION, HeaderValue::from_static("/other"));
    let mut redirects = Vec::new();
    let mut hops = Vec::new();
    let res304 = crate::pipeline::resolve_redirect(
        StatusCode::NOT_MODIFIED,
        &hdrs,
        &base,
        true,
        &mut redirects,
        &mut hops,
    )
    .unwrap();
    assert!(res304.is_none(), "304 must not follow Location");
    assert!(redirects.is_empty() && hops.is_empty());

    let res302 = crate::pipeline::resolve_redirect(
        StatusCode::FOUND,
        &hdrs,
        &base,
        true,
        &mut redirects,
        &mut hops,
    )
    .unwrap();
    assert_eq!(
        res302.as_ref().map(|d| d.next_url.as_str()),
        Some("http://127.0.0.1:8080/other")
    );

    // 2. StealthHttpClient hop 2 after a 302 must still send the client's User-Agent
    //    and extra_headers even when hop 1 passed request_headers overriding them.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hop2_headers = Arc::new(tokio::sync::Mutex::new(String::new()));
    let hop2_sink = hop2_headers.clone();
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = tokio::io::AsyncReadExt::read(&mut stream, &mut buf)
                .await
                .unwrap_or(0);
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            if req_text.starts_with("GET /start ") {
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, resp.as_bytes()).await;
            } else {
                *hop2_sink.lock().await = req_text;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, resp.as_bytes()).await;
            }
        }
    });

    let jar = Arc::new(CookieJar::new());
    let sc = crate::StealthHttpClient::with_proxy(jar, None);
    sc.allow_private_network
        .store(true, std::sync::atomic::Ordering::Relaxed);
    sc.set_user_agent("DitingAuditUA/40.0").await;
    let mut extra = HashMap::new();
    extra.insert("X-Audit-Extra".to_string(), "keep-on-hop2".to_string());
    sc.set_extra_headers(extra).await;

    let mut hop1_req_headers = HashMap::new();
    hop1_req_headers.insert("User-Agent".to_string(), "Hop1OverrideUA/1.0".to_string());
    hop1_req_headers.insert("X-Audit-Extra".to_string(), "hop1-only".to_string());
    let start_url = Url::parse(&format!("http://{addr}/start")).unwrap();
    let resp = sc
        .fetch_with_body(
            &start_url,
            None,
            "GET",
            None,
            None,
            Some(&hop1_req_headers),
            false,
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    let captured = hop2_headers.lock().await.to_ascii_lowercase();
    assert!(
        captured.contains("user-agent: ditingauditua/40.0"),
        "hop 2 must restore client User-Agent instead of suppressing it: {captured}"
    );
    assert!(
        captured.contains("x-audit-extra: keep-on-hop2"),
        "hop 2 must restore extra_headers instead of suppressing them: {captured}"
    );
    server.abort();
}

/// Build a tiny (~280-byte) valid RFC 1952 gzip payload that expands to
/// `1 + repeats * 258` zero bytes via fixed-Huffman deflate back-references.
fn build_gzip_zero_bomb(repeats: usize) -> Vec<u8> {
    fn push_lsb(bits: &mut Vec<u8>, val: u32, n: u8) {
        for i in 0..n {
            bits.push(((val >> i) & 1) as u8);
        }
    }
    fn push_msb(bits: &mut Vec<u8>, val: u32, n: u8) {
        for i in (0..n).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    }
    let mut bits: Vec<u8> = Vec::new();
    // BFINAL=1, BTYPE=01 (fixed Huffman)
    push_lsb(&mut bits, 1, 1);
    push_lsb(&mut bits, 1, 2);
    // Literal 0x00: fixed code 00110000 (8 bits MSB-first)
    push_msb(&mut bits, 0b0011_0000, 8);
    // Symbol 285 (length 258): fixed code 11000101 (8 bits MSB-first) + distance 1 (code 00000, 5 bits)
    for _ in 0..repeats {
        push_msb(&mut bits, 0b1100_0101, 8);
        push_msb(&mut bits, 0b00000, 5);
    }
    // End-of-block symbol 256: fixed code 0000000 (7 bits)
    push_msb(&mut bits, 0b000_0000, 7);

    let mut deflate = Vec::with_capacity(bits.len().div_ceil(8));
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for (i, &b) in chunk.iter().enumerate() {
            byte |= b << i;
        }
        deflate.push(byte);
    }

    let total_len = 1 + repeats * 258;
    let mut crc = 0xFFFF_FFFFu32;
    for _ in 0..total_len {
        crc ^= 0;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc ^= 0xFFFF_FFFF;

    let mut gz = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff];
    gz.extend_from_slice(&deflate);
    gz.extend_from_slice(&crc.to_le_bytes());
    gz.extend_from_slice(&(total_len as u32).to_le_bytes());
    gz
}

#[tokio::test]
async fn round56_net_decompression_bomb_ssrf_cors_and_proxy_redaction() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Gzip decompression bomb (~1 KiB compressed -> 258 KiB decompressed)
    //    must fail with TooLarge at a 4 KiB cap instead of buffering everything.
    let bomb = build_gzip_zero_bomb(1000);
    assert!(
        bomb.len() < 2048,
        "bomb payload should be compact on wire: {} bytes",
        bomb.len()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bomb_srv = bomb.clone();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                bomb_srv.len()
            );
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&bomb_srv).await;
        }
    });
    let raw_client = diting_wire::Client::builder().build().unwrap();
    let resp = raw_client
        .get(format!("http://{addr}/bomb"))
        .send()
        .await
        .unwrap();
    let res = crate::pipeline::read_response_body_capped(resp, 4096).await;
    assert!(
        matches!(
            res,
            Err(crate::pipeline::BodyReadError::TooLarge { limit: 4096 })
        ),
        "gzip bomb must trip read_response_body_capped"
    );
    srv.abort();

    // 2. Proxy credential redaction preserves host:port while stripping user:pass.
    assert_eq!(
        crate::pipeline::redact_proxy_url("http://alice:s3cr3t@proxy.corp:8080"),
        "http://***@proxy.corp:8080/"
    );
    assert_eq!(
        crate::pipeline::redact_proxy_url("http://127.0.0.1:1"),
        "http://127.0.0.1:1"
    );
    assert_eq!(
        crate::pipeline::redact_proxy_url("socks5://bob:hunter2@[bad host"),
        "socks5://***@[bad host"
    );

    // 3. Expanded IPv6 SSRF deny-set (site-local, RFC 8215 NAT64, benchmarking, SIIT).
    for forbidden in [
        "fec0::1",
        "64:ff9b:1::101:101",
        "2001:2::1",
        "::ffff:0:127.0.0.1",
        "::ffff:0:169.254.169.254",
    ] {
        assert!(
            super::is_forbidden_base(forbidden.parse().unwrap()),
            "{forbidden} must be forbidden"
        );
    }
    assert!(!super::is_forbidden_base(
        "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()
    ));

    // 4. Typed SsrfBlockedError blocks hedge/failover even in Phase 2.
    let ssrf_err = super::SsrfBlockedError("SSRF blocked: test".into());
    assert!(super::is_ssrf_error(&ssrf_err));
    let backup_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bflag = backup_ran.clone();
    let race_err = crate::hedge::race_or_failover(
        false,
        Some(std::time::Duration::from_millis(10)),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            Err::<(), &'static str>("ssrf-denied")
        },
        move || {
            bflag.store(true, std::sync::atomic::Ordering::SeqCst);
            async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                Ok::<(), &'static str>(())
            }
        },
        |e| *e != "ssrf-denied",
    )
    .await;
    assert_eq!(race_err.unwrap_err(), "ssrf-denied");

    // 5. Cross-origin anonymous CORS subresource:
    //    - Must NOT absorb Set-Cookie into CookieJar.
    //    - Redirect bounce (a -> b -> a) keeps omit_cookies=true and taints Origin to "null".
    let init = Url::parse("https://a.example/page").unwrap();
    let other = Url::parse("https://b.example/mod.js").unwrap();
    let hop1 = super::metadata::cross_origin_cors_hop(
        ResourceType::ModuleScript,
        Some(&init),
        &other,
        false,
        true,
    );
    assert_eq!(hop1, Some(("https://a.example".to_string(), true)));
    let hop2_bounce = super::metadata::cross_origin_cors_hop(
        ResourceType::ModuleScript,
        Some(&init),
        &init,
        true,
        true,
    );
    assert_eq!(hop2_bounce, Some(("null".to_string(), true)));

    let cors_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cors_addr = cors_listener.local_addr().unwrap();
    let cors_srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = cors_listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let resp = "HTTP/1.1 200 OK\r\nSet-Cookie: anon_leak=1; Path=/\r\nContent-Type: application/javascript\r\nContent-Length: 2\r\nConnection: close\r\n\r\n//";
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let jar = Arc::new(CookieJar::new());
    let hc = HttpClient::with_full_options(jar.clone(), None, true);
    let mod_url = Url::parse(&format!("http://{cors_addr}/mod.js")).unwrap();
    let r = hc
        .fetch_with_callbacks(
            &mod_url,
            None,
            ResourceType::ModuleScript,
            Some("https://other.example/"),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(
        jar.get_cookie_header(&mod_url).is_empty(),
        "anonymous cross-origin CORS subresource must not store Set-Cookie"
    );
    cors_srv.abort();

    // 6. Unknown internal __diting_* headers are stripped before the wire.
    assert_eq!(
        super::metadata::extra_header_wire_name("__diting_doc_cache_control", true),
        Some("Cache-Control")
    );
    assert_eq!(
        super::metadata::extra_header_wire_name("__diting_doc_cache_control", false),
        None
    );
    assert_eq!(
        super::metadata::extra_header_wire_name("__diting_secret_flag", true),
        None
    );
    assert_eq!(
        super::metadata::extra_header_wire_name("X-Normal", false),
        Some("X-Normal")
    );
}

#[tokio::test]
async fn round65_scripted_stealth_single_hop_does_not_follow_redirects() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let req = String::from_utf8_lossy(&buf);
            let resp = if req.starts_with("OPTIONS /start") || req.starts_with("GET /start") {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{addr}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
            };
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let mut hc = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    hc.rides_stealth = true;
    let url = Url::parse(&format!("http://{addr}/start")).unwrap();
    let resp = hc
        .scripted_stealth_single_hop_with_initiator(
            &Method::OPTIONS,
            &url,
            Some("https://origin.example/"),
            None,
            None,
            None,
            false,
        )
        .await
        .expect("stealth flag active")
        .expect("single hop must succeed");
    assert_eq!(resp.status, 302);
    assert_eq!(
        resp.header("location"),
        Some(format!("http://{addr}/target").as_str())
    );
    assert!(resp.redirect_hops.is_empty());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "single-hop stealth must not dial redirect target on the wire"
    );
    srv.abort();
}

fn build_deflate_zlib_zero_bomb(repeats: usize) -> Vec<u8> {
    let gz = build_gzip_zero_bomb(repeats);
    // Strip 10-byte RFC 1952 gzip header and 8-byte CRC32+ISIZE trailer to get raw deflate stream.
    let deflate = &gz[10..gz.len() - 8];
    let total_len = 1 + repeats * 258;
    let s1 = 1u32;
    let s2 = (total_len % 65_521) as u32;
    let adler32 = (s2 << 16) | s1;
    let mut out = Vec::with_capacity(2 + deflate.len() + 4);
    out.extend_from_slice(&[0x78, 0x01]);
    out.extend_from_slice(deflate);
    out.extend_from_slice(&adler32.to_be_bytes());
    out
}

fn build_zstd_rle_zero_bomb() -> Vec<u8> {
    // Valid RFC 8878 frame: 17 bytes -> 256 KiB (2 x 128 KiB RLE zero blocks).
    let mut out = Vec::with_capacity(17);
    out.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD]); // Zstd magic
    out.push(0xA0); // FHD: 4-byte FCS + Single_Segment_Flag
    out.extend_from_slice(&(262_144u32).to_le_bytes());
    let blk1 = (131_072u32 << 3) | (1 << 1); // Last=0, Type=RLE(1), Size=128 KiB
    out.extend_from_slice(&blk1.to_le_bytes()[..3]);
    out.push(0x00);
    let blk2 = (131_072u32 << 3) | (1 << 1) | 1; // Last=1, Type=RLE(1), Size=128 KiB
    out.extend_from_slice(&blk2.to_le_bytes()[..3]);
    out.push(0x00);
    out
}

#[tokio::test]
async fn decompression_bombs_deflate_br_zstd_and_content_encoding_chain_cap() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Valid RFC 7932 Brotli frame: 14 bytes -> 256 KiB of zeros.
    const BROTLI_256K_ZERO_BOMB: &[u8] = &[
        0x5f, 0xff, 0xff, 0x83, 0x7f, 0x02, 0x20, 0x1e, 0x0b, 0x04, 0x72, 0xef, 0x07, 0x00,
    ];
    let cases: [(&str, Vec<u8>); 4] = [
        ("gzip", build_gzip_zero_bomb(1000)),
        ("deflate", build_deflate_zlib_zero_bomb(1000)),
        ("br", BROTLI_256K_ZERO_BOMB.to_vec()),
        ("zstd", build_zstd_rle_zero_bomb()),
    ];

    let raw_client = diting_wire::Client::builder().build().unwrap();
    for (enc, payload) in cases {
        assert!(
            payload.len() < 2048,
            "{enc} bomb must be compact on wire ({} bytes)",
            payload.len()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let enc_s = enc.to_string();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Encoding: {enc_s}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
            }
        });
        let resp = raw_client
            .get(format!("http://{addr}/bomb-{enc}"))
            .send()
            .await
            .unwrap();
        let res = crate::pipeline::read_response_body_capped(resp, 4096).await;
        assert!(
            matches!(
                res,
                Err(crate::pipeline::BodyReadError::TooLarge { limit: 4096 })
            ),
            "{enc} decompression bomb must fail cleanly with TooLarge"
        );
        srv.abort();
    }

    // Stacked Content-Encoding chain (> 4 non-identity layers) must fail cleanly before reading body.
    let mut hdrs_ok = HeaderMap::new();
    hdrs_ok.insert(
        diting_wire::header::CONTENT_ENCODING,
        HeaderValue::from_static("gzip, identity, deflate, br, zstd"),
    );
    assert_eq!(
        crate::pipeline::validate_content_encoding_layers(&hdrs_ok),
        Ok(4)
    );
    let mut hdrs_bad = HeaderMap::new();
    hdrs_bad.insert(
        diting_wire::header::CONTENT_ENCODING,
        HeaderValue::from_static("gzip, gzip, gzip, gzip, gzip"),
    );
    assert_eq!(
        crate::pipeline::validate_content_encoding_layers(&hdrs_bad),
        Err(5)
    );

    let chain_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let chain_addr = chain_listener.local_addr().unwrap();
    let chain_srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = chain_listener.accept().await {
            let mut req_buf = [0u8; 1024];
            let _ = sock.read(&mut req_buf).await;
            let resp = "HTTP/1.1 200 OK\r\nContent-Encoding: gzip, gzip, gzip, gzip, gzip\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let resp = raw_client
        .get(format!("http://{chain_addr}/stacked"))
        .send()
        .await
        .unwrap();
    let err = crate::pipeline::read_response_body_capped(resp, 4096).await;
    assert!(
        matches!(
            err,
            Err(crate::pipeline::BodyReadError::ExcessiveContentEncoding { layers: 5, max: 4 })
        ),
        "5 nested Content-Encoding layers must be rejected"
    );
    chain_srv.abort();
}

#[tokio::test]
async fn cross_origin_redirect_strips_credentials_and_caps_hops() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Origin B captures the headers it receives after a cross-origin 302 from Origin A.
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target_listener.local_addr().unwrap();
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let cap_srv = captured.clone();
    let target_srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = target_listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            cap_srv
                .lock()
                .await
                .push(String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase());
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });

    // Origin A (different port = different origin) redirects to Origin B, plus a /loop endpoint.
    let origin_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin_listener.local_addr().unwrap();
    let origin_srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let resp = if req.starts_with("GET /loop") {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{origin_addr}/loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/land\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            };
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let mut extra = HashMap::new();
    extra.insert("Authorization".to_string(), "Bearer top-secret".to_string());
    extra.insert(
        "Proxy-Authorization".to_string(),
        "Basic c2VjcmV0".to_string(),
    );
    extra.insert("Cookie".to_string(), "manual_sid=leakme".to_string());
    extra.insert("X-Keep-Me".to_string(), "ok".to_string());

    // 1. Plain HttpClient
    let hc = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    hc.set_extra_headers(extra.clone()).await;
    let start_url = Url::parse(&format!("http://{origin_addr}/redir")).unwrap();
    let r1 = hc.fetch(&start_url).await.unwrap();
    assert_eq!(r1.status, 200);

    // 2. StealthHttpClient
    let sc = crate::StealthHttpClient::with_proxy(Arc::new(CookieJar::new()), None);
    sc.allow_private_network
        .store(true, std::sync::atomic::Ordering::Relaxed);
    sc.set_extra_headers(extra).await;
    let r2 = sc.fetch(&start_url).await.unwrap();
    assert_eq!(r2.status, 200);

    let reqs = captured.lock().await;
    assert_eq!(reqs.len(), 2);
    for (idx, req_text) in reqs.iter().enumerate() {
        assert!(
            !req_text.contains("authorization:"),
            "client #{idx} leaked Authorization across cross-origin redirect: {req_text}"
        );
        assert!(
            !req_text.contains("proxy-authorization:"),
            "client #{idx} leaked Proxy-Authorization across cross-origin redirect: {req_text}"
        );
        assert!(
            !req_text.contains("manual_sid=leakme"),
            "client #{idx} leaked extra Cookie across cross-origin redirect: {req_text}"
        );
        assert!(
            req_text.contains("x-keep-me: ok"),
            "client #{idx} must keep non-sensitive extra headers: {req_text}"
        );
    }

    // 3. Infinite redirect loop stops at 20 hops with TooManyRedirects.
    let loop_url = Url::parse(&format!("http://{origin_addr}/loop")).unwrap();
    let loop_err = hc.fetch(&loop_url).await.unwrap_err();
    assert!(
        matches!(loop_err, NetError::TooManyRedirects(_)),
        "expected TooManyRedirects, got {loop_err:?}"
    );

    origin_srv.abort();
    target_srv.abort();
}

#[tokio::test]
async fn disable_auto_proxy_blocks_env_proxy_and_survives_clone() {
    let hc = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
    let url = Url::parse("https://sso.jd.com/setCookie").unwrap();
    assert!(!hc.auto_proxy_disabled());
    hc.set_disable_auto_proxy(true);
    assert!(hc.auto_proxy_disabled());
    assert!(
        hc.effective_auto_proxy_url().is_none(),
        "strict direct mode must suppress effective_auto_proxy_url"
    );
    assert!(
        hc.get_auto_proxy_client(&url).await.is_none(),
        "strict direct mode must suppress get_auto_proxy_client"
    );
    let cloned = hc.clone_for_other_runtime();
    assert!(
        cloned.auto_proxy_disabled(),
        "bg-net-rt clone must preserve strict direct mode"
    );
    assert!(cloned.effective_auto_proxy_url().is_none());
    assert!(cloned.get_auto_proxy_client(&url).await.is_none());
}
