//! Helper utilities for `ws.rs`: HTTP/1.1 upgrade header casing, proxy URL
//! parsing, RFC 7617 Basic Auth extraction, `targetAddressSpace` IP
//! classification (WICG Local Network Access), and `op_ws_open` option decoding.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub(crate) fn b64_encode(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Canonicalizes HTTP/1.1 header field names on the opening WebSocket upgrade
/// request (`http::HeaderName` lowercases custom headers like `User-Agent`,
/// `Origin`, `Cookie`, and `Sec-WebSocket-Protocol` before `tokio_tungstenite`
/// serializes them). Exact 1:1 ASCII length preservation keeps partial-write
/// byte counts aligned across arbitrary chunk boundaries.
#[derive(Clone, Default)]
pub(crate) struct UpgradeHeaderCaser {
    phase: HeaderCasePhase,
    name_prefix: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum HeaderCasePhase {
    #[default]
    RequestLine,
    HeaderNameStart,
    HeaderName,
    HeaderValue,
    EndCr,
    Done,
}

impl UpgradeHeaderCaser {
    pub(crate) fn is_done(&self) -> bool {
        self.phase == HeaderCasePhase::Done
    }

    fn transform_byte(&mut self, b: u8) -> u8 {
        match self.phase {
            HeaderCasePhase::Done => b,
            HeaderCasePhase::RequestLine => {
                if b == b'\n' {
                    self.phase = HeaderCasePhase::HeaderNameStart;
                }
                b
            }
            HeaderCasePhase::HeaderNameStart => {
                if b == b'\r' {
                    self.phase = HeaderCasePhase::EndCr;
                    b
                } else if b == b'\n' {
                    self.phase = HeaderCasePhase::Done;
                    b
                } else {
                    self.name_prefix.clear();
                    self.name_prefix.push(b.to_ascii_lowercase());
                    self.phase = HeaderCasePhase::HeaderName;
                    b.to_ascii_uppercase()
                }
            }
            HeaderCasePhase::HeaderName => {
                if b == b':' {
                    self.phase = HeaderCasePhase::HeaderValue;
                    b
                } else if b == b'\n' {
                    self.phase = HeaderCasePhase::HeaderNameStart;
                    b
                } else {
                    let prev_hyphen = self.name_prefix.last() == Some(&b'-');
                    let is_websocket_s =
                        b.eq_ignore_ascii_case(&b's') && self.name_prefix == b"sec-web";
                    let out = if prev_hyphen || is_websocket_s {
                        b.to_ascii_uppercase()
                    } else {
                        b
                    };
                    if self.name_prefix.len() < 32 {
                        self.name_prefix.push(b.to_ascii_lowercase());
                    }
                    out
                }
            }
            HeaderCasePhase::HeaderValue => {
                if b == b'\n' {
                    self.phase = HeaderCasePhase::HeaderNameStart;
                }
                b
            }
            HeaderCasePhase::EndCr => {
                self.phase = HeaderCasePhase::Done;
                b
            }
        }
    }

    pub(crate) fn rewrite(&mut self, src: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(src.len());
        for &b in src {
            out.push(self.transform_byte(b));
        }
        out
    }

    pub(crate) fn advance(&mut self, src: &[u8]) {
        for &b in src {
            let _ = self.transform_byte(b);
            if self.is_done() {
                break;
            }
        }
    }
}

pub(crate) struct ProxyEndpoint {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) auth: Option<(String, String)>,
}

/// Parse `scheme://[user[:pass]@]host[:port][/...]` into dialable `(host, port)`
/// plus optional percent-decoded `(username, password)` credentials.
pub(crate) fn parse_proxy_endpoint(
    proxy: &str,
    default_port: u16,
) -> Result<ProxyEndpoint, String> {
    let parsed = url::Url::parse(proxy).map_err(|e| format!("invalid proxy URL '{proxy}': {e}"))?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| format!("proxy URL '{proxy}' has no host"))?
        .to_string();
    let port = parsed.port().unwrap_or(default_port);
    let auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        Some((
            diting_env::percent_decode_utf8(parsed.username()),
            diting_env::percent_decode_utf8(parsed.password().unwrap_or("")),
        ))
    } else {
        None
    };
    Ok(ProxyEndpoint { host, port, auth })
}

/// WICG Local Network Access IP address space classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AddressSpace {
    Loopback,
    Local,
    Public,
}

impl AddressSpace {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "loopback" => Some(Self::Loopback),
            "local" => Some(Self::Local),
            "public" => Some(Self::Public),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Loopback => "loopback",
            Self::Local => "local",
            Self::Public => "public",
        }
    }
}

fn classify_ipv4(ip: Ipv4Addr) -> AddressSpace {
    let o = ip.octets();
    if o[0] == 127 {
        AddressSpace::Loopback
    } else if o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || o[0] == 0
    {
        AddressSpace::Local
    } else {
        AddressSpace::Public
    }
}

fn classify_ipv6(ip: Ipv6Addr) -> AddressSpace {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return classify_ipv4(v4);
    }
    if ip.is_loopback() {
        AddressSpace::Loopback
    } else {
        let s = ip.segments();
        if ip.is_unspecified() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 {
            AddressSpace::Local
        } else {
            AddressSpace::Public
        }
    }
}

pub(crate) fn classify_ip_address_space(ip: IpAddr) -> AddressSpace {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => classify_ipv6(v6),
    }
}

pub(crate) struct WsOpenOptions {
    pub(crate) protocols: Vec<String>,
    pub(crate) target_address_space: Option<AddressSpace>,
    pub(crate) skip_doc_csp: bool,
}

/// Decodes either the legacy JSON string-array form (`["p1","p2"]`) or the
/// extended JSON object form (`{"protocols":[...],"targetAddressSpace":"local","skipDocCsp":true}`).
pub(crate) fn parse_ws_open_options(raw: &str) -> WsOpenOptions {
    let mut out = WsOpenOptions {
        protocols: Vec::new(),
        target_address_space: None,
        skip_doc_csp: false,
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return out;
    };
    match val {
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    out.protocols.push(s.to_string());
                }
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(arr) = map.get("protocols").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        out.protocols.push(s.to_string());
                    }
                }
            }
            if let Some(tas) = map.get("targetAddressSpace").and_then(|v| v.as_str()) {
                out.target_address_space = AddressSpace::parse(tas);
            }
            if let Some(skip) = map.get("skipDocCsp").and_then(|v| v.as_bool()) {
                out.skip_doc_csp = skip;
            }
        }
        _ => {}
    }
    if out.protocols.len() > 64 {
        out.protocols.truncate(64);
    }
    out
}

/// Extract an HTTP `Authorization: Basic ...` header value if the WebSocket URL
/// carries embedded `username[:password]@` credentials (RFC 7617).
pub(crate) fn ws_basic_auth_header(parsed: &url::Url) -> Option<String> {
    if parsed.username().is_empty() && parsed.password().is_none() {
        return None;
    }
    let user = diting_env::percent_decode_utf8(parsed.username());
    let pass = diting_env::percent_decode_utf8(parsed.password().unwrap_or(""));
    let creds = b64_encode(format!("{user}:{pass}").as_bytes());
    Some(format!("Basic {creds}"))
}

/// Strip `user:pass@` from the WebSocket URI passed to `tokio_tungstenite` so
/// the HTTP/1.1 request line is clean while credentials travel in `Authorization`.
pub(crate) fn strip_ws_userinfo(parsed: &url::Url) -> String {
    if parsed.username().is_empty() && parsed.password().is_none() {
        return parsed.as_str().to_string();
    }
    let mut clean = parsed.clone();
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.to_string()
}
