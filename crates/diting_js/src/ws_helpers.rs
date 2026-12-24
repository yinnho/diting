//! Helper utilities for `ws.rs`: HTTP/1.1 upgrade header casing, proxy URL
//! parsing, RFC 7617 Basic Auth extraction, `targetAddressSpace` IP
//! classification (WICG Local Network Access), and `op_ws_open` option decoding.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::Poll;

use futures_util::{Sink, Stream};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

use super::{WsInbound, WsOutbound, WsOutboundBudget, WS_WRITE_TIMEOUT};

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
            diting_dom::data_url::percent_decode_utf8(parsed.username()),
            diting_dom::data_url::percent_decode_utf8(parsed.password().unwrap_or("")),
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
    pub(crate) stream_mode: bool,
}

/// Decodes either the legacy JSON string-array form (`["p1","p2"]`) or the
/// extended JSON object form (`{"protocols":[...],"targetAddressSpace":"local","streamMode":true}`).
pub(crate) fn parse_ws_open_options(raw: &str) -> WsOpenOptions {
    let mut out = WsOpenOptions {
        protocols: Vec::new(),
        target_address_space: None,
        stream_mode: false,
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
            if let Some(sm) = map.get("streamMode").and_then(|v| v.as_bool()) {
                out.stream_mode = sm;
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
    let user = diting_dom::data_url::percent_decode_utf8(parsed.username());
    let pass = diting_dom::data_url::percent_decode_utf8(parsed.password().unwrap_or(""));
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

/// RFC 6455 §4.1 step 4: serialize WebSocket opening handshakes to the same
/// `(host, port)` pair so a second handshake waits until the first settles.
pub(crate) fn handshake_lock_for(host: &str, port: u16) -> Arc<tokio::sync::Mutex<()>> {
    type LockMap = std::sync::Mutex<HashMap<(String, u16), Arc<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<LockMap> = OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() > 256 {
        g.retain(|_, v| Arc::strong_count(v) > 1);
    }
    g.entry((host.to_ascii_lowercase(), port))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Perform an HTTP/1.1 `CONNECT host:port` tunnel handshake over either a plain
/// TCP proxy connection or an outer TLS proxy connection (`https://` proxy).
pub(crate) async fn send_proxy_connect<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    host: &str,
    port: u16,
    auth: Option<(String, String)>,
) -> Result<S, String> {
    let hostport = format!("{host}:{port}");
    let mut req = format!("CONNECT {hostport} HTTP/1.1\r\nHost: {hostport}\r\n");
    if let Some((user, pass)) = auth {
        let creds = b64_encode(format!("{user}:{pass}").as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {creds}\r\n"));
    }
    req.push_str("\r\n");
    let (mut rd, mut wr) = tokio::io::split(stream);
    wr.write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    wr.flush().await.map_err(|e| e.to_string())?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = rd.read(&mut byte).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("proxy closed the CONNECT tunnel".into());
        }
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
        if head.len() > 16 * 1024 {
            return Err("proxy CONNECT reply too large".into());
        }
    }
    let status = head
        .split(|b| *b == b' ')
        .nth(1)
        .map(|s| s.to_vec())
        .unwrap_or_default();
    if status != b"200" {
        return Err(format!(
            "proxy CONNECT refused (status {})",
            String::from_utf8_lossy(&status)
        ));
    }
    Ok(rd.unsplit(wr))
}

/// Returns true if `host` is a loopback host (delegated to `diting_dom::is_loopback_host`).
pub(crate) fn is_loopback_ws_host(host: &str) -> bool {
    diting_dom::is_loopback_host(host)
}

/// Concurrent read/write WebSocket loop for `WebSocketStream` (`streamMode`):
/// - Emits `WsInbound::WriteDone` only after a frame is flushed to the OS socket
///   (applying real TCP send backpressure and detecting incomplete writes on close).
/// - Pauses reading from TCP while `inbound_count >= 1` (applying real TCP
///   receive backpressure until JS consumes the queued message).
/// - Polls reads concurrently while a large write is stalled in `poll_flush`,
///   so remote Close frames are observed immediately instead of waiting for timeout.
pub(crate) async fn run_stream_mode_loop<S>(
    mut ws: tokio_tungstenite::WebSocketStream<S>,
    inbound_tx: mpsc::UnboundedSender<WsInbound>,
    inbound_count: Arc<AtomicUsize>,
    inbound_bytes: Arc<AtomicUsize>,
    inbound_notify: Arc<tokio::sync::Notify>,
    outbound_budget: WsOutboundBudget,
    mut outbound_rx: mpsc::UnboundedReceiver<WsOutbound>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::Message;

    let mut close_sent = false;
    let mut close_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let mut write_in_flight = false;
    let mut write_is_close = false;
    let mut write_failed = false;
    let mut write_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;
    let mut pending_close: Option<(u16, String)> = None;
    let mut pending_msg: Option<Message> = None;
    let mut notified: Option<Pin<Box<tokio::sync::futures::OwnedNotified>>> = None;

    std::future::poll_fn(|cx| {
        loop {
            if let Some(sl) = close_deadline.as_mut() {
                if sl.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
            }
            if let Some(sl) = write_deadline.as_mut() {
                if sl.as_mut().poll(cx).is_ready() {
                    let _ = inbound_tx.send(WsInbound::Error("WebSocket write timed out".into()));
                    let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                    return Poll::Ready(());
                }
            }

            let mut made_progress = false;

            // 1. Poll inbound frames FIRST so remote Close frames are observed
            // before an in-flight multi-megabyte write finishes flushing and
            // emits WriteDone (paused when backpressured and no write/close active).
            let read_paused = !write_in_flight
                && pending_msg.is_none()
                && !close_sent
                && !write_failed
                && inbound_count.load(Ordering::Relaxed) >= 1;
            if read_paused {
                let mut n = notified
                    .take()
                    .unwrap_or_else(|| Box::pin(inbound_notify.clone().notified_owned()));
                if n.as_mut().poll(cx).is_ready() || inbound_count.load(Ordering::Relaxed) == 0 {
                    made_progress = true;
                } else {
                    notified = Some(n);
                }
            } else {
                notified = None;
                match Pin::new(&mut ws).poll_next(cx) {
                    Poll::Ready(Some(Ok(Message::Text(t)))) => {
                        let ev = WsInbound::Text(t.as_str().to_owned());
                        let sz = ev.payload_bytes();
                        if inbound_tx.send(ev).is_err() {
                            return Poll::Ready(());
                        }
                        inbound_count.fetch_add(1, Ordering::Relaxed);
                        inbound_bytes.fetch_add(sz, Ordering::Relaxed);
                        made_progress = true;
                    }
                    Poll::Ready(Some(Ok(Message::Binary(b)))) => {
                        let ev = WsInbound::Binary(b.into());
                        let sz = ev.payload_bytes();
                        if inbound_tx.send(ev).is_err() {
                            return Poll::Ready(());
                        }
                        inbound_count.fetch_add(1, Ordering::Relaxed);
                        inbound_bytes.fetch_add(sz, Ordering::Relaxed);
                        made_progress = true;
                    }
                    Poll::Ready(Some(Ok(Message::Ping(p)))) => {
                        if !close_sent && !write_in_flight && pending_msg.is_none() {
                            pending_msg = Some(Message::Pong(p));
                            write_is_close = true;
                        }
                        made_progress = true;
                    }
                    Poll::Ready(Some(Ok(Message::Pong(_) | Message::Frame(_)))) => {
                        made_progress = true;
                    }
                    Poll::Ready(Some(Ok(Message::Close(cf)))) => {
                        let (code, reason) = cf
                            .map(|f| (u16::from(f.code), f.reason.to_string()))
                            .unwrap_or((1005, String::new()));
                        let _ = inbound_tx.send(WsInbound::Close(code, reason, true));
                        return Poll::Ready(());
                    }
                    Poll::Ready(Some(Err(e))) => {
                        let _ = inbound_tx.send(WsInbound::Error(e.to_string()));
                        let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                        return Poll::Ready(());
                    }
                    Poll::Ready(None) => {
                        let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                        return Poll::Ready(());
                    }
                    Poll::Pending => {
                        if write_failed {
                            let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                            return Poll::Ready(());
                        }
                    }
                }
            }

            // 2. Feed any message waiting on poll_ready.
            if let Some(msg) = pending_msg.take() {
                match Pin::new(&mut ws).poll_ready(cx) {
                    Poll::Ready(Ok(())) => {
                        if Pin::new(&mut ws).start_send(msg).is_ok() {
                            write_in_flight = true;
                            write_deadline = Some(Box::pin(tokio::time::sleep(WS_WRITE_TIMEOUT)));
                            made_progress = true;
                        } else {
                            write_failed = true;
                        }
                    }
                    Poll::Ready(Err(_)) => {
                        write_failed = true;
                    }
                    Poll::Pending => {
                        pending_msg = Some(msg);
                    }
                }
            }

            // 3. Drive any in-flight write flush.
            if write_in_flight {
                match Pin::new(&mut ws).poll_flush(cx) {
                    Poll::Ready(Ok(())) => {
                        write_in_flight = false;
                        write_deadline = None;
                        if !write_is_close {
                            let _ = inbound_tx.send(WsInbound::WriteDone);
                        }
                        write_is_close = false;
                        made_progress = true;
                        if let Some((code, reason)) = pending_close.take() {
                            let frame = if code == 0 {
                                None
                            } else {
                                Some(CloseFrame {
                                    code: code.into(),
                                    reason: reason.into(),
                                })
                            };
                            pending_msg = Some(Message::Close(frame));
                            write_is_close = true;
                            close_sent = true;
                            close_deadline = Some(Box::pin(tokio::time::sleep(
                                std::time::Duration::from_secs(5),
                            )));
                        }
                    }
                    Poll::Ready(Err(_)) => {
                        write_in_flight = false;
                        write_deadline = None;
                        write_failed = true;
                    }
                    Poll::Pending => {}
                }
            }

            // 4. Dequeue next outbound command when ready.
            if !write_in_flight && pending_msg.is_none() && !write_failed {
                match outbound_rx.poll_recv(cx) {
                    Poll::Ready(Some(WsOutbound::Text(t))) => {
                        outbound_budget.release(t.len());
                        if !close_sent {
                            pending_msg = Some(Message::Text(t.into()));
                            write_is_close = false;
                            made_progress = true;
                        }
                    }
                    Poll::Ready(Some(WsOutbound::Binary(b))) => {
                        outbound_budget.release(b.len());
                        if !close_sent {
                            pending_msg = Some(Message::Binary(b.into()));
                            write_is_close = false;
                            made_progress = true;
                        }
                    }
                    Poll::Ready(Some(WsOutbound::Close(code, reason))) => {
                        if !close_sent {
                            let frame = if code == 0 {
                                None
                            } else {
                                Some(CloseFrame {
                                    code: code.into(),
                                    reason: reason.into(),
                                })
                            };
                            pending_msg = Some(Message::Close(frame));
                            write_is_close = true;
                            close_sent = true;
                            close_deadline = Some(Box::pin(tokio::time::sleep(
                                std::time::Duration::from_secs(5),
                            )));
                            made_progress = true;
                        }
                    }
                    Poll::Ready(None) => return Poll::Ready(()),
                    Poll::Pending => {}
                }
            }

            if !made_progress {
                return Poll::Pending;
            }
        }
    })
    .await;
}

#[cfg(test)]
mod wave_a5_tests {
    use super::parse_ws_open_options;

    #[test]
    fn json_skip_doc_csp_is_ignored() {
        let opts =
            parse_ws_open_options(r#"{"protocols":["chat"],"skipDocCsp":true,"streamMode":true}"#);
        assert_eq!(opts.protocols, vec!["chat".to_string()]);
        assert!(opts.stream_mode);
    }
}
