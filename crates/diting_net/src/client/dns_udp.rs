//! Pure-Rust RFC 1035 UDP (+ TCP truncation) DNS resolver used as an automatic
//! fallback on zero-Android Linux environments where Android Bionic's
//! `getaddrinfo()` lacks `/dev/socket/dnsproxyd` (netd) and would otherwise
//! fail or corrupt heap memory under concurrency.
//!
//! Zero external crates, zero `unsafe`: reads `/etc/hosts` and
//! `/etc/resolv.conf`, queries `A` + `AAAA` concurrently over `tokio::net`,
//! follows up to 4 CNAME hops, and upgrades to RFC 1035 TCP when `TC=1`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

const DNS_PORT: u16 = 53;
const QTYPE_A: u16 = 1;
const QTYPE_CNAME: u16 = 5;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;
const MAX_CNAME_HOPS: usize = 4;
const MAX_NAME_POINTER_JUMPS: usize = 16;
const UDP_RECV_BUF: usize = 4096;

static NEXT_TXID: AtomicU16 = AtomicU16::new(0x4242);

/// Returns `true` when DNS lookups should bypass OS `getaddrinfo()` and use
/// this pure-Rust RFC 1035 resolver instead.
///
/// - `DITING_DNS_UDP=1` / `0` explicitly forces it on or off on any OS.
/// - On `target_os = "android"`, automatically activates whenever Android's
///   netd socket (`/dev/socket/dnsproxyd`) is absent (e.g. zero-Android Linux
///   phones running a Bionic-linked binary).
pub fn should_use_udp_fallback() -> bool {
    if let Ok(raw) = std::env::var("DITING_DNS_UDP") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" => return true,
            "0" | "false" | "off" => return false,
            _ => {}
        }
    }
    #[cfg(target_os = "android")]
    {
        !std::path::Path::new("/dev/socket/dnsproxyd").exists()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// Resolve `host` to `SocketAddr`s (port 0) via `/etc/hosts` + RFC 1035 UDP/TCP
/// queries against `/etc/resolv.conf` nameservers within `timeout`.
pub(crate) async fn resolve_host(host: &str, timeout: Duration) -> io::Result<Vec<SocketAddr>> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty hostname",
        ));
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(ip) = unbracketed.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, 0)]);
    }

    let lookup_name = unbracketed.trim_end_matches('.');
    if lookup_name.eq_ignore_ascii_case("localhost") {
        let mut local = lookup_etc_hosts(lookup_name);
        if local.is_empty() {
            local.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
            local.push(IpAddr::V6(Ipv6Addr::LOCALHOST));
        }
        return Ok(local.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect());
    }

    let from_hosts = lookup_etc_hosts(lookup_name);
    if !from_hosts.is_empty() {
        return Ok(from_hosts
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 0))
            .collect());
    }

    let servers = load_nameservers();
    resolve_with_servers(lookup_name, &servers, timeout).await
}

pub(crate) async fn resolve_with_servers(
    host: &str,
    servers: &[SocketAddr],
    timeout: Duration,
) -> io::Result<Vec<SocketAddr>> {
    if servers.is_empty() {
        return Err(io::Error::other("no DNS nameservers configured"));
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let (v4_res, v6_res) = tokio::join!(
        resolve_qtype(host, QTYPE_A, servers, deadline),
        resolve_qtype(host, QTYPE_AAAA, servers, deadline),
    );

    let mut out: Vec<SocketAddr> = Vec::new();
    let mut last_err: Option<io::Error> = None;

    match v4_res {
        Ok(ips) => {
            for ip in ips {
                let sa = SocketAddr::new(ip, 0);
                if !out.contains(&sa) {
                    out.push(sa);
                }
            }
        }
        Err(e) => last_err = Some(e),
    }
    match v6_res {
        Ok(ips) => {
            for ip in ips {
                let sa = SocketAddr::new(ip, 0);
                if !out.contains(&sa) {
                    out.push(sa);
                }
            }
        }
        Err(e) => {
            if last_err.is_none() {
                last_err = Some(e);
            }
        }
    }

    if !out.is_empty() {
        Ok(out)
    } else {
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("DNS returned no A/AAAA records for '{host}'"),
            )
        }))
    }
}

async fn resolve_qtype(
    initial_host: &str,
    qtype: u16,
    servers: &[SocketAddr],
    deadline: tokio::time::Instant,
) -> io::Result<Vec<IpAddr>> {
    let mut current = initial_host.to_string();
    for _ in 0..=MAX_CNAME_HOPS {
        let mut last_err: Option<io::Error> = None;
        let mut parsed: Option<ParsedResponse> = None;

        for (idx, &server) in servers.iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "DNS resolution timed out",
                ));
            }
            let servers_left = (servers.len() - idx) as u32;
            let per_try = (remaining / servers_left).clamp(Duration::from_millis(300), remaining);

            match query_server(&current, qtype, server, per_try).await {
                Ok(resp) => {
                    // NXDOMAIN (3) is authoritative for this name; stop trying other servers.
                    if resp.rcode == 3 {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("DNS NXDOMAIN for '{current}'"),
                        ));
                    }
                    if resp.rcode == 0 {
                        parsed = Some(resp);
                        break;
                    }
                    last_err = Some(io::Error::other(format!(
                        "DNS server {server} returned rcode {}",
                        resp.rcode
                    )));
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        let Some(resp) = parsed else {
            return Err(last_err.unwrap_or_else(|| io::Error::other("DNS query failed")));
        };
        if !resp.addrs.is_empty() {
            return Ok(resp.addrs);
        }
        if let Some(cname) = resp.cname {
            if cname.eq_ignore_ascii_case(&current) {
                break;
            }
            current = cname;
            continue;
        }
        return Ok(Vec::new());
    }
    Ok(Vec::new())
}

async fn query_server(
    host: &str,
    qtype: u16,
    server: SocketAddr,
    timeout: Duration,
) -> io::Result<ParsedResponse> {
    let txid = next_txid();
    let packet = encode_query(txid, host, qtype)?;
    let bind_addr: SocketAddr = match server {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let sock = UdpSocket::bind(bind_addr).await?;
    sock.connect(server).await?;
    sock.send(&packet).await?;

    let mut buf = [0u8; UDP_RECV_BUF];
    let n = tokio::time::timeout(timeout, sock.recv(&mut buf))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS UDP recv timed out"))??;
    let resp = parse_response(&buf[..n], txid, qtype)?;
    if resp.truncated {
        return query_server_tcp(txid, &packet, qtype, server, timeout).await;
    }
    Ok(resp)
}

async fn query_server_tcp(
    txid: u16,
    packet: &[u8],
    qtype: u16,
    server: SocketAddr,
    timeout: Duration,
) -> io::Result<ParsedResponse> {
    let fut = async {
        let mut stream = TcpStream::connect(server).await?;
        let len = u16::try_from(packet.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DNS query too large"))?;
        stream.write_all(&len.to_be_bytes()).await?;
        stream.write_all(packet).await?;

        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).await?;
        let resp_len = u16::from_be_bytes(len_buf) as usize;
        if resp_len < 12 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated TCP DNS response",
            ));
        }
        let mut resp_buf = vec![0u8; resp_len];
        stream.read_exact(&mut resp_buf).await?;
        parse_response(&resp_buf, txid, qtype)
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS TCP query timed out"))?
}

fn next_txid() -> u16 {
    let seq = NEXT_TXID.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() & 0xffff) as u16)
        .unwrap_or(0);
    seq.wrapping_add(nanos).wrapping_mul(251) ^ 0x5a3c
}

fn load_nameservers() -> Vec<SocketAddr> {
    let parsed = std::fs::read_to_string("/etc/resolv.conf")
        .map(|s| parse_resolv_conf(&s))
        .unwrap_or_default();
    if !parsed.is_empty() {
        return parsed;
    }
    vec![
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), DNS_PORT),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), DNS_PORT),
    ]
}

fn parse_resolv_conf(contents: &str) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for line in contents.lines() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        let mut parts = stripped.split_whitespace();
        if parts.next() != Some("nameserver") {
            continue;
        }
        let Some(addr_raw) = parts.next() else {
            continue;
        };
        // Strip IPv6 zone IDs (e.g. `fe80::1%eth0`) that `IpAddr::parse` rejects.
        let addr_clean = addr_raw.split('%').next().unwrap_or(addr_raw);
        if let Ok(ip) = addr_clean.parse::<IpAddr>() {
            let sa = SocketAddr::new(ip, DNS_PORT);
            if !out.contains(&sa) {
                out.push(sa);
            }
        }
    }
    out
}

fn lookup_etc_hosts(host: &str) -> Vec<IpAddr> {
    std::fs::read_to_string("/etc/hosts")
        .map(|s| parse_etc_hosts(&s, host))
        .unwrap_or_default()
}

fn parse_etc_hosts(contents: &str, host: &str) -> Vec<IpAddr> {
    let target = host.trim_end_matches('.');
    let mut out = Vec::new();
    for line in contents.lines() {
        let stripped = line.split('#').next().unwrap_or("").trim();
        if stripped.is_empty() {
            continue;
        }
        let mut parts = stripped.split_whitespace();
        let Some(ip_str) = parts.next() else {
            continue;
        };
        let Ok(ip) = ip_str.parse::<IpAddr>() else {
            continue;
        };
        if parts.any(|alias| alias.trim_end_matches('.').eq_ignore_ascii_case(target))
            && !out.contains(&ip)
        {
            out.push(ip);
        }
    }
    out
}

fn encode_query(txid: u16, host: &str, qtype: u16) -> io::Result<Vec<u8>> {
    let clean = host.trim_end_matches('.');
    if clean.is_empty() || clean.len() > 253 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid DNS hostname length for '{host}'"),
        ));
    }
    let mut buf = Vec::with_capacity(18 + clean.len());
    buf.extend_from_slice(&txid.to_be_bytes());
    buf.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1 standard query
    buf.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    buf.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0

    for label in clean.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid DNS label in '{host}'"),
            ));
        }
        buf.push(bytes.len() as u8);
        buf.extend_from_slice(bytes);
    }
    buf.push(0); // root label
    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&QCLASS_IN.to_be_bytes());
    Ok(buf)
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedResponse {
    rcode: u8,
    truncated: bool,
    addrs: Vec<IpAddr>,
    cname: Option<String>,
}

fn parse_response(buf: &[u8], expected_txid: u16, want_qtype: u16) -> io::Result<ParsedResponse> {
    if buf.len() < 12 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response shorter than 12-byte header",
        ));
    }
    let txid = u16::from_be_bytes([buf[0], buf[1]]);
    if txid != expected_txid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response transaction ID mismatch",
        ));
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    if (flags & 0x8000) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS packet is not a response",
        ));
    }
    let truncated = (flags & 0x0200) != 0;
    let rcode = (flags & 0x000f) as u8;
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;

    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_name(buf, pos)?;
        if pos + 4 > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated DNS question",
            ));
        }
        pos += 4;
    }

    let mut addrs = Vec::new();
    let mut cname = None;

    for _ in 0..ancount {
        pos = skip_name(buf, pos)?;
        if pos + 10 > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated DNS answer header",
            ));
        }
        let rtype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let rclass = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]);
        let rdlen = u16::from_be_bytes([buf[pos + 8], buf[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlen > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated DNS answer rdata",
            ));
        }
        if rclass == QCLASS_IN {
            if rtype == QTYPE_A && want_qtype == QTYPE_A && rdlen == 4 {
                let ip = IpAddr::V4(Ipv4Addr::new(
                    buf[pos],
                    buf[pos + 1],
                    buf[pos + 2],
                    buf[pos + 3],
                ));
                if !addrs.contains(&ip) {
                    addrs.push(ip);
                }
            } else if rtype == QTYPE_AAAA && want_qtype == QTYPE_AAAA && rdlen == 16 {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&buf[pos..pos + 16]);
                let ip = IpAddr::V6(Ipv6Addr::from(octets));
                if !addrs.contains(&ip) {
                    addrs.push(ip);
                }
            } else if rtype == QTYPE_CNAME && cname.is_none() {
                cname = decode_name(buf, pos).ok();
            }
        }
        pos += rdlen;
    }

    Ok(ParsedResponse {
        rcode,
        truncated,
        addrs,
        cname,
    })
}

fn skip_name(buf: &[u8], mut pos: usize) -> io::Result<usize> {
    let mut steps = 0usize;
    loop {
        if pos >= buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS name extends past packet end",
            ));
        }
        let len = buf[pos];
        if len == 0 {
            return Ok(pos + 1);
        }
        if (len & 0xc0) == 0xc0 {
            if pos + 2 > buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated DNS compression pointer",
                ));
            }
            return Ok(pos + 2);
        }
        if (len & 0xc0) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid DNS label tag bits",
            ));
        }
        pos += 1 + (len as usize);
        steps += 1;
        if steps > 128 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS name exceeds maximum label count",
            ));
        }
    }
}

fn decode_name(buf: &[u8], start: usize) -> io::Result<String> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut jumps = 0usize;
    let mut total_len = 0usize;
    loop {
        if pos >= buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS name extends past packet end",
            ));
        }
        let len = buf[pos];
        if len == 0 {
            break;
        }
        if (len & 0xc0) == 0xc0 {
            if pos + 2 > buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated DNS compression pointer",
                ));
            }
            jumps += 1;
            if jumps > MAX_NAME_POINTER_JUMPS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "DNS compression pointer loop",
                ));
            }
            let offset = (((len & 0x3f) as usize) << 8) | (buf[pos + 1] as usize);
            if offset >= buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "DNS compression pointer out of bounds",
                ));
            }
            pos = offset;
            continue;
        }
        if (len & 0xc0) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid DNS label tag bits",
            ));
        }
        let l = len as usize;
        pos += 1;
        if pos + l > buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated DNS label",
            ));
        }
        total_len += l + 1;
        if total_len > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoded DNS name too long",
            ));
        }
        let label = std::str::from_utf8(&buf[pos..pos + l]).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 label in DNS name")
        })?;
        labels.push(label);
        pos += l;
    }
    Ok(labels.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn parses_resolv_conf_and_etc_hosts() {
        let resolv = "\
# comment
search localdomain
nameserver 223.5.5.5 # alidns
nameserver 2001:4860:4860::8888
nameserver fe80::1%wlan0
nameserver 223.5.5.5
nameserver not-an-ip
";
        let ns = parse_resolv_conf(resolv);
        assert_eq!(
            ns,
            vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5)), 53),
                SocketAddr::new(IpAddr::V6("2001:4860:4860::8888".parse().unwrap()), 53),
                SocketAddr::new(IpAddr::V6("fe80::1".parse().unwrap()), 53),
            ]
        );

        let hosts = "\
# local hosts
127.0.0.1 localhost localhost.localdomain
::1       ip6-localhost LOCALHOST
10.0.0.8  baize.lan # dev phone
";
        assert_eq!(
            parse_etc_hosts(hosts, "localhost"),
            vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ]
        );
        assert_eq!(
            parse_etc_hosts(hosts, "BAIZE.LAN."),
            vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))]
        );
    }

    #[test]
    fn encodes_and_parses_a_aaaa_cname_and_rejects_pointer_loops() {
        let q = encode_query(0x1234, "example.com.", QTYPE_A).unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]);
        assert_eq!(&q[12..25], b"\x07example\x03com\x00");
        assert!(encode_query(1, "", QTYPE_A).is_err());
        assert!(encode_query(1, &format!("{}.com", "a".repeat(64)), QTYPE_A).is_err());

        // Build response with CNAME -> target.com and glued A record 93.184.216.34.
        let mut resp = q.clone();
        resp[2] = 0x81; // QR=1, RD=1
        resp[3] = 0x80; // RA=1, RCODE=0
        resp[6] = 0x00;
        resp[7] = 0x02; // ANCOUNT=2
        // Answer 1: pointer to 0x0c, CNAME, rdata = \x06target\xc0\x14 (points to \x03com\x00)
        resp.extend_from_slice(&[0xc0, 0x0c, 0x00, 0x05, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x09]);
        resp.extend_from_slice(b"\x06target\xc0\x14");
        // Answer 2: pointer to CNAME target, A = 93.184.216.34
        resp.extend_from_slice(&[0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04]);
        resp.extend_from_slice(&[93, 184, 216, 34]);

        let parsed = parse_response(&resp, 0x1234, QTYPE_A).unwrap();
        assert_eq!(parsed.rcode, 0);
        assert!(!parsed.truncated);
        assert_eq!(parsed.cname.as_deref(), Some("target.com"));
        assert_eq!(
            parsed.addrs,
            vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]
        );

        // Pointer self-loop must fail cleanly without hanging.
        let loop_buf = [0xc0u8, 0x00];
        assert!(decode_name(&loop_buf, 0).is_err());
    }

    #[tokio::test]
    async fn resolves_over_loopback_udp_and_tcp_truncation_fallback() {
        // Bind ephemeral UDP + TCP sockets on the same loopback port to test both
        // standard UDP answers (A) and TC=1 -> TCP fallback (AAAA).
        let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp_listener.local_addr().unwrap();
        let udp_sock = UdpSocket::bind(addr).await.unwrap();

        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            for _ in 0..2 {
                let (n, peer) = udp_sock.recv_from(&mut buf).await.unwrap();
                let req = &buf[..n];
                let qtype = u16::from_be_bytes([req[n - 4], req[n - 3]]);
                let mut resp = req.to_vec();
                resp[2] = if qtype == QTYPE_AAAA { 0x83 } else { 0x81 }; // TC=1 on AAAA
                resp[3] = 0x80;
                if qtype == QTYPE_A {
                    resp[7] = 1;
                    resp.extend_from_slice(&[
                        0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 198, 51, 100,
                        7,
                    ]);
                }
                udp_sock.send_to(&resp, peer).await.unwrap();
            }
        });

        let tcp_task = tokio::spawn(async move {
            let (mut stream, _) = tcp_listener.accept().await.unwrap();
            let mut len_buf = [0u8; 2];
            stream.read_exact(&mut len_buf).await.unwrap();
            let len = u16::from_be_bytes(len_buf) as usize;
            let mut req = vec![0u8; len];
            stream.read_exact(&mut req).await.unwrap();
            let mut resp = req;
            resp[2] = 0x81;
            resp[3] = 0x80;
            resp[7] = 1;
            resp.extend_from_slice(&[0xc0, 0x0c, 0x00, 0x1c, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x10]);
            resp.extend_from_slice(&Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7).octets());
            let out_len = (resp.len() as u16).to_be_bytes();
            stream.write_all(&out_len).await.unwrap();
            stream.write_all(&resp).await.unwrap();
        });

        let addrs = resolve_with_servers("test.invalid", &[addr], Duration::from_secs(3))
            .await
            .unwrap();
        udp_task.await.unwrap();
        tcp_task.await.unwrap();

        assert!(addrs.contains(&SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)),
            0
        )));
        assert!(addrs.contains(&SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 7)),
            0
        )));
    }
}
