//! Page-facing WebSocket transport (obscura #925 family). The old bootstrap
//! stub fired `open` from a microtask and dropped every `send`, so challenge
//! protocols that negotiate over WebSocket (DDoS-Guard) could never complete.
//! This module owns the real sockets: a small registry inside `JsState` (the
//! !Send op land) plus one tokio IO task per socket (the Send land) that
//! speaks the wire protocol through `tokio_tungstenite::client_async` over a
//! TCP/TLS connection we dial ourselves — same SSRF posture as fetch
//! (scheme gate at open, per-resolved-address `is_forbidden_ip` at connect).

use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use diting_ops::diting_op;
use diting_runtime::state::OpState;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::ops::SharedState;

#[path = "ws_h2.rs"]
mod ws_h2;
#[path = "ws_helpers.rs"]
mod ws_helpers;
use ws_helpers::{
    AddressSpace, UpgradeHeaderCaser, b64_encode, classify_ip_address_space, handshake_lock_for,
    is_loopback_ws_host, parse_proxy_endpoint, parse_ws_open_options, run_stream_mode_loop,
    send_proxy_connect, strip_ws_userinfo, ws_basic_auth_header,
};

/// Sockets a single page realm may hold. A page that leaks sockets (or
/// `close()`s during CONNECTING, where the IO task lingers up to the connect
/// timeout) hits this instead of growing without bound.
const WS_SOCKET_CAP: usize = 64;
/// Inbound messages buffered per socket before the IO task gives up. The JS
/// pump drains via `op_ws_next_message`; a page that never pumps must not
/// turn the channel into unbounded memory.
const WS_INBOUND_CAP: usize = 512;
/// Total inbound payload bytes buffered per socket before the IO task drops
/// the connection (mirrors `WS_OUTBOUND_MAX_BYTES` so 512 × 64 MiB frames
/// cannot pin 32 GiB of host RAM while page JS stalls).
const WS_INBOUND_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Outbound payload bytes queued per socket before `op_ws_send` refuses more.
/// Prevents a script calling `ws.send(big)` in a tight loop from exhausting
/// host RAM outside V8's heap limit while the peer is slow or connecting.
const WS_OUTBOUND_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Outbound frames queued per socket before `op_ws_send` refuses more.
/// Prevents zero-byte `ws.send("")` floods from growing `outbound_tx` without
/// bound when `WS_OUTBOUND_MAX_BYTES` stays at 0.
const WS_OUTBOUND_MAX_FRAMES: usize = 4096;
const WS_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const WS_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const WS_MAX_CLOSE_REASON_BYTES: usize = 123;

/// JS → wire. Close carries the requested code/reason so the IO task can
/// still send a proper close frame if the handshake lands late.
pub(crate) enum WsOutbound {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

/// Wire → JS, delivered in FIFO order through the inbound channel.
pub(crate) enum WsInbound {
    Open {
        protocol: String,
        extensions: String,
    },
    Text(String),
    Binary(Vec<u8>),
    Error(String),
    Close(u16, String, bool),
    WriteDone,
}

impl WsInbound {
    pub(crate) fn counts_toward_backpressure(&self) -> bool {
        !matches!(self, WsInbound::WriteDone)
    }

    pub(crate) fn payload_bytes(&self) -> usize {
        match self {
            WsInbound::Text(t) => t.len(),
            WsInbound::Binary(b) => b.len(),
            WsInbound::Error(e) => e.len(),
            WsInbound::Close(_, r, _) => r.len(),
            WsInbound::WriteDone => 0,
            WsInbound::Open {
                protocol,
                extensions,
            } => protocol.len().saturating_add(extensions.len()),
        }
    }

    /// The JSON the `op_ws_next_message` op returns; the bootstrap pump
    /// parses it and dispatches the matching DOM event.
    pub(crate) fn to_json(&self) -> String {
        match self {
            WsInbound::Open {
                protocol,
                extensions,
            } => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "open".into());
                obj.insert("protocol".into(), protocol.clone().into());
                obj.insert("extensions".into(), extensions.clone().into());
                serde_json::Value::Object(obj).to_string()
            }
            WsInbound::Text(t) => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "message".into());
                obj.insert("binary".into(), false.into());
                obj.insert("data".into(), t.clone().into());
                serde_json::Value::Object(obj).to_string()
            }
            WsInbound::Binary(b) => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "message".into());
                obj.insert("binary".into(), true.into());
                obj.insert("data".into(), b64_encode(b).into());
                serde_json::Value::Object(obj).to_string()
            }
            WsInbound::Error(e) => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "error".into());
                obj.insert("message".into(), e.clone().into());
                serde_json::Value::Object(obj).to_string()
            }
            WsInbound::Close(code, reason, was_clean) => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "close".into());
                obj.insert("code".into(), (*code as u64).into());
                obj.insert("reason".into(), reason.clone().into());
                obj.insert("wasClean".into(), (*was_clean).into());
                serde_json::Value::Object(obj).to_string()
            }
            WsInbound::WriteDone => "{\"kind\":\"write_done\"}".to_string(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct WsOutboundBudget {
    pub(crate) bytes: Arc<AtomicUsize>,
    pub(crate) frames: Arc<AtomicUsize>,
}

impl WsOutboundBudget {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Arc::new(AtomicUsize::new(0)),
            frames: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn release(&self, n: usize) {
        let _ = self
            .bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(n))
            });
        let _ = self
            .frames
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(1))
            });
    }
}

pub(crate) struct WsSocket {
    pub url: String,
    pub outbound_tx: mpsc::UnboundedSender<WsOutbound>,
    pub outbound_budget: WsOutboundBudget,
    /// The !Send half lives in the registry (op land); the IO task holds the
    /// paired sender. `poll_recv` inside the async op wakes the isolate
    /// through tokio's registered waker — no manual waker bridge.
    pub inbound: Rc<RefCell<mpsc::UnboundedReceiver<WsInbound>>>,
    /// Messages currently buffered in `inbound` (unbounded channels have no
    /// len); the IO task refuses to deliver past WS_INBOUND_CAP so a socket
    /// nobody pumps can't grow the channel without bound.
    pub inbound_count: Arc<AtomicUsize>,
    /// Payload bytes currently buffered in `inbound`, capped by
    /// `WS_INBOUND_MAX_BYTES`.
    pub inbound_bytes: Arc<AtomicUsize>,
    pub inbound_notify: Arc<tokio::sync::Notify>,
    pub close_sent: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
pub(crate) struct WsRegistry {
    pub sockets: HashMap<u32, WsSocket>,
    pub next_id: u32,
}

/// `ws://host:port/path` → `http(s)://…` — the shape `validate_fetch_url` and
/// the cookie jar want (the jar's Secure check tests `scheme == "https"`, and
/// per W3C wss is the secure variant).
pub(crate) fn translate_ws_url(u: &url::Url) -> Option<url::Url> {
    let translated = match u.scheme() {
        "ws" => format!("http://{}", &u.as_str()[5..]),
        "wss" => format!("https://{}", &u.as_str()[6..]),
        _ => return None,
    };
    url::Url::parse(&translated).ok()
}

/// The per-socket tokio task: dial (DNS → SSRF check → TCP/SOCKS → TLS),
/// handshake, then shuttle messages until either side closes.
struct WsConnectJob {
    parsed_url: url::Url,
    host: String,
    port: u16,
    tls: bool,
    ignore_cert_errors: bool,
    allow_private: bool,
    proxy_url: Option<String>,
    request: http::Request<()>,
    requested_protocols: Vec<String>,
    cookie_jar: Option<Arc<diting_net::cookies::CookieJar>>,
    translated_url: Option<url::Url>,
    cross_site: bool,
    target_address_space: Option<AddressSpace>,
    stream_mode: bool,
}

enum WsStream {
    Plain(TcpStream),
    Tls(Box<tokio_btls::SslStream<TcpStream>>),
    TlsOverTls(Box<tokio_btls::SslStream<tokio_btls::SslStream<TcpStream>>>),
}

impl AsyncRead for WsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsStream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
            WsStream::TlsOverTls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            WsStream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
            WsStream::TlsOverTls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsStream::Plain(s) => Pin::new(s).poll_flush(cx),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            WsStream::TlsOverTls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsStream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            WsStream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
            WsStream::TlsOverTls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Normalizes an opening `HTTP/1.0 101` upgrade status line to `HTTP/1.1 101`
/// so servers whose HTTP library defaults to HTTP/1.0 (e.g. Python BaseHTTP)
/// interoperate with `tokio_tungstenite`, matching Chromium's upgrade parser,
/// and restores browser HTTP/1.1 header casing on the opening upgrade request.
struct LenientUpgradeStream {
    inner: WsStream,
    checked_head: bool,
    tx_case: UpgradeHeaderCaser,
    stream_mode: bool,
    coop_written: usize,
}

impl AsyncRead for LenientUpgradeStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let res = Pin::new(&mut self.inner).poll_read(cx, buf);
        if !self.checked_head && matches!(res, Poll::Ready(Ok(()))) {
            let newly = &mut buf.filled_mut()[before..];
            if newly.len() >= 12 {
                self.checked_head = true;
                if &newly[..12] == b"HTTP/1.0 101" {
                    newly[7] = b'1';
                }
            } else if !newly.is_empty() {
                self.checked_head = true;
            }
        }
        res
    }
}

impl AsyncWrite for LenientUpgradeStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.tx_case.is_done() || buf.is_empty() {
            if self.stream_mode && !buf.is_empty() {
                const COOP_WRITE_BUDGET: usize = 64 * 1024;
                if self.coop_written >= COOP_WRITE_BUDGET {
                    self.coop_written = 0;
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                let max = COOP_WRITE_BUDGET - self.coop_written;
                let res = Pin::new(&mut self.inner).poll_write(cx, &buf[..buf.len().min(max)]);
                if let Poll::Ready(Ok(n)) = res {
                    self.coop_written += n;
                }
                return res;
            }
            return Pin::new(&mut self.inner).poll_write(cx, buf);
        }
        let mut preview = self.tx_case.clone();
        let rewritten = preview.rewrite(buf);
        let res = Pin::new(&mut self.inner).poll_write(cx, &rewritten);
        if let Poll::Ready(Ok(n)) = res {
            self.tx_case.advance(&buf[..n]);
        }
        res
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

enum WsTransport {
    Http1(LenientUpgradeStream),
    Http2(ws_h2::H2WsIo),
}

impl AsyncRead for WsTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsTransport::Http1(s) => Pin::new(s).poll_read(cx, buf),
            WsTransport::Http2(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for WsTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            WsTransport::Http1(s) => Pin::new(s).poll_write(cx, buf),
            WsTransport::Http2(s) => Pin::new(s).poll_write(cx, buf),
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsTransport::Http1(s) => Pin::new(s).poll_flush(cx),
            WsTransport::Http2(s) => Pin::new(s).poll_flush(cx),
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            WsTransport::Http1(s) => Pin::new(s).poll_shutdown(cx),
            WsTransport::Http2(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

fn deliver(
    tx: &mpsc::UnboundedSender<WsInbound>,
    count: &AtomicUsize,
    bytes: &AtomicUsize,
    ev: WsInbound,
) -> bool {
    if count.load(Ordering::Relaxed) >= WS_INBOUND_CAP {
        return false;
    }
    let sz = ev.payload_bytes();
    if bytes.load(Ordering::Relaxed).saturating_add(sz) > WS_INBOUND_MAX_BYTES {
        return false;
    }
    if tx.send(ev).is_ok() {
        count.fetch_add(1, Ordering::Relaxed);
        bytes.fetch_add(sz, Ordering::Relaxed);
        true
    } else {
        false
    }
}

impl WsConnectJob {
    /// Hostname stripped of IPv6 URL brackets (`[::1]` → `::1`) for OS DNS,
    /// SOCKS5 target addresses, and TLS SNI/IP verification. HTTP `CONNECT`
    /// keeps `self.host` bracketed per RFC 9110.
    fn dial_host(&self) -> &str {
        self.host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(self.host.as_str())
    }

    async fn dial(&self, alpn: &[u8]) -> Result<WsStream, String> {
        let dial_host = self.dial_host();
        // A configured proxy terminates TCP (and DNS for socks5h/http CONNECT)
        // at the proxy hop. Literal-IP/localhost SSRF checks already ran in
        // `op_ws_open_body` via `validate_fetch_url`; skipping local DNS here
        // avoids DNS leaks and keeps proxied-only hosts reachable.
        if let Some(proxy) = &self.proxy_url {
            let lower = proxy.to_ascii_lowercase();
            if lower.starts_with("socks5://") || lower.starts_with("socks5h://") {
                let ep = parse_proxy_endpoint(proxy, 1080)?;
                let tcp = TcpStream::connect((ep.host.as_str(), ep.port))
                    .await
                    .map_err(|e| format!("SOCKS proxy TCP connect failed: {e}"))?;
                let _ = tcp.set_nodelay(true);
                let target = (dial_host, self.port);
                let stream = match ep.auth {
                    Some((user, pass)) => {
                        diting_socks::Socks5Stream::connect_with_password_and_socket(
                            tcp, target, &user, &pass,
                        )
                        .await
                        .map_err(|e| format!("SOCKS proxy auth connect failed: {e}"))?
                    }
                    None => diting_socks::Socks5Stream::connect_with_socket(tcp, target)
                        .await
                        .map_err(|e| format!("SOCKS proxy connect failed: {e}"))?,
                };
                return if self.tls {
                    Ok(WsStream::Tls(Box::new(
                        ws_h2::tls_upgrade_with_alpn(
                            stream.into_inner(),
                            dial_host,
                            !self.ignore_cert_errors,
                            alpn,
                        )
                        .await?,
                    )))
                } else {
                    Ok(WsStream::Plain(stream.into_inner()))
                };
            }
            if lower.starts_with("http://") {
                return self.dial_via_http_proxy(proxy, alpn, false).await;
            }
            if lower.starts_with("https://") {
                return self.dial_via_http_proxy(proxy, alpn, true).await;
            }
        }

        let allow = self.allow_private || diting_net::client::env_allows_private_network();
        let addrs: Vec<std::net::SocketAddr> = if allow {
            if let Some(ip) = diting_net::client::ssrf::resolve_host_map_override(dial_host) {
                vec![std::net::SocketAddr::new(ip, self.port)]
            } else {
                tokio::net::lookup_host((dial_host, self.port))
                    .await
                    .map_err(|e| format!("DNS resolution failed for '{}': {e}", self.host))?
                    .collect()
            }
        } else {
            tokio::net::lookup_host((dial_host, self.port))
                .await
                .map_err(|e| format!("DNS resolution failed for '{}': {e}", self.host))?
                .collect()
        };
        if addrs.is_empty() {
            return Err(format!(
                "DNS resolution returned no addresses for '{}'",
                self.host
            ));
        }
        let mut targets: Vec<std::net::SocketAddr> = if allow {
            addrs
        } else {
            let mut allowed = Vec::new();
            for sa in &addrs {
                if !diting_net::client::forbidden_after_dns(sa.ip()).await {
                    allowed.push(*sa);
                }
            }
            if allowed.is_empty() {
                return Err(format!(
                    "SSRF blocked: '{}' resolves only to forbidden addresses{}",
                    self.host,
                    diting_net::client::policy::PRIVATE_NETWORK_HINT
                ));
            }
            allowed
        };
        if let Some(expected_space) = self.target_address_space {
            targets.retain(|sa| classify_ip_address_space(sa.ip()) == expected_space);
            if targets.is_empty() {
                return Err(format!(
                    "targetAddressSpace mismatch: '{}' did not resolve to '{}' address space",
                    self.host,
                    expected_space.as_str()
                ));
            }
        }

        let mut last_err = String::new();
        let mut connected = None;
        for target in targets {
            match TcpStream::connect(target).await {
                Ok(tcp) => {
                    connected = Some(tcp);
                    break;
                }
                Err(e) => {
                    last_err = format!("TCP connect to {target} failed: {e}");
                }
            }
        }
        let tcp = match connected {
            Some(t) => t,
            None => return Err(last_err),
        };
        let _ = tcp.set_nodelay(true);
        if self.tls {
            Ok(WsStream::Tls(Box::new(
                ws_h2::tls_upgrade_with_alpn(tcp, dial_host, !self.ignore_cert_errors, alpn)
                    .await?,
            )))
        } else {
            Ok(WsStream::Plain(tcp))
        }
    }

    async fn dial_via_http_proxy(
        &self,
        proxy: &str,
        alpn: &[u8],
        use_tls_proxy: bool,
    ) -> Result<WsStream, String> {
        let ep = parse_proxy_endpoint(proxy, if use_tls_proxy { 443 } else { 8080 })?;
        let tcp = TcpStream::connect((ep.host.as_str(), ep.port))
            .await
            .map_err(|e| format!("TCP connect to proxy {}:{} failed: {e}", ep.host, ep.port))?;
        let _ = tcp.set_nodelay(true);
        if use_tls_proxy {
            let proxy_tls = ws_h2::tls_upgrade_with_alpn(
                tcp,
                &ep.host,
                !self.ignore_cert_errors,
                ws_h2::ALPN_HTTP1_ONLY,
            )
            .await?;
            let tunnel = send_proxy_connect(proxy_tls, &self.host, self.port, ep.auth).await?;
            if self.tls {
                Ok(WsStream::TlsOverTls(Box::new(
                    ws_h2::tls_upgrade_with_alpn(
                        tunnel,
                        self.dial_host(),
                        !self.ignore_cert_errors,
                        alpn,
                    )
                    .await?,
                )))
            } else {
                Ok(WsStream::Tls(Box::new(tunnel)))
            }
        } else {
            let tcp = send_proxy_connect(tcp, &self.host, self.port, ep.auth).await?;
            if self.tls {
                Ok(WsStream::Tls(Box::new(
                    ws_h2::tls_upgrade_with_alpn(
                        tcp,
                        self.dial_host(),
                        !self.ignore_cert_errors,
                        alpn,
                    )
                    .await?,
                )))
            } else {
                Ok(WsStream::Plain(tcp))
            }
        }
    }

    async fn open_ws_transport(
        &self,
    ) -> Result<
        (
            tokio_tungstenite::WebSocketStream<WsTransport>,
            http::HeaderMap,
        ),
        String,
    > {
        let initial = self.dial(ws_h2::ALPN_H2_HTTP1).await?;
        let h1_stream = match initial {
            WsStream::Tls(tls) if self.tls && ws_h2::is_alpn_h2(&tls) => {
                match ws_h2::connect_ws_h2(*tls, &self.parsed_url, &self.request, self.stream_mode)
                    .await?
                {
                    ws_h2::H2ConnectOutcome::Connected {
                        io,
                        response_headers,
                    } => {
                        let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
                            WsTransport::Http2(io),
                            tokio_tungstenite::tungstenite::protocol::Role::Client,
                            None,
                        )
                        .await;
                        return Ok((ws, response_headers));
                    }
                    ws_h2::H2ConnectOutcome::Unsupported => {
                        // Peer spoke H2 over ALPN without RFC 8441 Extended
                        // CONNECT: fall back cleanly to HTTP/1.1 Upgrade.
                        self.dial(ws_h2::ALPN_HTTP1_ONLY).await?
                    }
                }
            }
            other => other,
        };
        let transport = WsTransport::Http1(LenientUpgradeStream {
            inner: h1_stream,
            checked_head: false,
            tx_case: UpgradeHeaderCaser::default(),
            stream_mode: self.stream_mode,
            coop_written: 0,
        });
        let (ws, resp) = tokio_tungstenite::client_async(self.request.clone(), transport)
            .await
            .map_err(|e| format!("WebSocket handshake failed: {e}"))?;
        Ok((ws, resp.headers().clone()))
    }

    async fn run(
        self,
        inbound_tx: mpsc::UnboundedSender<WsInbound>,
        inbound_count: Arc<AtomicUsize>,
        inbound_bytes: Arc<AtomicUsize>,
        inbound_notify: Arc<tokio::sync::Notify>,
        outbound_budget: WsOutboundBudget,
        mut outbound_rx: mpsc::UnboundedReceiver<WsOutbound>,
    ) {
        let connect = async {
            let hs_lock = handshake_lock_for(self.dial_host(), self.port);
            let _hs_guard = hs_lock.lock().await;
            let (ws, resp_headers) = self.open_ws_transport().await?;
            // Persist Set-Cookie headers from the opening handshake (101 or
            // H2 200) under the same subresource SameSite context as the request.
            if let (Some(jar), Some(turl)) = (&self.cookie_jar, &self.translated_url) {
                let send_ctx = diting_net::cookies::SendContext::subresource(self.cross_site);
                for val in resp_headers.get_all("set-cookie") {
                    if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
                        jar.set_cookie_in_context(s, turl, &send_ctx, "http");
                    }
                }
            }
            // Validate negotiated Sec-WebSocket-Protocol (RFC 6455 §4.1).
            let proto_vals: Vec<&str> = resp_headers
                .get_all("sec-websocket-protocol")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            let negotiated_proto = if proto_vals.len() > 1 {
                return Err(
                    "WebSocket handshake returned multiple Sec-WebSocket-Protocol headers".into(),
                );
            } else if let Some(&p) = proto_vals.first() {
                if self.requested_protocols.is_empty()
                    || !self.requested_protocols.iter().any(|req| req == p)
                {
                    return Err(format!(
                        "WebSocket server sent unexpected subprotocol '{p}'"
                    ));
                }
                p.to_string()
            } else if !self.requested_protocols.is_empty() {
                return Err("WebSocket server did not select a requested subprotocol".into());
            } else {
                String::new()
            };
            let negotiated_ext = resp_headers
                .get("sec-websocket-extensions")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            Ok::<_, String>((ws, negotiated_proto, negotiated_ext))
        };
        let connect_outcome = tokio::select! {
            res = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect) => Some(res),
            out = outbound_rx.recv() => {
                if matches!(out, None | Some(WsOutbound::Close(..))) {
                    let _ = inbound_tx.send(WsInbound::Error(
                        "WebSocket is closed before the connection is established.".into(),
                    ));
                    let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                    return;
                }
                None
            }
        };
        let mut ws = match connect_outcome {
            Some(Ok(Ok((ws, protocol, extensions)))) => {
                if !deliver(
                    &inbound_tx,
                    &inbound_count,
                    &inbound_bytes,
                    WsInbound::Open {
                        protocol,
                        extensions,
                    },
                ) {
                    return;
                }
                ws
            }
            Some(Ok(Err(e))) => {
                let _ = inbound_tx.send(WsInbound::Error(e));
                let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                return;
            }
            Some(Err(_)) => {
                let _ = inbound_tx.send(WsInbound::Error("WebSocket connection timed out".into()));
                let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                return;
            }
            None => {
                let _ = inbound_tx.send(WsInbound::Error("WebSocket connection aborted".into()));
                let _ = inbound_tx.send(WsInbound::Close(1006, String::new(), false));
                return;
            }
        };

        if self.stream_mode {
            run_stream_mode_loop(
                ws,
                inbound_tx,
                inbound_count,
                inbound_bytes,
                inbound_notify,
                outbound_budget,
                outbound_rx,
            )
            .await;
            return;
        }

        let mut close_sent = false;
        let mut close_deadline: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                _ = async {
                    if let Some(d) = close_deadline {
                        tokio::time::sleep_until(d).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if close_deadline.is_some() => {
                    // Peer never echoed our Close frame within 5s: retire the task
                    // instead of leaking the socket and Tokio task forever.
                    return;
                }
                out = outbound_rx.recv() => {
                    let release = |n: usize| outbound_budget.release(n);
                    let msg = match out {
                        Some(WsOutbound::Text(t)) if close_sent => {
                            release(t.len());
                            continue;
                        }
                        Some(WsOutbound::Binary(b)) if close_sent => {
                            release(b.len());
                            continue;
                        }
                        Some(_) if close_sent => continue,
                        Some(WsOutbound::Text(t)) => {
                            release(t.len());
                            tokio_tungstenite::tungstenite::Message::Text(t.into())
                        }
                        Some(WsOutbound::Binary(b)) => {
                            release(b.len());
                            tokio_tungstenite::tungstenite::Message::Binary(b.into())
                        }
                        Some(WsOutbound::Close(code, reason)) => {
                            let frame = if code == 0 {
                                None
                            } else {
                                Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                    code: code.into(),
                                    reason: reason.into(),
                                })
                            };
                            let _ = tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                ws.send(tokio_tungstenite::tungstenite::Message::Close(frame)),
                            )
                            .await;
                            let _ = tokio::time::timeout(WS_WRITE_TIMEOUT, ws.flush()).await;
                            // Linger up to 5s for the peer's close reply so the JS
                            // close event carries the negotiated code instead of a
                            // synthetic 1006, without leaking if the peer drops it.
                            close_sent = true;
                            close_deadline = Some(tokio::time::Instant::now() + std::time::Duration::from_secs(5));
                            continue;
                        }
                        // Registry gone (realm torn down): close politely and exit
                        // even if close_sent was already true.
                        None => {
                            if !close_sent {
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    ws.send(tokio_tungstenite::tungstenite::Message::Close(None)),
                                )
                                .await;
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    ws.flush(),
                                )
                                .await;
                            }
                            return;
                        }
                    };
                    if !matches!(
                        tokio::time::timeout(WS_WRITE_TIMEOUT, ws.send(msg)).await,
                        Ok(Ok(()))
                    ) {
                        return;
                    }
                }
                read = ws.next() => {
                    let ev = match read {
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Text(t))) => WsInbound::Text(t.as_str().to_owned()),
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(b))) => WsInbound::Binary(b.into()),
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Ping(p))) => {
                            let _ = tokio::time::timeout(
                                WS_WRITE_TIMEOUT,
                                ws.send(tokio_tungstenite::tungstenite::Message::Pong(p)),
                            )
                            .await;
                            continue;
                        }
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Pong(_))) | Some(Ok(tokio_tungstenite::tungstenite::Message::Frame(_))) => continue,
                        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(cf))) => {
                            let (code, reason) = cf
                                .map(|f| (u16::from(f.code), f.reason.to_string()))
                                .unwrap_or((1005, String::new()));
                            WsInbound::Close(code, reason, true)
                        }
                        // Transport death or EOF without a close frame: Chrome
                        // reports an error event, then close 1006.
                        Some(Err(e)) => {
                            let _ = deliver(
                                &inbound_tx,
                                &inbound_count,
                                &inbound_bytes,
                                WsInbound::Error(e.to_string()),
                            );
                            WsInbound::Close(1006, String::new(), false)
                        }
                        None => WsInbound::Close(1006, String::new(), false),
                    };
                    let closing = matches!(ev, WsInbound::Close(..));
                    if !deliver(&inbound_tx, &inbound_count, &inbound_bytes, ev) {
                        return;
                    }
                    if closing {
                        return;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ops. `op_ws_open`/`op_ws_next_message` are async(deferred) like op_sleep /
// op_fetch_url; the two sync ops only touch channels.
// ---------------------------------------------------------------------------

fn ws_error_json(message: &str) -> String {
    let mut obj = serde_json::Map::new();
    obj.insert("error".into(), message.into());
    serde_json::Value::Object(obj).to_string()
}

/// Free body of `op_ws_open` — the hand glue (`diting_js::async_glue`) calls
/// this with the SharedState cell directly (10d flip: the #[op2] wrapper died
/// with the deno host).
///
/// Returns Err(the JSON error payload) when the open must fail. JS surfaces
/// every failure as error + close(1006) events — the constructor itself only
/// throws for malformed URLs, which bootstrap validates first.
pub(crate) async fn op_ws_open_body(
    gs_cell: SharedState,
    url: String,
    protocols_json: String,
    skip_doc_csp: bool,
) -> String {
    if tokio::runtime::Handle::try_current().is_err() {
        return ws_error_json("no async runtime (bare test isolate)");
    }
    let parsed = match url::Url::parse(&url) {
        Ok(u) => u,
        Err(_) => return ws_error_json(&format!("invalid URL '{url}'")),
    };
    let tls = parsed.scheme() == "wss";
    if parsed.scheme() != "ws" && !tls {
        return ws_error_json(&format!("unsupported scheme '{}'", parsed.scheme()));
    }
    let host = match parsed.host_str() {
        Some(h) => h.to_string(),
        None => return ws_error_json(&format!("URL '{url}' has no host")),
    };
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });
    if host.is_empty() {
        return ws_error_json(&format!("URL '{url}' has an empty host"));
    }

    // Same scheme gate as fetch — the translated http(s) form is what the
    // validator (and the cookie jar) understand.
    let (allow_private_init, offline_hc) =
        gs_cell
            .borrow()
            .http_client
            .as_ref()
            .map_or((false, None), |hc| {
                (
                    hc.allow_private_network,
                    hc.is_offline().then(|| hc.clone()),
                )
            });
    if let Some(hc) = offline_hc {
        hc.record_sandbox_violation(format!("sandbox: blocked offline WebSocket to {parsed}"));
        return ws_error_json("net::ERR_INTERNET_DISCONNECTED");
    }
    let translated_url = translate_ws_url(&parsed);
    if let Some(ref translated) = translated_url
        && let Err(e) = super::ops::validate_fetch_url_with_private(translated, allow_private_init)
    {
        return ws_error_json(&e);
    }

    let open_opts = parse_ws_open_options(&protocols_json);

    // setBlockedURLs & CSP connect-src parity with fetch: match normalized URL
    // so case/dot-segment/default-port variations cannot bypass blocks, and
    // enforce CSP in Rust so direct `_OPS.op_ws_open` cannot bypass connect-src.
    let norm_ws = parsed.as_str();
    {
        let gs = gs_cell.borrow();
        if let Some(pattern) = gs
            .blocked_urls
            .iter()
            .find(|p| {
                *p == "*" || norm_ws.contains(p.as_str()) || super::ops::glob_match(p, norm_ws)
            })
            .cloned()
        {
            return ws_error_json(&format!(
                "blocked by Network.setBlockedURLs pattern: {pattern}"
            ));
        }
        if !skip_doc_csp {
            let doc_url_parsed = url::Url::parse(&gs.document.url()).ok();
            if !gs
                .csp
                .borrow()
                .allows_connect(doc_url_parsed.as_ref(), &parsed)
            {
                return ws_error_json("blocked by Content-Security-Policy connect-src");
            }
        }
    }

    let protocols = open_opts.protocols;
    let target_address_space = open_opts.target_address_space;

    let (http_client, cookie_jar, cookie_header, origin) = {
        let gs = gs_cell.borrow();
        if gs.ws_registry.sockets.len() >= WS_SOCKET_CAP {
            return ws_error_json("too many open WebSocket connections");
        }
        let doc_url = gs.document.url();
        (
            gs.http_client.clone(),
            gs.cookie_jar.clone(),
            translated_cookie_header_and_site(&parsed, &doc_url, &gs.cookie_jar),
            origin_of(&doc_url),
        )
    };
    let (cookie_header, ws_cross_site) = cookie_header;
    // The client's UA/header state lives in tokio RwLocks; await them outside
    // any JsState borrow. The language follows the route like the HTTP legs:
    // a handshake through the proxy tunnel or to a variant-table domain
    // carries the international variant
    // (diting_net::client::INTERNATIONAL_LANGUAGE) unless explicitly pinned.
    let (ua, accept_language, extra_headers, allow_private, ignore_cert_errors, mut proxy_url) =
        match &http_client {
            Some(c) => {
                let mut lang = c.accept_language.read().await.clone();
                let explicit_for_target = c.proxy_url_for(parsed.as_str()).map(|s| s.to_string());
                let has_explicit_proxy_cfg = c.proxy_url().is_some();
                let via_proxy = explicit_for_target.is_some()
                    || (!has_explicit_proxy_cfg
                        && diting_env::env_knobs::proxy_from_env().is_some()
                        && diting_env::env_knobs::should_auto_proxy(parsed.as_str()));
                if diting_net::client::wants_international_language(parsed.as_str(), via_proxy)
                    && !c.lang_pinned.load(Ordering::Relaxed)
                {
                    lang = diting_net::client::INTERNATIONAL_LANGUAGE.to_string();
                }
                (
                    c.user_agent.read().await.clone(),
                    lang,
                    c.extra_headers
                        .read()
                        .await
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    c.allow_private_network,
                    c.ignore_cert_errors(),
                    // Browsers are no longer pinned to the proxy for auto-proxy
                    // hosts (per-host routing), so the socket must pick its own
                    // route the same way the HTTP legs do — otherwise a wss://
                    // to a blocked host goes direct and dies. When an explicit
                    // proxy is configured with a `proxyBypassList`, bypassed
                    // hosts go direct without falling back to env auto-proxy.
                    if has_explicit_proxy_cfg {
                        explicit_for_target
                    } else {
                        diting_env::env_knobs::should_auto_proxy(parsed.as_str())
                            .then(diting_env::env_knobs::proxy_from_env)
                            .flatten()
                    },
                )
            }
            None => (String::new(), String::new(), Vec::new(), false, false, None),
        };
    let explicit_proxy = http_client
        .as_ref()
        .and_then(|c| c.proxy_url_for(parsed.as_str()))
        .is_some();
    if !allow_private
        && !diting_net::env_allows_private_network()
        && !explicit_proxy
        && proxy_url.is_some()
        && let Some(ref translated) = translated_url
    {
        match diting_net::client::ssrf::pre_vet_auto_proxy_host(translated, false).await {
            diting_net::client::ssrf::AutoProxyVet::Blocked(reason) => {
                return ws_error_json(&reason);
            }
            diting_net::client::ssrf::AutoProxyVet::DeferredDns => {
                // Never tunnel an unvetted host through the unguarded auto-proxy;
                // drop proxy_url so the direct dialer runs post-DNS SSRF checks.
                proxy_url = None;
            }
            diting_net::client::ssrf::AutoProxyVet::Allowed => {}
        }
    }

    let basic_auth = ws_basic_auth_header(&parsed);
    let has_basic_auth = basic_auth.is_some();
    let clean_uri = strip_ws_userinfo(&parsed);
    let mut builder = http::Request::builder()
        .method("GET")
        .uri(&clean_uri)
        .header("Host", http_host(&parsed))
        .header("Upgrade", "websocket")
        .header("Connection", "Upgrade");
    let key = generate_ws_key();
    builder = builder
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", key);
    if let Some(auth) = basic_auth {
        builder = builder.header("Authorization", auth);
    }
    if !origin.is_empty() {
        builder = builder.header("Origin", origin);
    }
    if !ua.is_empty() {
        builder = builder.header("User-Agent", ua);
    }
    if !accept_language.is_empty() {
        builder = builder.header("Accept-Language", accept_language);
    }
    if let Some(cookie_val) = diting_net::cookies::cookie_header_value(&cookie_header)
        && let Ok(hv) = http::HeaderValue::from_bytes(cookie_val.as_bytes())
    {
        builder = builder.header("Cookie", hv);
    }
    if !protocols.is_empty() {
        builder = builder.header("Sec-WebSocket-Protocol", protocols.join(", "));
    }
    for (k, v) in extra_headers {
        // Reserved headers stay ours (tungstenite validates the upgrade
        // shape); everything the context layered on goes through.
        let lower = k.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "upgrade"
                | "connection"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-protocol"
                | "sec-websocket-extensions"
                | "origin"
                | "cookie"
                | "user-agent"
        ) || (has_basic_auth && lower == "authorization")
            || lower.starts_with("__diting_")
        {
            continue;
        }
        builder = builder.header(k.as_str(), v.as_str());
    }
    let request = match builder.body(()) {
        Ok(r) => r,
        Err(e) => return ws_error_json(&format!("handshake request invalid: {e}")),
    };
    let job = WsConnectJob {
        parsed_url: parsed.clone(),
        host,
        port,
        tls,
        ignore_cert_errors,
        allow_private,
        proxy_url,
        request,
        requested_protocols: protocols,
        cookie_jar,
        translated_url: translate_ws_url(&parsed),
        cross_site: ws_cross_site,
        target_address_space,
        stream_mode: open_opts.stream_mode,
    };

    let id = {
        let mut gs = gs_cell.borrow_mut();
        // Re-check cap after async RwLock/DNS awaits to close concurrent open TOCTOU.
        if gs.ws_registry.sockets.len() >= WS_SOCKET_CAP {
            return ws_error_json("too many open WebSocket connections");
        }
        loop {
            gs.ws_registry.next_id = gs.ws_registry.next_id.wrapping_add(1).max(1);
            if !gs.ws_registry.sockets.contains_key(&gs.ws_registry.next_id) {
                break;
            }
        }
        let id = gs.ws_registry.next_id;
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let inbound_count = Arc::new(AtomicUsize::new(0));
        let inbound_bytes = Arc::new(AtomicUsize::new(0));
        let inbound_notify = Arc::new(tokio::sync::Notify::new());
        let outbound_budget = WsOutboundBudget::new();
        gs.ws_registry.sockets.insert(
            id,
            WsSocket {
                url: url.clone(),
                outbound_tx: out_tx,
                outbound_budget: outbound_budget.clone(),
                inbound: Rc::new(RefCell::new(in_rx)),
                inbound_count: inbound_count.clone(),
                inbound_bytes: inbound_bytes.clone(),
                inbound_notify: inbound_notify.clone(),
                close_sent: std::sync::atomic::AtomicBool::new(false),
            },
        );
        tokio::spawn(job.run(
            in_tx,
            inbound_count,
            inbound_bytes,
            inbound_notify,
            outbound_budget,
            out_rx,
        ));
        id
    };
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), (id as u64).into());
    serde_json::Value::Object(obj).to_string()
}

#[cfg(test)]
fn translated_cookie_header(
    ws_url: &url::Url,
    document_url: &str,
    jar: &Option<Arc<diting_net::cookies::CookieJar>>,
) -> String {
    translated_cookie_header_and_site(ws_url, document_url, jar).0
}

fn translated_cookie_header_and_site(
    ws_url: &url::Url,
    document_url: &str,
    jar: &Option<Arc<diting_net::cookies::CookieJar>>,
) -> (String, bool) {
    let Some(secure_form) = translate_ws_url(ws_url) else {
        return (String::new(), true);
    };
    // Enforce RFC 6265bis SameSite subresource gating on WebSocket upgrades so
    // cross-site / opaque-origin documents cannot leak SameSite=Strict or
    // SameSite=Lax cookies (CSWSH).
    let cross_site = if document_url.is_empty() {
        false
    } else {
        let site_src = document_url
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("blob:"))
            .map(|_| &document_url[5..])
            .unwrap_or(document_url);
        match url::Url::parse(site_src) {
            Ok(doc) if matches!(doc.scheme(), "http" | "https") => {
                let same = diting_net::site::is_same_site(&doc, &secure_form)
                    || doc.host_str().is_some_and(|dh| {
                        is_loopback_ws_host(dh)
                            && secure_form
                                .host_str()
                                .is_some_and(|sh| sh.eq_ignore_ascii_case(dh))
                    });
                !same
            }
            _ => true,
        }
    };
    let Some(jar) = jar else {
        return (String::new(), cross_site);
    };
    let send_ctx = diting_net::cookies::SendContext::subresource(cross_site);
    (
        jar.get_cookie_header_for(&secure_form, &send_ctx),
        cross_site,
    )
}

fn origin_of(document_url: &str) -> String {
    if document_url.is_empty() {
        return String::new();
    }
    diting_runtime::whatwg_url_origin_str(document_url).unwrap_or_else(|| "null".to_string())
}

fn http_host(u: &url::Url) -> String {
    match u.port_or_known_default() {
        Some(port) => format!("{}:{}", u.host_str().unwrap_or_default(), port),
        None => u.host_str().unwrap_or_default().to_string(),
    }
}

/// 16 random bytes, base64 — the RFC 6455 client key (tungstenite verifies
/// the response's Sec-WebSocket-Accept against exactly this value).
fn generate_ws_key() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable");
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Resolves with the next wire → JS event (open / message / error / close).
/// Parks the op on the inbound channel when nothing is buffered — tokio's
/// mpsc wakes the registered waker on send, which is the isolate's own
/// poll driver, so the JS `await` resumes without any manual bridge.
enum Taken {
    Event(WsInbound),
    Dead,
    Pending,
}

/// Free body of `op_ws_next_message` — the hand glue (`diting_js::async_glue`)
/// calls this with the SharedState cell directly (10d flip: the #[op2]
/// wrapper died with the deno host).
pub(crate) async fn op_ws_next_message_body(gs_cell: SharedState, id: u64) -> String {
    if tokio::runtime::Handle::try_current().is_err() {
        return WsInbound::Close(1006, String::new(), false).to_json();
    }
    let id = u32::try_from(id).unwrap_or(0);
    std::future::poll_fn(move |cx| {
        let mut gs = gs_cell.borrow_mut();
        // Extract the event under one borrow scope; the delivery side effects
        // (network-log push, registry removal) need their own `&mut JsState`.
        let taken = {
            let reg = &mut gs.ws_registry;
            match reg.sockets.get_mut(&id) {
                None => Taken::Dead,
                Some(sock) => {
                    let mut rx = sock.inbound.borrow_mut();
                    match rx.poll_recv(cx) {
                        Poll::Ready(Some(ev)) => {
                            // Saturating decrement: connect-error and write_done events bypass
                            // `deliver()` so `inbound_count`/`inbound_bytes` may already be 0.
                            if ev.counts_toward_backpressure() {
                                let sz = ev.payload_bytes();
                                let _ = sock.inbound_count.try_update(
                                    Ordering::Relaxed,
                                    Ordering::Relaxed,
                                    |n| Some(n.saturating_sub(1)),
                                );
                                let _ = sock.inbound_bytes.try_update(
                                    Ordering::Relaxed,
                                    Ordering::Relaxed,
                                    |n| Some(n.saturating_sub(sz)),
                                );
                                sock.inbound_notify.notify_one();
                            }
                            Taken::Event(ev)
                        }
                        Poll::Ready(None) => Taken::Dead,
                        Poll::Pending => Taken::Pending,
                    }
                }
            }
        };
        match taken {
            Taken::Event(ev) => Poll::Ready(finish_event(&mut gs, id, ev)),
            Taken::Dead => {
                // Retire the dead socket slot so WS_SOCKET_CAP is never leaked
                // when the IO task exits without sending WsInbound::Close.
                gs.ws_registry.sockets.remove(&id);
                Poll::Ready(WsInbound::Close(1006, String::new(), false).to_json())
            }
            Taken::Pending => Poll::Pending,
        }
    })
    .await
}

/// Side effects on delivery: the 101 goes into the script-initiated network
/// log, and a terminal close retires the registry entry (the JS pump stops
/// after `close`, so delivery is the one reliable sweep point).
fn finish_event(gs: &mut super::ops::JsState, id: u32, ev: WsInbound) -> String {
    let json = ev.to_json();
    if matches!(ev, WsInbound::Open { .. })
        && let Some(sock) = gs.ws_registry.sockets.get(&id)
    {
        let mut headers = HashMap::new();
        headers.insert("upgrade".to_string(), "websocket".to_string());
        // #97: the RFC 6455 handshake line every WS open provably sent
        // — the one request-header fact the wire exchange guarantees.
        let request_headers = HashMap::from([
            ("upgrade".to_string(), "websocket".to_string()),
            ("connection".to_string(), "Upgrade".to_string()),
        ]);
        gs.push_js_network_event(super::ops::JsNetworkEvent {
            request_id: format!("ws-{id}"),
            url: sock.url.clone(),
            method: "GET".to_string(),
            status: 101,
            response_headers: headers,
            request_headers,
            body_size: 0,
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
            // The row is stamped at handshake completion (#229); the
            // dispatch time is not plumbed through the WS face, so it
            // reads as an instantaneous request (duration 0).
            started: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64(),
            error: None,
            failure: None,
            // A WebSocket open never redirects — the upgrade is 101 or
            // the open fails.
            final_url: sock.url.clone(),
            redirects: Vec::new(),
            post_data: None,
        });
    }
    if matches!(ev, WsInbound::Close(..)) {
        gs.ws_registry.sockets.remove(&id);
    }
    json
}

#[diting_op]
pub(crate) fn op_ws_send(state: &OpState, id: u32, #[string] kind: &str, #[string] payload: &str) {
    let gs_rc = state.borrow::<SharedState>().clone();
    let gs = gs_rc.borrow();
    let Some(sock) = gs.ws_registry.sockets.get(&id) else {
        return;
    };
    if sock.outbound_budget.frames.load(Ordering::Relaxed) >= WS_OUTBOUND_MAX_FRAMES {
        return;
    }
    let cur = sock.outbound_budget.bytes.load(Ordering::Relaxed);
    let est_len = if kind == "binary" {
        (payload.len() / 4).saturating_mul(3)
    } else {
        payload.len()
    };
    if cur.saturating_add(est_len) > WS_OUTBOUND_MAX_BYTES {
        return;
    }
    let (msg, byte_len) = if kind == "binary" {
        use base64::Engine as _;
        match base64::engine::general_purpose::STANDARD.decode(payload) {
            Ok(bytes) => {
                let n = bytes.len();
                (WsOutbound::Binary(bytes), n)
            }
            Err(_) => return,
        }
    } else {
        let s = payload.to_string();
        let n = s.len();
        (WsOutbound::Text(s), n)
    };
    if cur.saturating_add(byte_len) > WS_OUTBOUND_MAX_BYTES {
        return;
    }
    sock.outbound_budget.frames.fetch_add(1, Ordering::Relaxed);
    sock.outbound_budget
        .bytes
        .fetch_add(byte_len, Ordering::Relaxed);
    if sock.outbound_tx.send(msg).is_err() {
        sock.outbound_budget.release(byte_len);
    }
}

#[diting_op]
pub(crate) fn op_ws_close(state: &OpState, id: u32, code: u16, #[string] reason: &str) {
    let gs_rc = state.borrow::<SharedState>().clone();
    let gs = gs_rc.borrow();
    if let Some(sock) = gs.ws_registry.sockets.get(&id) {
        // Deduplicate close frames and enforce RFC 6455's 123-byte close-reason ceiling.
        if sock.close_sent.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut cut = reason.len().min(WS_MAX_CLOSE_REASON_BYTES);
        while cut > 0 && !reason.is_char_boundary(cut) {
            cut -= 1;
        }
        let _ = sock
            .outbound_tx
            .send(WsOutbound::Close(code, reason[..cut].to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::{UpgradeHeaderCaser, parse_proxy_endpoint};

    #[test]
    fn parse_proxy_endpoint_handles_trailing_slash_and_credentials() {
        let ep = parse_proxy_endpoint("http://alice:p%40ss@127.0.0.1:7890/", 8080).unwrap();
        assert_eq!(ep.host, "127.0.0.1");
        assert_eq!(ep.port, 7890);
        assert_eq!(ep.auth, Some(("alice".into(), "p@ss".into())));

        let ep2 = parse_proxy_endpoint("socks5h://proxy.local/", 1080).unwrap();
        assert_eq!(ep2.host, "proxy.local");
        assert_eq!(ep2.port, 1080);
        assert_eq!(ep2.auth, None);
    }

    #[test]
    fn upgrade_header_caser_canonicalizes_ws_headers_and_preserves_body() {
        let raw = concat!(
            "GET /ws-echo?handshakeHeaders=1 HTTP/1.1\r\n",
            "Host: 127.0.0.1:8080\r\n",
            "origin: http://127.0.0.1:8080\r\n",
            "user-agent: Mozilla/5.0\r\n",
            "accept-language: en-US,en;q=0.9\r\n",
            "cookie: smoke_ws_header_case=1\r\n",
            "sec-websocket-protocol: smoke\r\n",
            "sec-websocket-key: abc==\r\n",
            "\r\n",
            "user-agent: untouched-frame-body"
        )
        .as_bytes();

        let expected = concat!(
            "GET /ws-echo?handshakeHeaders=1 HTTP/1.1\r\n",
            "Host: 127.0.0.1:8080\r\n",
            "Origin: http://127.0.0.1:8080\r\n",
            "User-Agent: Mozilla/5.0\r\n",
            "Accept-Language: en-US,en;q=0.9\r\n",
            "Cookie: smoke_ws_header_case=1\r\n",
            "Sec-WebSocket-Protocol: smoke\r\n",
            "Sec-WebSocket-Key: abc==\r\n",
            "\r\n",
            "user-agent: untouched-frame-body"
        )
        .as_bytes();

        let mut single = UpgradeHeaderCaser::default();
        assert_eq!(single.rewrite(raw), expected);
        assert!(single.is_done());

        // Chunked across arbitrary 5-byte boundaries must produce the exact same bytes.
        let mut chunked = UpgradeHeaderCaser::default();
        let mut out = Vec::new();
        for chunk in raw.chunks(5) {
            out.extend_from_slice(&chunked.rewrite(chunk));
        }
        assert_eq!(out, expected);
        assert!(chunked.is_done());
    }

    #[test]
    fn round53_ws_samesite_cookies_blocked_cross_site_and_origin_serialized() {
        let jar = Some(std::sync::Arc::new(diting_net::cookies::CookieJar::new()));
        let bank_https = url::Url::parse("https://bank.example/").unwrap();
        jar.as_ref()
            .unwrap()
            .set_cookie("strict=s1; Path=/; Secure; SameSite=Strict", &bank_https);
        jar.as_ref()
            .unwrap()
            .set_cookie("lax=l1; Path=/; Secure; SameSite=Lax", &bank_https);
        jar.as_ref()
            .unwrap()
            .set_cookie("none=n1; Path=/; Secure; SameSite=None", &bank_https);

        let ws_url = url::Url::parse("wss://bank.example/ws").unwrap();

        // Same-site document receives all three cookies.
        let same = super::translated_cookie_header(&ws_url, "https://bank.example/app", &jar);
        assert!(
            same.contains("strict=s1"),
            "same-site missing strict: {same}"
        );
        assert!(same.contains("lax=l1"), "same-site missing lax: {same}");
        assert!(same.contains("none=n1"), "same-site missing none: {same}");

        // Cross-site document must NOT receive SameSite=Strict or SameSite=Lax (CSWSH).
        let cross = super::translated_cookie_header(&ws_url, "https://evil.example/x", &jar);
        assert!(
            !cross.contains("strict=s1"),
            "cross-site leaked strict: {cross}"
        );
        assert!(!cross.contains("lax=l1"), "cross-site leaked lax: {cross}");
        assert!(
            cross.contains("none=n1"),
            "cross-site missing SameSite=None: {cross}"
        );

        // Opaque document (data:/file:) is treated as cross-site.
        let opaque = super::translated_cookie_header(&ws_url, "data:text/html,hi", &jar);
        assert!(!opaque.contains("strict=s1"));
        assert!(!opaque.contains("lax=l1"));
        assert!(opaque.contains("none=n1"));

        // Origin serialization handles http/https, blob:, and opaque schemes per RFC 6455.
        assert_eq!(
            super::origin_of("https://app.example:8443/p"),
            "https://app.example:8443"
        );
        assert_eq!(
            super::origin_of("blob:https://app.example/uuid"),
            "https://app.example"
        );
        assert_eq!(super::origin_of("data:text/html,hi"), "null");
        assert_eq!(super::origin_of("file:///etc/passwd"), "null");
        assert_eq!(super::origin_of(""), "");
    }
}
