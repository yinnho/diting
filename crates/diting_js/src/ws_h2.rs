//! RFC 8441 WebSockets over HTTP/2 (Extended CONNECT) + ALPN-aware TLS dial.
//!
//! When a page opens `wss://`, we offer ALPN `["h2", "http/1.1"]` over BoringSSL
//! (`btls` / `tokio-btls`, using the same `webpki-root-certs` trust store as
//! `diting_wire`). If ALPN negotiates `h2` AND the peer advertises
//! `SETTINGS_ENABLE_CONNECT_PROTOCOL = 1`, we open a bidirectional HTTP/2
//! stream via `:method = CONNECT`, `:protocol = websocket`, and adapt the
//! `(SendStream, RecvStream)` pair into an `AsyncRead + AsyncWrite` transport
//! fed into `tokio_tungstenite::WebSocketStream::from_raw_socket`.
//!
//! If ALPN selects `http/1.1` (or `None`), the caller reuses the already-open
//! TLS stream for an HTTP/1.1 Upgrade. If ALPN selects `h2` but the peer does
//! not advertise `SETTINGS_ENABLE_CONNECT_PROTOCOL`, we signal `Unsupported` so
//! the caller falls back cleanly to HTTP/1.1 Upgrade.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::Duration;

use btls::ssl::{SslConnector, SslMethod, SslVerifyMode};
use btls::x509::store::{X509Store, X509StoreBuilder};
use btls::x509::X509;
use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::Notify;

/// ALPN wire list offering HTTP/2 first, then HTTP/1.1.
pub(crate) const ALPN_H2_HTTP1: &[u8] = b"\x02h2\x08http/1.1";
/// ALPN wire list offering HTTP/1.1 only (used when falling back after an H2
/// peer does not advertise `SETTINGS_ENABLE_CONNECT_PROTOCOL`).
pub(crate) const ALPN_HTTP1_ONLY: &[u8] = b"\x08http/1.1";

static WEBPKI_STORE: LazyLock<X509Store> = LazyLock::new(|| {
    let mut b = X509StoreBuilder::new().expect("X509StoreBuilder::new");
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        if let Ok(cert) = X509::from_der(der.as_ref()) {
            let _ = b.add_cert(cert);
        }
    }
    b.build()
});

/// Perform a BoringSSL client TLS handshake with an explicit ALPN protocol list.
pub(crate) async fn tls_upgrade_with_alpn<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    host: &str,
    verify_certs: bool,
    alpn: &[u8],
) -> Result<tokio_btls::SslStream<S>, String> {
    let mut builder = SslConnector::builder(SslMethod::tls())
        .map_err(|e| format!("TLS connector init failed: {e}"))?;
    builder.set_cert_store_ref(&WEBPKI_STORE);
    builder.set_verify(if verify_certs {
        SslVerifyMode::PEER
    } else {
        SslVerifyMode::NONE
    });
    builder
        .set_alpn_protos(alpn)
        .map_err(|e| format!("TLS ALPN configuration failed: {e}"))?;
    let mut cfg = builder
        .build()
        .configure()
        .map_err(|e| format!("TLS configure failed: {e}"))?;
    cfg.set_verify_hostname(verify_certs);
    let ssl = cfg
        .into_ssl(host)
        .map_err(|e| format!("TLS SSL init for '{host}' failed: {e}"))?;
    let mut tls = tokio_btls::SslStream::new(ssl, stream)
        .map_err(|e| format!("TLS stream creation failed: {e}"))?;
    Pin::new(&mut tls)
        .connect()
        .await
        .map_err(|e| format!("TLS handshake with '{host}' failed: {e}"))?;
    Ok(tls)
}

/// Returns `true` when the completed TLS handshake negotiated ALPN `"h2"`.
pub(crate) fn is_alpn_h2(tls: &tokio_btls::SslStream<TcpStream>) -> bool {
    tls.ssl().selected_alpn_protocol() == Some(b"h2")
}

fn h2_err_to_io(err: diting_wire_h2::Error) -> io::Error {
    if let Some(io_err) = err.get_io() {
        return io::Error::new(io_err.kind(), err.to_string());
    }
    io::Error::new(io::ErrorKind::BrokenPipe, err.to_string())
}

/// Adapts an established HTTP/2 Extended CONNECT stream (`SendStream` +
/// `RecvStream`) to `AsyncRead + AsyncWrite` for `tokio_tungstenite`.
pub(crate) struct H2WsIo {
    send: diting_wire_h2::SendStream<Bytes>,
    recv: diting_wire_h2::RecvStream,
    read_buf: Bytes,
    shutdown_sent: bool,
}

impl H2WsIo {
    pub(crate) fn new(
        send: diting_wire_h2::SendStream<Bytes>,
        recv: diting_wire_h2::RecvStream,
    ) -> Self {
        Self {
            send,
            recv,
            read_buf: Bytes::new(),
            shutdown_sent: false,
        }
    }
}

impl Drop for H2WsIo {
    fn drop(&mut self) {
        if !self.shutdown_sent {
            self.shutdown_sent = true;
            // Send clean END_STREAM so dropping the SendStream does not emit
            // an abrupt RST_STREAM(CANCEL) after a clean WebSocket Close frame.
            let _ = self.send.send_data(Bytes::new(), true);
        }
    }
}

impl AsyncRead for H2WsIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            if !self.read_buf.is_empty() {
                let n = self.read_buf.len().min(buf.remaining());
                let chunk = self.read_buf.split_to(n);
                buf.put_slice(&chunk);
                let _ = self.recv.flow_control().release_capacity(n);
                return Poll::Ready(Ok(()));
            }
            match self.recv.poll_data(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(h2_err_to_io(e))),
                Poll::Ready(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.read_buf = chunk;
                }
            }
        }
    }
}

impl AsyncWrite for H2WsIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if self.shutdown_sent {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "HTTP/2 WebSocket stream already shut down",
            )));
        }
        // Bound per-write reservation so large writes respect HTTP/2 flow
        // control incrementally (crucial for WebSocketStream backpressure).
        const MAX_CHUNK: usize = 64 * 1024;
        let want = buf.len().min(MAX_CHUNK);
        if self.send.capacity() == 0 {
            self.send.reserve_capacity(want);
        }
        let cap = loop {
            let cur = self.send.capacity();
            if cur > 0 {
                break cur;
            }
            match self.send.poll_capacity(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "HTTP/2 WebSocket stream closed",
                    )));
                }
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Err(h2_err_to_io(e))),
                Poll::Ready(Some(Ok(0))) => continue,
                Poll::Ready(Some(Ok(granted))) => break granted,
            }
        };
        let n = cap.min(buf.len());
        self.send
            .send_data(Bytes::copy_from_slice(&buf[..n]), false)
            .map_err(h2_err_to_io)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.shutdown_sent {
            self.shutdown_sent = true;
            let _ = self.send.send_data(Bytes::new(), true);
        }
        Poll::Ready(Ok(()))
    }
}

pub(crate) enum H2ConnectOutcome {
    Connected {
        io: H2WsIo,
        response_headers: http::HeaderMap,
    },
    /// Server did not advertise `SETTINGS_ENABLE_CONNECT_PROTOCOL = 1`.
    Unsupported,
}

fn build_h2_connect_uri(parsed: &url::Url) -> Result<http::Uri, String> {
    let mut clean = parsed.clone();
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    let rest = clean
        .as_str()
        .strip_prefix("wss://")
        .ok_or_else(|| format!("expected wss:// URL for HTTP/2 WebSocket, got '{clean}'"))?;
    let https_str = format!("https://{rest}");
    https_str
        .parse::<http::Uri>()
        .map_err(|e| format!("invalid HTTP/2 WebSocket URI '{https_str}': {e}"))
}

/// Pass-through I/O wrapper that signals once the server's initial HTTP/2
/// `SETTINGS` frame (RFC 9113 §3.5) has been read AND consumed by `h2`.
///
/// We avoid sending a `PING` to detect SETTINGS receipt because minimal H2
/// servers such as upstream `wptserve`'s `Http2WebTestRequestHandler` do not
/// flush stream-0 `PING ACK` responses in their receive loop until a stream
/// writes. Instead, once the first H2 frame (`9 + len` bytes) has been
/// delivered to `h2`, the *next* `poll_read` call occurs strictly after `h2`
/// has decoded and applied that `SETTINGS` frame to `SendRequest`.
struct InitialSettingsSniffIo<T> {
    inner: T,
    notify: Arc<Notify>,
    hdr: [u8; 9],
    hdr_len: usize,
    payload_rem: usize,
    settings_delivered: bool,
    notified: bool,
}

impl<T> InitialSettingsSniffIo<T> {
    fn new(inner: T, notify: Arc<Notify>) -> Self {
        Self {
            inner,
            notify,
            hdr: [0u8; 9],
            hdr_len: 0,
            payload_rem: 0,
            settings_delivered: false,
            notified: false,
        }
    }

    fn signal(&mut self) {
        if !self.notified {
            self.notified = true;
            self.notify.notify_one();
        }
    }
}

impl<T> Drop for InitialSettingsSniffIo<T> {
    fn drop(&mut self) {
        self.signal();
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for InitialSettingsSniffIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.settings_delivered {
            self.signal();
        }
        let before = buf.filled().len();
        let res = Pin::new(&mut self.inner).poll_read(cx, buf);
        if !self.settings_delivered {
            match &res {
                Poll::Ready(Ok(())) => {
                    let filled = &buf.filled()[before..];
                    if filled.is_empty() {
                        self.signal();
                    } else {
                        let mut off = 0usize;
                        while off < filled.len() && !self.settings_delivered {
                            if self.hdr_len < 9 {
                                let start = self.hdr_len;
                                let take = (9 - start).min(filled.len() - off);
                                self.hdr[start..start + take]
                                    .copy_from_slice(&filled[off..off + take]);
                                self.hdr_len = start + take;
                                off += take;
                                if self.hdr_len == 9 {
                                    let len = ((self.hdr[0] as usize) << 16)
                                        | ((self.hdr[1] as usize) << 8)
                                        | (self.hdr[2] as usize);
                                    self.payload_rem = len;
                                    if self.payload_rem == 0 {
                                        self.settings_delivered = true;
                                    }
                                }
                            } else {
                                let take = self.payload_rem.min(filled.len() - off);
                                self.payload_rem -= take;
                                off += take;
                                if self.payload_rem == 0 {
                                    self.settings_delivered = true;
                                }
                            }
                        }
                    }
                }
                Poll::Ready(Err(_)) => self.signal(),
                Poll::Pending => {}
            }
        }
        res
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for InitialSettingsSniffIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Complete an RFC 8441 Extended CONNECT WebSocket handshake over an ALPN-`h2`
/// TLS stream.
pub(crate) async fn connect_ws_h2(
    tls: tokio_btls::SslStream<TcpStream>,
    parsed: &url::Url,
    h1_request: &http::Request<()>,
    stream_mode: bool,
) -> Result<H2ConnectOutcome, String> {
    let mut h2_builder = diting_wire_h2::client::Builder::new();
    h2_builder.enable_push(false);
    if !stream_mode {
        h2_builder
            .initial_window_size(1024 * 1024)
            .initial_connection_window_size(2 * 1024 * 1024);
    }
    let got_settings = Arc::new(Notify::new());
    let sniff_io = InitialSettingsSniffIo::new(tls, Arc::clone(&got_settings));
    let (mut send_req, conn) = h2_builder
        .handshake::<_, Bytes>(sniff_io)
        .await
        .map_err(|e| format!("HTTP/2 handshake failed: {e}"))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    // Wait for the server's initial SETTINGS frame to be decoded and applied
    // by the H2 connection driver before checking ENABLE_CONNECT_PROTOCOL.
    let _ = tokio::time::timeout(Duration::from_secs(5), got_settings.notified()).await;

    if !send_req.is_extended_connect_protocol_enabled() {
        return Ok(H2ConnectOutcome::Unsupported);
    }

    send_req = send_req
        .ready()
        .await
        .map_err(|e| format!("HTTP/2 send_request not ready: {e}"))?;

    let uri = build_h2_connect_uri(parsed)?;
    let mut req_builder = http::Request::builder()
        .method(http::Method::CONNECT)
        .uri(uri);

    let mut has_ws_version = false;
    for (name, val) in h1_request.headers() {
        let lower = name.as_str();
        // Omit HTTP/1.1 connection-specific headers (forbidden in HTTP/2 per
        // RFC 9113 §8.2.2) and RFC 6455 Sec-WebSocket-Key (unused in RFC 8441).
        if matches!(
            lower,
            "host"
                | "upgrade"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "transfer-encoding"
                | "te"
                | "sec-websocket-key"
        ) {
            continue;
        }
        if lower == "sec-websocket-version" {
            has_ws_version = true;
        }
        req_builder = req_builder.header(name, val);
    }
    if !has_ws_version {
        req_builder = req_builder.header("sec-websocket-version", "13");
    }

    let mut req = req_builder
        .body(())
        .map_err(|e| format!("HTTP/2 WebSocket CONNECT request invalid: {e}"))?;
    req.extensions_mut()
        .insert(diting_wire_h2::ext::Protocol::from_static("websocket"));

    let (resp_fut, send_stream) = send_req
        .send_request(req, false)
        .map_err(|e| format!("HTTP/2 WebSocket CONNECT send failed: {e}"))?;
    // Release SendRequest so the background H2 Connection exits automatically
    // once this WebSocket stream finishes.
    drop(send_req);

    let resp = resp_fut
        .await
        .map_err(|e| format!("HTTP/2 WebSocket CONNECT response failed: {e}"))?;
    if resp.status() != http::StatusCode::OK {
        return Err(format!(
            "HTTP/2 WebSocket CONNECT rejected with status {}",
            resp.status()
        ));
    }
    let (parts, recv_stream) = resp.into_parts();
    Ok(H2ConnectOutcome::Connected {
        io: H2WsIo::new(send_stream, recv_stream),
        response_headers: parts.headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::protocol::{Message, Role};
    use tokio_tungstenite::WebSocketStream;

    #[test]
    fn build_h2_connect_uri_maps_wss_and_strips_userinfo() {
        let u = url::Url::parse("wss://alice:secret@example.com:8443/echo?foo=1").unwrap();
        let uri = build_h2_connect_uri(&u).unwrap();
        assert_eq!(uri.to_string(), "https://example.com:8443/echo?foo=1");

        let plain = url::Url::parse("ws://example.com/echo").unwrap();
        assert!(build_h2_connect_uri(&plain).is_err());
    }

    #[tokio::test]
    async fn initial_settings_sniff_signals_after_frame_delivery() {
        let (mut writer, reader) = tokio::io::duplex(64);
        let notify = Arc::new(Notify::new());
        let mut sniff = InitialSettingsSniffIo::new(reader, Arc::clone(&notify));

        // 9-byte SETTINGS frame header (length = 6, type = 0x04, flags = 0, stream = 0)
        // followed by a single 6-byte setting entry (ENABLE_CONNECT_PROTOCOL = 1).
        let frame: [u8; 15] = [
            0x00, 0x00, 0x06, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
            0x01,
        ];
        // Write split across two chunks to test incremental header/payload framing.
        writer.write_all(&frame[..5]).await.unwrap();
        let mut buf = [0u8; 5];
        sniff.read_exact(&mut buf).await.unwrap();
        assert!(!sniff.settings_delivered);

        writer.write_all(&frame[5..]).await.unwrap();
        let mut rest = [0u8; 10];
        sniff.read_exact(&mut rest).await.unwrap();
        assert!(sniff.settings_delivered);
        assert!(!sniff.notified);

        // Next read occurs strictly after h2 would have decoded SETTINGS, firing notify.
        drop(writer);
        let mut tail = [0u8; 1];
        let n = sniff.read(&mut tail).await.unwrap();
        assert_eq!(n, 0);
        assert!(sniff.notified);
        notify.notified().await;
    }

    #[tokio::test]
    async fn h2_ws_io_duplex_extended_connect_roundtrip() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(async move {
            let mut srv_builder = diting_wire_h2::server::Builder::new();
            srv_builder.enable_connect_protocol();
            let mut h2_srv = srv_builder.handshake(server_io).await.unwrap();
            let (req, mut respond) = h2_srv.accept().await.unwrap().unwrap();
            assert_eq!(req.method(), http::Method::CONNECT);
            assert_eq!(
                req.extensions()
                    .get::<diting_wire_h2::ext::Protocol>()
                    .map(|p| p.as_str()),
                Some("websocket")
            );
            let recv = req.into_body();
            let resp = http::Response::builder()
                .status(http::StatusCode::OK)
                .header("sec-websocket-protocol", "chat")
                .body(())
                .unwrap();
            let send = respond.send_response(resp, false).unwrap();

            // Keep driving the H2 server connection while echoing WS frames.
            tokio::spawn(async move { while let Some(Ok(_)) = h2_srv.accept().await {} });

            let mut ws_srv =
                WebSocketStream::from_raw_socket(H2WsIo::new(send, recv), Role::Server, None).await;
            while let Some(Ok(msg)) = ws_srv.next().await {
                match msg {
                    Message::Text(t) => ws_srv.send(Message::Text(t)).await.unwrap(),
                    Message::Binary(b) => ws_srv.send(Message::Binary(b)).await.unwrap(),
                    Message::Close(cf) => {
                        let _ = ws_srv.close(cf).await;
                        break;
                    }
                    _ => {}
                }
            }
        });

        let got_settings = Arc::new(Notify::new());
        let sniff = InitialSettingsSniffIo::new(client_io, Arc::clone(&got_settings));
        let (mut send_req, conn) = diting_wire_h2::client::Builder::new()
            .enable_push(false)
            .handshake::<_, Bytes>(sniff)
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });

        tokio::time::timeout(Duration::from_secs(2), got_settings.notified())
            .await
            .expect("initial SETTINGS delivered");
        assert!(send_req.is_extended_connect_protocol_enabled());

        send_req = send_req.ready().await.unwrap();
        let mut req = http::Request::builder()
            .method(http::Method::CONNECT)
            .uri("https://example.test/echo")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-protocol", "chat")
            .body(())
            .unwrap();
        req.extensions_mut()
            .insert(diting_wire_h2::ext::Protocol::from_static("websocket"));
        let (resp_fut, send) = send_req.send_request(req, false).unwrap();
        drop(send_req);

        let resp = resp_fut.await.unwrap();
        assert_eq!(resp.status(), http::StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("sec-websocket-protocol")
                .and_then(|v| v.to_str().ok()),
            Some("chat")
        );
        let recv = resp.into_body();
        let mut ws_cli =
            WebSocketStream::from_raw_socket(H2WsIo::new(send, recv), Role::Client, None).await;

        ws_cli
            .send(Message::Text("hello-rfc8441".into()))
            .await
            .unwrap();
        assert_eq!(
            ws_cli.next().await.unwrap().unwrap(),
            Message::Text("hello-rfc8441".into())
        );

        let bin = vec![0xDE, 0xAD, 0xBE, 0xEF];
        ws_cli
            .send(Message::Binary(bin.clone().into()))
            .await
            .unwrap();
        assert_eq!(
            ws_cli.next().await.unwrap().unwrap(),
            Message::Binary(bin.into())
        );

        ws_cli.close(None).await.unwrap();
        let _ = server_task.await;
    }
}
