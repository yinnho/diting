//! Pure-Rust RFC 1035 UDP (+ TCP truncation) DNS resolver used as an automatic
//! fallback on zero-Android Linux environments where Android Bionic's
//! `getaddrinfo()` lacks `/dev/socket/dnsproxyd` (netd) and would otherwise
//! fail or corrupt heap memory under concurrency.
//!
//! Zero external crates, zero `unsafe`: reads `/etc/hosts` and
//! `/etc/resolv.conf`, queries `A` + `AAAA` concurrently over `tokio::net`,
//! follows up to 4 CNAME hops, and upgrades to RFC 1035 TCP when `TC=1`.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant, SystemTime};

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
const RESOLV_CACHE_TTL: Duration = Duration::from_secs(5);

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
        let mut local = lookup_etc_hosts_async(lookup_name).await;
        if local.is_empty() {
            local.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
            local.push(IpAddr::V6(Ipv6Addr::LOCALHOST));
        }
        return Ok(local.into_iter().map(|ip| SocketAddr::new(ip, 0)).collect());
    }

    let from_hosts = lookup_etc_hosts_async(lookup_name).await;
    if !from_hosts.is_empty() {
        return Ok(from_hosts
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 0))
            .collect());
    }

    let servers = load_nameservers_async().await;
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
            let floor = Duration::from_millis(300).min(remaining);
            let per_try = (remaining / servers_left).clamp(floor, remaining);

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
    let server_deadline = tokio::time::Instant::now() + timeout;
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
    loop {
        let remaining = server_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "DNS UDP recv timed out",
            ));
        }
        let n = tokio::time::timeout(remaining, sock.recv(&mut buf))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS UDP recv timed out"))??;

        // Ignore stray, malformed, or mismatched datagrams until the deadline
        // rather than aborting this server attempt on a single stray packet.
        if n < 12 {
            continue;
        }
        let resp_txid = u16::from_be_bytes([buf[0], buf[1]]);
        let flags = u16::from_be_bytes([buf[2], buf[3]]);
        let is_response = (flags & 0x8000) != 0;
        let opcode = (flags >> 11) & 0x0f;
        if resp_txid != txid || !is_response || opcode != 0 {
            continue;
        }

        // TC=1 (truncated): upgrade to TCP immediately before parsing the
        // potentially mid-RR-truncated UDP body, sharing `server_deadline`
        // so a single server attempt never exceeds `timeout`.
        if (flags & 0x0200) != 0 {
            let tcp_remaining =
                server_deadline.saturating_duration_since(tokio::time::Instant::now());
            if tcp_remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "DNS TCP upgrade timed out",
                ));
            }
            return query_server_tcp(txid, &packet, host, qtype, server, tcp_remaining).await;
        }

        return parse_response(&buf[..n], txid, host, qtype);
    }
}

async fn query_server_tcp(
    txid: u16,
    packet: &[u8],
    expected_qname: &str,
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
        let resp = parse_response(&resp_buf, txid, expected_qname, qtype)?;
        if resp.truncated {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DNS TCP response marked truncated",
            ));
        }
        Ok(resp)
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS TCP query timed out"))?
}

fn next_txid() -> u16 {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut bytes = [0u8; 2];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom")
            && f.read_exact(&mut bytes).is_ok()
        {
            return u16::from_be_bytes(bytes);
        }
    }
    // Fallback (Windows or restricted environments without `/dev/urandom`):
    // `RandomState::new()` seeds SipHash from OS CSPRNG (`BCryptGenRandom` on
    // Windows, `getrandom`/`getentropy` on Unix).
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let seq = NEXT_TXID.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u16(seq);
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    (hasher.finish() & 0xffff) as u16
}

fn default_fallback_nameservers() -> Vec<SocketAddr> {
    vec![
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), DNS_PORT),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), DNS_PORT),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    mtime: SystemTime,
    len: u64,
}

struct ResolvCacheEntry {
    loaded_at: Instant,
    stamp: Option<FileStamp>,
    servers: Vec<SocketAddr>,
}

struct ResolvCache {
    ttl: Duration,
    entry: Mutex<Option<ResolvCacheEntry>>,
}

impl ResolvCache {
    const fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entry: Mutex::new(None),
        }
    }

    async fn load_from(&self, path: &Path) -> Vec<SocketAddr> {
        let (cached_stamp, cached_servers) = {
            let guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.as_ref() {
                if entry.loaded_at.elapsed() < self.ttl {
                    return entry.servers.clone();
                }
                (entry.stamp, Some(entry.servers.clone()))
            } else {
                (None, None)
            }
        };

        let stamp = tokio::fs::metadata(path).await.ok().and_then(|m| {
            let mtime = m.modified().ok()?;
            Some(FileStamp {
                mtime,
                len: m.len(),
            })
        });
        if stamp.is_some()
            && stamp == cached_stamp
            && let Some(servers) = cached_servers
        {
            let mut guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.as_mut() {
                entry.loaded_at = Instant::now();
            }
            return servers;
        }

        let parsed = match tokio::fs::read_to_string(path).await {
            Ok(contents) => parse_resolv_conf_async(&contents).await,
            Err(_) => Vec::new(),
        };
        let servers = if !parsed.is_empty() {
            parsed
        } else {
            default_fallback_nameservers()
        };
        {
            let mut guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ResolvCacheEntry {
                loaded_at: Instant::now(),
                stamp,
                servers: servers.clone(),
            });
        }
        servers
    }
}

static RESOLV_CONF_CACHE: ResolvCache = ResolvCache::new(RESOLV_CACHE_TTL);

async fn load_nameservers_async() -> Vec<SocketAddr> {
    RESOLV_CONF_CACHE
        .load_from(Path::new("/etc/resolv.conf"))
        .await
}

struct HostsCacheEntry {
    loaded_at: Instant,
    stamp: Option<FileStamp>,
    contents: String,
}

static ETC_HOSTS_CACHE: Mutex<Option<HostsCacheEntry>> = Mutex::new(None);

async fn lookup_etc_hosts_async(host: &str) -> Vec<IpAddr> {
    let (cached_stamp, cached_contents) = {
        let guard = ETC_HOSTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.as_ref() {
            if entry.loaded_at.elapsed() < RESOLV_CACHE_TTL {
                return parse_etc_hosts(&entry.contents, host);
            }
            (entry.stamp, Some(entry.contents.clone()))
        } else {
            (None, None)
        }
    };

    let path = Path::new("/etc/hosts");
    let stamp = tokio::fs::metadata(path).await.ok().and_then(|m| {
        let mtime = m.modified().ok()?;
        Some(FileStamp {
            mtime,
            len: m.len(),
        })
    });
    if stamp.is_some()
        && stamp == cached_stamp
        && let Some(contents) = cached_contents
    {
        let mut guard = ETC_HOSTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.as_mut() {
            entry.loaded_at = Instant::now();
        }
        return parse_etc_hosts(&contents, host);
    }

    let contents = tokio::fs::read_to_string(path).await.unwrap_or_default();
    let addrs = parse_etc_hosts(&contents, host);
    {
        let mut guard = ETC_HOSTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(HostsCacheEntry {
            loaded_at: Instant::now(),
            stamp,
            contents,
        });
    }
    addrs
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn is_valid_iface_name(zone: &str) -> bool {
    !zone.is_empty()
        && zone.len() <= 15
        && zone != "."
        && zone != ".."
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

#[cfg(test)]
fn resolve_scope_id_sync(zone: &str) -> Option<u32> {
    if let Ok(id) = zone.parse::<u32>() {
        return (id != 0).then_some(id);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if is_valid_iface_name(zone) {
        let path = format!("/sys/class/net/{zone}/ifindex");
        if let Ok(raw) = std::fs::read_to_string(&path)
            && let Ok(id) = raw.trim().parse::<u32>()
            && id != 0
        {
            return Some(id);
        }
    }
    None
}

async fn parse_resolv_conf_async(contents: &str) -> Vec<SocketAddr> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut iface_ids = std::collections::HashMap::<String, u32>::new();
        for line in contents.lines() {
            let stripped = line.split(['#', ';']).next().unwrap_or("").trim();
            let mut parts = stripped.split_whitespace();
            if parts.next() != Some("nameserver") {
                continue;
            }
            if let Some(addr_raw) = parts.next()
                && let Some((_, zone)) = addr_raw.split_once('%')
                && !zone.contains('%')
                && zone.parse::<u32>().is_err()
                && is_valid_iface_name(zone)
                && !iface_ids.contains_key(zone)
            {
                let path = format!("/sys/class/net/{zone}/ifindex");
                if let Ok(raw) = tokio::fs::read_to_string(&path).await
                    && let Ok(id) = raw.trim().parse::<u32>()
                    && id != 0
                {
                    iface_ids.insert(zone.to_string(), id);
                }
            }
        }
        parse_resolv_conf_with(contents, |zone| {
            zone.parse::<u32>()
                .ok()
                .filter(|&id| id != 0)
                .or_else(|| iface_ids.get(zone).copied())
        })
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        parse_resolv_conf_with(contents, |zone| {
            zone.parse::<u32>().ok().filter(|&id| id != 0)
        })
    }
}

#[cfg(test)]
fn parse_resolv_conf(contents: &str) -> Vec<SocketAddr> {
    parse_resolv_conf_with(contents, resolve_scope_id_sync)
}

fn parse_resolv_conf_with(
    contents: &str,
    mut resolve_scope: impl FnMut(&str) -> Option<u32>,
) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for line in contents.lines() {
        // resolv.conf(5): both `#` and `;` introduce comments.
        let stripped = line.split(['#', ';']).next().unwrap_or("").trim();
        let mut parts = stripped.split_whitespace();
        if parts.next() != Some("nameserver") {
            continue;
        }
        let Some(addr_raw) = parts.next() else {
            continue;
        };
        if let Some(sa) = parse_resolv_conf_addr(addr_raw, &mut resolve_scope)
            && !out.contains(&sa)
        {
            out.push(sa);
        }
    }
    out
}

fn parse_resolv_conf_addr(
    addr_raw: &str,
    mut resolve_scope: impl FnMut(&str) -> Option<u32>,
) -> Option<SocketAddr> {
    if let Some((ip_part, zone)) = addr_raw.split_once('%') {
        if zone.is_empty() || zone.contains('%') {
            return None;
        }
        let v6 = ip_part.parse::<Ipv6Addr>().ok()?;
        if v6.is_unicast_link_local() {
            // Link-local IPv6 requires a non-zero scope_id; dropping `%zone`
            // to 0 would always fail `connect()` with EINVAL.
            let scope_id = resolve_scope(zone).filter(|&id| id != 0)?;
            return Some(SocketAddr::V6(SocketAddrV6::new(v6, DNS_PORT, 0, scope_id)));
        }
        // Non-link-local IPv6 addresses have global/site scope (RFC 4007) and
        // must not inherit an arbitrary host interface index as `sin6_scope_id`.
        return Some(SocketAddr::V6(SocketAddrV6::new(v6, DNS_PORT, 0, 0)));
    }
    let ip = addr_raw.parse::<IpAddr>().ok()?;
    Some(SocketAddr::new(ip, DNS_PORT))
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

fn parse_response(
    buf: &[u8],
    expected_txid: u16,
    expected_qname: &str,
    want_qtype: u16,
) -> io::Result<ParsedResponse> {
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
    if ((flags >> 11) & 0x0f) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response unexpected OPCODE",
        ));
    }
    let truncated = (flags & 0x0200) != 0;
    let rcode = (flags & 0x000f) as u8;
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    let ancount = u16::from_be_bytes([buf[6], buf[7]]) as usize;
    if qdcount != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response must have QDCOUNT == 1",
        ));
    }

    let expected_norm = expected_qname.trim_end_matches('.');
    let mut pos = 12usize;
    let qname = decode_name(buf, pos)?;
    pos = skip_name(buf, pos)?;
    if pos + 4 > buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated DNS question",
        ));
    }
    let resp_qtype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
    let resp_qclass = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]);
    pos += 4;
    if !qname
        .trim_end_matches('.')
        .eq_ignore_ascii_case(expected_norm)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response QNAME mismatch",
        ));
    }
    if resp_qtype != want_qtype {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response QTYPE mismatch",
        ));
    }
    if resp_qclass != QCLASS_IN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DNS response QCLASS mismatch",
        ));
    }

    let mut cnames: Vec<(String, String)> = Vec::new();
    let mut addr_rrs: Vec<(String, IpAddr)> = Vec::new();

    for _ in 0..ancount {
        let owner = decode_name(buf, pos)?;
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
            let owner_norm = owner.trim_end_matches('.').to_string();
            if rtype == QTYPE_A && want_qtype == QTYPE_A && rdlen == 4 {
                let ip = IpAddr::V4(Ipv4Addr::new(
                    buf[pos],
                    buf[pos + 1],
                    buf[pos + 2],
                    buf[pos + 3],
                ));
                addr_rrs.push((owner_norm, ip));
            } else if rtype == QTYPE_AAAA && want_qtype == QTYPE_AAAA && rdlen == 16 {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&buf[pos..pos + 16]);
                let ip = IpAddr::V6(Ipv6Addr::from(octets));
                addr_rrs.push((owner_norm, ip));
            } else if rtype == QTYPE_CNAME
                && let Ok(end) = skip_name(buf, pos)
                && end <= pos + rdlen
                && let Ok(target) = decode_name(buf, pos)
            {
                let target_norm = target.trim_end_matches('.').to_string();
                if !target_norm.is_empty() {
                    cnames.push((owner_norm, target_norm));
                }
            }
        }
        pos += rdlen;
    }

    // Walk only the CNAME chain anchored at `expected_qname` so unrelated
    // cross-name Answer RRs cannot poison resolution.
    let mut active_name = expected_norm.to_string();
    let mut visited = vec![active_name.to_ascii_lowercase()];
    let mut cname: Option<String> = None;
    for _ in 0..MAX_CNAME_HOPS {
        let next = cnames.iter().find_map(|(owner, target)| {
            owner
                .eq_ignore_ascii_case(&active_name)
                .then(|| target.clone())
        });
        let Some(target) = next else {
            break;
        };
        let target_lower = target.to_ascii_lowercase();
        if visited.contains(&target_lower) {
            break;
        }
        visited.push(target_lower);
        active_name = target.clone();
        cname = Some(target);
    }

    let mut addrs = Vec::new();
    for (owner, ip) in addr_rrs {
        if owner.eq_ignore_ascii_case(&active_name) && !addrs.contains(&ip) {
            addrs.push(ip);
        }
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
# hash comment
; semicolon comment
search localdomain
nameserver 223.5.5.5 # alidns
nameserver 114.114.114.114 ; inline semicolon comment
nameserver 2001:4860:4860::8888
nameserver 2001:4860:4860::8844%eth0
nameserver fe80::1%7
nameserver fe80::1%nonexistent_iface_xyz
nameserver 1.2.3.4%eth0
nameserver fe80::1%
nameserver fe80::1%eth0%extra
nameserver fe80::1%0
nameserver 223.5.5.5
nameserver not-an-ip
";
        let ns = parse_resolv_conf(resolv);
        assert_eq!(
            ns,
            vec![
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5)), 53),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(114, 114, 114, 114)), 53),
                SocketAddr::new(IpAddr::V6("2001:4860:4860::8888".parse().unwrap()), 53),
                SocketAddr::new(IpAddr::V6("2001:4860:4860::8844".parse().unwrap()), 53),
                SocketAddr::V6(SocketAddrV6::new("fe80::1".parse().unwrap(), 53, 0, 7)),
            ]
        );

        // Named IPv6 interface zones preserve resolved non-zero scope_id.
        let with_iface = parse_resolv_conf_with(
            "; lead comment\nnameserver fe80::1%wlan0 ; router\nnameserver fe80::2%missing\n",
            |zone| (zone == "wlan0").then_some(5),
        );
        assert_eq!(
            with_iface,
            vec![SocketAddr::V6(SocketAddrV6::new(
                "fe80::1".parse().unwrap(),
                53,
                0,
                5
            ))]
        );
        assert!(is_valid_iface_name("wlan0"));
        assert!(!is_valid_iface_name("../etc"));
        assert!(!is_valid_iface_name("eth0/foo"));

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

    #[tokio::test]
    async fn resolv_cache_serves_within_ttl_and_reloads_after_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf");
        tokio::fs::write(&path, "; initial\nnameserver 198.51.100.1\n")
            .await
            .unwrap();

        let cache = ResolvCache::new(Duration::from_millis(60));
        let first = cache.load_from(&path).await;
        assert_eq!(
            first,
            vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)),
                53
            )]
        );

        // Overwrite immediately with different length; within TTL, cache hit wins.
        tokio::fs::write(&path, "; updated\nnameserver 198.51.100.22\n")
            .await
            .unwrap();
        let cached = cache.load_from(&path).await;
        assert_eq!(cached, first, "within TTL should return cached nameservers");

        // After TTL expires, changed stamp triggers async reload.
        tokio::time::sleep(Duration::from_millis(80)).await;
        let reloaded = cache.load_from(&path).await;
        assert_eq!(
            reloaded,
            vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, 22)),
                53
            )]
        );

        // Missing file falls back to default public resolvers.
        let missing = dir.path().join("missing-resolv.conf");
        let fallback_cache = ResolvCache::new(Duration::from_millis(60));
        assert_eq!(
            fallback_cache.load_from(&missing).await,
            default_fallback_nameservers()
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
        // Answer 1: pointer to 0x0c (`example.com`), CNAME, rdata = \x06target\xc0\x14 (`target.com`)
        resp.extend_from_slice(&[0xc0, 0x0c, 0x00, 0x05, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x09]);
        let target_offset = resp.len() as u16;
        resp.extend_from_slice(b"\x06target\xc0\x14");
        // Answer 2: pointer to CNAME target (`target.com`), A = 93.184.216.34
        let target_ptr = (0xc000u16 | target_offset).to_be_bytes();
        resp.extend_from_slice(&[
            target_ptr[0],
            target_ptr[1],
            0x00,
            0x01,
            0x00,
            0x01,
            0,
            0,
            0,
            60,
            0x00,
            0x04,
        ]);
        resp.extend_from_slice(&[93, 184, 216, 34]);

        let parsed = parse_response(&resp, 0x1234, "EXAMPLE.COM.", QTYPE_A).unwrap();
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

    #[test]
    fn rejects_cross_name_injection_and_wrong_question_fields() {
        let q = encode_query(0x55aa, "example.com", QTYPE_A).unwrap();

        // 1. Cross-name injection: Answer RR owner is `evil.com`, not `example.com`.
        let mut cross = q.clone();
        cross[2] = 0x81;
        cross[3] = 0x80;
        cross[7] = 1;
        cross.extend_from_slice(b"\x04evil\x03com\x00");
        cross.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 6, 6, 6, 6]);
        let parsed = parse_response(&cross, 0x55aa, "example.com", QTYPE_A).unwrap();
        assert!(
            parsed.addrs.is_empty(),
            "unrelated owner RR must be rejected"
        );

        // 2. Valid CNAME -> A chain (even out of order) succeeds while rejecting sibling injection.
        let mut mixed = q.clone();
        mixed[2] = 0x81;
        mixed[3] = 0x80;
        mixed[7] = 3;
        // Answer 1 (out of order): target.com A 93.184.216.34
        mixed.extend_from_slice(b"\x06target\x03com\x00");
        mixed.extend_from_slice(&[
            0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 93, 184, 216, 34,
        ]);
        // Answer 2 (injected): evil.com A 6.6.6.6
        mixed.extend_from_slice(b"\x04evil\x03com\x00");
        mixed.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 6, 6, 6, 6]);
        // Answer 3: example.com CNAME target.com
        mixed.extend_from_slice(&[0xc0, 0x0c, 0x00, 0x05, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x0c]);
        mixed.extend_from_slice(b"\x06target\x03com\x00");
        let parsed = parse_response(&mixed, 0x55aa, "example.com", QTYPE_A).unwrap();
        assert_eq!(parsed.cname.as_deref(), Some("target.com"));
        assert_eq!(
            parsed.addrs,
            vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]
        );

        // 3. Wrong Question QNAME rejected.
        let mut wrong_qname = encode_query(0x55aa, "other.com", QTYPE_A).unwrap();
        wrong_qname[2] = 0x81;
        wrong_qname[3] = 0x80;
        assert!(parse_response(&wrong_qname, 0x55aa, "example.com", QTYPE_A).is_err());

        // 4. Wrong Question QTYPE rejected.
        let mut wrong_qtype = encode_query(0x55aa, "example.com", QTYPE_AAAA).unwrap();
        wrong_qtype[2] = 0x81;
        wrong_qtype[3] = 0x80;
        assert!(parse_response(&wrong_qtype, 0x55aa, "example.com", QTYPE_A).is_err());

        // 5. Wrong Question QCLASS rejected.
        let mut wrong_qclass = q.clone();
        wrong_qclass[2] = 0x81;
        wrong_qclass[3] = 0x80;
        let len = wrong_qclass.len();
        wrong_qclass[len - 1] = 3; // CH instead of IN
        assert!(parse_response(&wrong_qclass, 0x55aa, "example.com", QTYPE_A).is_err());

        // 6. Non-zero OPCODE rejected.
        let mut bad_opcode = q.clone();
        bad_opcode[2] = 0x89; // QR=1, OPCODE=1
        bad_opcode[3] = 0x80;
        assert!(parse_response(&bad_opcode, 0x55aa, "example.com", QTYPE_A).is_err());

        // 7. QDCOUNT != 1 rejected.
        let mut bad_qd = q.clone();
        bad_qd[2] = 0x81;
        bad_qd[3] = 0x80;
        bad_qd[5] = 0;
        assert!(parse_response(&bad_qd, 0x55aa, "example.com", QTYPE_A).is_err());
    }

    #[tokio::test]
    async fn short_timeout_with_multiple_servers_does_not_panic() {
        // Bind 3 unresponsive loopback UDP sockets; remaining < 300ms with 3
        // servers used to panic inside `Duration::clamp(300ms, remaining)`.
        let s1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let s2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let s3 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let servers = [
            s1.local_addr().unwrap(),
            s2.local_addr().unwrap(),
            s3.local_addr().unwrap(),
        ];
        let res = resolve_with_servers("short.invalid", &servers, Duration::from_millis(100)).await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn truncated_udp_with_cut_answer_bytes_upgrades_to_tcp_cleanly() {
        let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp_listener.local_addr().unwrap();
        let udp_sock = UdpSocket::bind(addr).await.unwrap();

        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = udp_sock.recv_from(&mut buf).await.unwrap();
            let mut resp = buf[..n].to_vec();
            resp[2] = 0x83; // QR=1, TC=1, RD=1
            resp[3] = 0x80;
            resp[7] = 5; // ANCOUNT=5, but only 3 partial trailing bytes follow!
            resp.extend_from_slice(&[0xc0, 0x0c, 0x00]);
            udp_sock.send_to(&resp, peer).await.unwrap();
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
            resp.extend_from_slice(&[
                0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 203, 0, 113, 42,
            ]);
            let out_len = (resp.len() as u16).to_be_bytes();
            stream.write_all(&out_len).await.unwrap();
            stream.write_all(&resp).await.unwrap();
        });

        let resp = query_server("trunc.invalid", QTYPE_A, addr, Duration::from_secs(2))
            .await
            .expect("TC=1 with truncated answer bytes must upgrade to TCP cleanly");
        udp_task.await.unwrap();
        tcp_task.await.unwrap();
        assert_eq!(resp.addrs, vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42))]);
    }

    #[tokio::test]
    async fn tcp_upgrade_shares_single_server_deadline() {
        let tcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp_listener.local_addr().unwrap();
        let udp_sock = UdpSocket::bind(addr).await.unwrap();

        // UDP responds with TC=1 after 120ms; TCP accepts and hangs forever.
        // Total budget is 200ms — a 2x-overrun bug would stall for ~320ms+.
        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = udp_sock.recv_from(&mut buf).await.unwrap();
            tokio::time::sleep(Duration::from_millis(120)).await;
            let mut resp = buf[..n].to_vec();
            resp[2] = 0x83; // QR=1, TC=1
            resp[3] = 0x80;
            udp_sock.send_to(&resp, peer).await.unwrap();
        });
        let tcp_task = tokio::spawn(async move {
            if let Ok((_stream, _)) = tcp_listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });

        let start = tokio::time::Instant::now();
        let err = query_server(
            "deadline.invalid",
            QTYPE_A,
            addr,
            Duration::from_millis(200),
        )
        .await
        .expect_err("hanging TCP upgrade must time out");
        let elapsed = start.elapsed();
        udp_task.await.unwrap();
        tcp_task.abort();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            elapsed < Duration::from_millis(280),
            "TC=1 TCP upgrade exceeded single server timeout budget: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn ignores_stray_udp_datagrams_and_accepts_following_valid_response() {
        let udp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp_sock.local_addr().unwrap();

        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, peer) = udp_sock.recv_from(&mut buf).await.unwrap();
            let req = &buf[..n];

            // 1. Runt packet (< 12 bytes)
            udp_sock.send_to(&[1, 2, 3], peer).await.unwrap();

            // 2. Wrong TXID response
            let mut wrong_txid = req.to_vec();
            wrong_txid[0] ^= 0xff;
            wrong_txid[2] = 0x81;
            wrong_txid[3] = 0x80;
            udp_sock.send_to(&wrong_txid, peer).await.unwrap();

            // 3. Matching TXID but QR=0 (query, not response)
            udp_sock.send_to(req, peer).await.unwrap();

            // 4. Matching TXID, QR=1, but OPCODE != 0
            let mut bad_op = req.to_vec();
            bad_op[2] = 0x89;
            bad_op[3] = 0x80;
            udp_sock.send_to(&bad_op, peer).await.unwrap();

            // 5. Real valid response
            let mut good = req.to_vec();
            good[2] = 0x81;
            good[3] = 0x80;
            good[7] = 1;
            good.extend_from_slice(&[
                0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0x00, 0x04, 192, 0, 2, 99,
            ]);
            udp_sock.send_to(&good, peer).await.unwrap();
        });

        let resp = query_server("stray.invalid", QTYPE_A, addr, Duration::from_secs(2))
            .await
            .expect("stray datagrams must be skipped until valid response arrives");
        udp_task.await.unwrap();
        assert_eq!(resp.addrs, vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99))]);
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
