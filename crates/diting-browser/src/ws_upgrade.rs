//! RFC 6455 HTTP/1.1 WebSocket upgrade extractor over `hyper::upgrade::OnUpgrade`
//! and `tokio-tungstenite 0.30`, replacing `axum`'s `ws` feature (which pinned
//! stale `base64 0.22` / `sha1 0.10` / `tokio-tungstenite 0.29` / `rand 0.9`).

use std::fmt;
use std::future::Future;

use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use sha1::{Digest as _, Sha1};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

pub use tokio_tungstenite::tungstenite::{Error as WsError, Message};

const WS_ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Rejection returned when an incoming HTTP request is not a valid RFC 6455
/// WebSocket upgrade request.
#[derive(Debug, Clone)]
pub struct WebSocketUpgradeRejection {
    status: StatusCode,
    message: &'static str,
}

impl WebSocketUpgradeRejection {
    fn bad_request(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }

    fn upgrade_required(message: &'static str) -> Self {
        Self {
            status: StatusCode::UPGRADE_REQUIRED,
            message,
        }
    }
}

impl fmt::Display for WebSocketUpgradeRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for WebSocketUpgradeRejection {}

impl IntoResponse for WebSocketUpgradeRejection {
    fn into_response(self) -> Response {
        (self.status, self.message).into_response()
    }
}

/// Axum extractor validating an RFC 6455 HTTP/1.1 WebSocket upgrade handshake.
#[must_use]
pub struct WebSocketUpgrade {
    config: WebSocketConfig,
    sec_websocket_key: HeaderValue,
    on_upgrade: OnUpgrade,
}

impl WebSocketUpgrade {
    pub fn max_message_size(mut self, max: usize) -> Self {
        self.config.max_message_size = Some(max);
        self
    }

    pub fn max_frame_size(mut self, max: usize) -> Self {
        self.config.max_frame_size = Some(max);
        self
    }

    #[must_use = "to complete the WebSocket handshake, this response must be returned"]
    pub fn on_upgrade<C, Fut>(self, callback: C) -> Response
    where
        C: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let on_upgrade = self.on_upgrade;
        let config = self.config;
        tokio::spawn(async move {
            let Ok(upgraded) = on_upgrade.await else {
                return;
            };
            let io = TokioIo::new(upgraded);
            let inner = WebSocketStream::from_raw_socket(io, Role::Server, Some(config)).await;
            callback(WebSocket { inner }).await;
        });

        let accept = compute_accept_key(self.sec_websocket_key.as_bytes().trim_ascii());
        let accept_val = HeaderValue::from_str(&accept).expect("base64 digest is ASCII");
        Response::builder()
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header(header::CONNECTION, HeaderValue::from_static("upgrade"))
            .header(header::UPGRADE, HeaderValue::from_static("websocket"))
            .header(header::SEC_WEBSOCKET_ACCEPT, accept_val)
            .body(Body::empty())
            .expect("valid 101 Switching Protocols response")
    }
}

impl<S: Send + Sync> FromRequestParts<S> for WebSocketUpgrade {
    type Rejection = WebSocketUpgradeRejection;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if parts.method != Method::GET {
            return Err(WebSocketUpgradeRejection::bad_request(
                "WebSocket upgrade requires GET method",
            ));
        }
        if !header_has_token(&parts.headers, header::CONNECTION, "upgrade") {
            return Err(WebSocketUpgradeRejection::bad_request(
                "`Connection` header did not include `upgrade`",
            ));
        }
        if !header_has_token(&parts.headers, header::UPGRADE, "websocket") {
            return Err(WebSocketUpgradeRejection::bad_request(
                "`Upgrade` header did not include `websocket`",
            ));
        }
        let version_ok = parts
            .headers
            .get(header::SEC_WEBSOCKET_VERSION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim() == "13");
        if !version_ok {
            return Err(WebSocketUpgradeRejection::bad_request(
                "`Sec-WebSocket-Version` header must be `13`",
            ));
        }
        let sec_websocket_key = parts
            .headers
            .get(header::SEC_WEBSOCKET_KEY)
            .filter(|v| !v.as_bytes().trim_ascii().is_empty())
            .cloned()
            .ok_or_else(|| {
                WebSocketUpgradeRejection::bad_request(
                    "missing or empty `Sec-WebSocket-Key` header",
                )
            })?;
        let on_upgrade = parts.extensions.remove::<OnUpgrade>().ok_or_else(|| {
            WebSocketUpgradeRejection::upgrade_required(
                "connection cannot be upgraded to WebSocket",
            )
        })?;

        Ok(Self {
            config: WebSocketConfig::default(),
            sec_websocket_key,
            on_upgrade,
        })
    }
}

/// Server-side WebSocket stream wrapping `tokio_tungstenite::WebSocketStream`.
#[derive(Debug)]
pub struct WebSocket {
    inner: WebSocketStream<TokioIo<Upgraded>>,
}

impl WebSocket {
    pub async fn recv(&mut self) -> Option<Result<Message, WsError>> {
        loop {
            match self.inner.next().await {
                Some(Ok(Message::Frame(_))) => continue,
                other => return other,
            }
        }
    }

    pub async fn send(&mut self, msg: Message) -> Result<(), WsError> {
        self.inner.send(msg).await
    }
}

fn header_has_token(headers: &HeaderMap, name: HeaderName, expected: &str) -> bool {
    headers.get_all(name).iter().any(|val| {
        val.to_str().ok().is_some_and(|s| {
            s.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case(expected))
        })
    })
}

fn compute_accept_key(key: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key);
    hasher.update(WS_ACCEPT_GUID);
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::Request;
    use axum::routing::any;
    use tower::ServiceExt as _;

    #[test]
    fn rfc6455_accept_key_matches_spec_vector() {
        // RFC 6455 §1.3 / §4.2.2 test vector.
        assert_eq!(
            compute_accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn rejects_invalid_and_non_upgradable_requests() {
        let app = Router::new().route(
            "/ws",
            any(|ws: WebSocketUpgrade| async move { ws.on_upgrade(|_| async {}) }),
        );

        let send = |req: Request<Body>| {
            let app = app.clone();
            async move { app.oneshot(req).await.unwrap().status() }
        };

        // Non-GET method
        let req = Request::builder()
            .method(Method::POST)
            .uri("/ws")
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::BAD_REQUEST);

        // Missing Connection: upgrade
        let req = Request::builder()
            .uri("/ws")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::BAD_REQUEST);

        // Missing Upgrade: websocket
        let req = Request::builder()
            .uri("/ws")
            .header(header::CONNECTION, "upgrade")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::BAD_REQUEST);

        // Wrong Sec-WebSocket-Version
        let req = Request::builder()
            .uri("/ws")
            .header(header::CONNECTION, "keep-alive, Upgrade")
            .header(header::UPGRADE, "WebSocket")
            .header(header::SEC_WEBSOCKET_VERSION, "12")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::BAD_REQUEST);

        // Empty Sec-WebSocket-Key
        let req = Request::builder()
            .uri("/ws")
            .header(header::CONNECTION, "keep-alive, Upgrade")
            .header(header::UPGRADE, "WebSocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "   ")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::BAD_REQUEST);

        // Valid headers, but oneshot request has no hyper OnUpgrade extension
        let req = Request::builder()
            .uri("/ws")
            .header(header::CONNECTION, "keep-alive, Upgrade")
            .header(header::UPGRADE, "WebSocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(req).await, StatusCode::UPGRADE_REQUIRED);
    }

    #[tokio::test]
    async fn live_loopback_ws_echo_roundtrip() {
        let app = Router::new().route(
            "/echo",
            axum::routing::get(|ws: WebSocketUpgrade| async move {
                ws.max_message_size(1024 * 1024)
                    .max_frame_size(256 * 1024)
                    .on_upgrade(|mut sock| async move {
                        while let Some(Ok(msg)) = sock.recv().await {
                            match msg {
                                Message::Text(_) | Message::Binary(_) => {
                                    if sock.send(msg).await.is_err() {
                                        break;
                                    }
                                }
                                Message::Close(_) => break,
                                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                            }
                        }
                    })
            }),
        );

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (mut client, resp) = tokio_tungstenite::connect_async(format!("ws://{addr}/echo"))
            .await
            .expect("WS handshake succeeds");
        assert_eq!(resp.status(), StatusCode::SWITCHING_PROTOCOLS);
        assert!(resp.headers().contains_key(header::SEC_WEBSOCKET_ACCEPT));

        client
            .send(Message::Text("hello rfc6455".into()))
            .await
            .unwrap();
        let echoed = client.next().await.unwrap().unwrap();
        assert_eq!(echoed, Message::Text("hello rfc6455".into()));

        let bin = axum::body::Bytes::from_static(b"\x01\x02\x03\xff");
        client.send(Message::Binary(bin.clone())).await.unwrap();
        let echoed = client.next().await.unwrap().unwrap();
        assert_eq!(echoed, Message::Binary(bin));

        let ping = axum::body::Bytes::from_static(b"ping!");
        client.send(Message::Ping(ping.clone())).await.unwrap();
        let pong = client.next().await.unwrap().unwrap();
        assert_eq!(pong, Message::Pong(ping));

        client.close(None).await.unwrap();
        server.abort();
    }
}
