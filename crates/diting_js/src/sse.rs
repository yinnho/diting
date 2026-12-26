//! Page-facing streaming Server-Sent Events (SSE) transport for `EventSource`.
//!
//! Mirrors `diting_js::ws` architecture: a small `SseRegistry` inside `JsState`
//! (op land) plus one tokio IO task per live `EventSource` connection that
//! streams response bytes via `diting_wire::Response::chunk()`, parses HTML
//! §9.2.6 event blocks incrementally (handling split UTF-8 codepoints and
//! `\r\n`/`\r`/`\n` line endings), and closes the underlying TCP connection
//! immediately when JS calls `op_sse_close`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use diting_ops::diting_op;
use diting_runtime::state::OpState;
use tokio::sync::{mpsc, oneshot};

use super::ops::SharedState;

const SSE_STREAM_CAP: usize = 16;
const SSE_INBOUND_CAP: usize = 512;
const SSE_INBOUND_MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_SSE_PENDING_EVENTS: usize = 4096;
const MAX_SSE_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SSE_EVENT_NAME_BYTES: usize = 4 * 1024;
const MAX_SSE_LAST_EVENT_ID_BYTES: usize = 64 * 1024;
const SSE_MAX_REDIRECTS: usize = 20;
const SSE_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn sse_doc_origin(doc_url: &str) -> Option<String> {
    if doc_url.is_empty() {
        return None;
    }
    Some(diting_runtime::whatwg_url_origin_str(doc_url).unwrap_or_else(|| "null".to_string()))
}

fn sse_site_url(doc_url: &str) -> Option<url::Url> {
    let inner = doc_url
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("blob:"))
        .map(|_| &doc_url[5..])
        .unwrap_or(doc_url);
    url::Url::parse(inner)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}

fn sanitize_last_event_id(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0' | '\x7f'))
        .collect();
    if clean.len() <= MAX_SSE_LAST_EVENT_ID_BYTES {
        clean
    } else {
        let mut end = MAX_SSE_LAST_EVENT_ID_BYTES;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        clean[..end].to_string()
    }
}

fn sse_cors_allows_response(
    headers: &diting_net::wire::header::HeaderMap,
    eff_origin: &str,
    with_credentials: bool,
) -> bool {
    let acao = super::ops::combined_cors_header_value(headers, "access-control-allow-origin");
    let acac = super::ops::combined_cors_header_value(headers, "access-control-allow-credentials");
    let creds = if with_credentials {
        super::ops::FetchCredentials::Include
    } else {
        super::ops::FetchCredentials::SameOrigin
    };
    super::ops::cors_response_allows(creds, eff_origin, &acao, &acac)
}

pub(crate) enum SseInbound {
    Open {
        origin: String,
    },
    Event {
        event_name: String,
        data: String,
        last_id: Arc<str>,
        retry_ms: Option<u64>,
    },
    Error {
        fatal: bool,
    },
    CspBlocked {
        next_url: String,
    },
    Eof {
        retry_ms: Option<u64>,
    },
}

impl SseInbound {
    fn payload_bytes(&self) -> usize {
        match self {
            SseInbound::Event {
                event_name, data, ..
            } => event_name
                .len()
                .saturating_add(data.len())
                .saturating_add(64),
            _ => 0,
        }
    }

    pub(crate) fn to_json(&self) -> String {
        match self {
            SseInbound::Open { origin } => {
                serde_json::json!({ "kind": "open", "origin": origin }).to_string()
            }
            SseInbound::Event {
                event_name,
                data,
                last_id,
                retry_ms,
            } => {
                let mut obj = serde_json::Map::new();
                obj.insert("kind".into(), "event".into());
                obj.insert("eventName".into(), event_name.clone().into());
                obj.insert("data".into(), data.clone().into());
                obj.insert("lastEventId".into(), (&**last_id).into());
                if let Some(ms) = retry_ms {
                    obj.insert("retry".into(), (*ms).into());
                }
                serde_json::Value::Object(obj).to_string()
            }
            SseInbound::Error { fatal } => {
                format!("{{\"kind\":\"error\",\"fatal\":{fatal}}}")
            }
            SseInbound::CspBlocked { next_url } => serde_json::json!({
                "kind": "error",
                "fatal": true,
                "cspBlockedUrl": next_url
            })
            .to_string(),
            SseInbound::Eof { retry_ms } => match retry_ms {
                Some(ms) => serde_json::json!({ "kind": "eof", "retry": ms }).to_string(),
                None => "{\"kind\":\"eof\"}".to_string(),
            },
        }
    }
}

pub(crate) struct SseConn {
    pub inbound: Rc<RefCell<mpsc::Receiver<SseInbound>>>,
    pub inbound_bytes: Arc<AtomicUsize>,
    pub abort_tx: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub(crate) struct SseRegistry {
    pub conns: HashMap<u32, SseConn>,
    pub next_id: u32,
}

fn sse_err_json(msg: &str, fatal: bool) -> String {
    serde_json::json!({ "error": msg, "fatal": fatal }).to_string()
}

struct SseParser {
    utf8_carry: Vec<u8>,
    line_buf: String,
    saw_cr: bool,
    event_name: String,
    data_lines: Vec<String>,
    data_bytes: usize,
    last_id: Arc<str>,
    retry_ms: Option<u64>,
    bom_checked: bool,
    overflowed: bool,
}

impl SseParser {
    fn new(initial_last_id: String) -> Self {
        Self {
            utf8_carry: Vec::new(),
            line_buf: String::new(),
            saw_cr: false,
            event_name: String::new(),
            data_lines: Vec::new(),
            data_bytes: 0,
            last_id: Arc::from(initial_last_id.as_str()),
            retry_ms: None,
            bom_checked: false,
            overflowed: false,
        }
    }

    /// Feed raw bytes from the HTTP stream. Returns `false` if a line or
    /// accumulated event exceeded the safety cap (caller must terminate with
    /// a fatal error instead of growing host memory without bound).
    fn feed_bytes(&mut self, chunk: &[u8], out: &mut Vec<SseInbound>) -> bool {
        if self.overflowed {
            return false;
        }
        if chunk.is_empty() {
            return true;
        }
        let mut bytes = if self.utf8_carry.is_empty() {
            chunk.to_vec()
        } else {
            let mut merged = std::mem::take(&mut self.utf8_carry);
            merged.extend_from_slice(chunk);
            merged
        };
        if !self.bom_checked {
            const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
            if bytes.len() < BOM.len() && BOM.starts_with(&bytes) {
                // Hold back a 1- or 2-byte prefix of a split UTF-8 BOM until
                // the rest arrives so it isn't leaked into the first field name.
                self.utf8_carry = bytes;
                return true;
            }
            self.bom_checked = true;
            if bytes.starts_with(&BOM) {
                bytes.drain(..3);
            }
        }
        // Hold back any incomplete trailing UTF-8 sequence.
        let mut cut = bytes.len();
        let start_back = bytes.len().saturating_sub(4);
        for i in (start_back..bytes.len()).rev() {
            let b = bytes[i];
            if (b & 0xC0) == 0x80 {
                continue;
            }
            let need = if b < 0x80 {
                0
            } else if b < 0xE0 {
                1
            } else if b < 0xF0 {
                2
            } else {
                3
            };
            if i + need + 1 > bytes.len() {
                cut = i;
            }
            break;
        }
        if cut < bytes.len() {
            self.utf8_carry = bytes.split_off(cut);
        }
        let text = String::from_utf8_lossy(&bytes);
        for ch in text.chars() {
            if self.saw_cr {
                self.saw_cr = false;
                if ch == '\n' {
                    continue;
                }
            }
            if ch == '\r' {
                self.saw_cr = true;
                if !self.finish_line(out) {
                    return false;
                }
            } else if ch == '\n' {
                if !self.finish_line(out) {
                    return false;
                }
            } else {
                if self.line_buf.len().saturating_add(ch.len_utf8()) > MAX_SSE_LINE_BYTES {
                    self.overflowed = true;
                    return false;
                }
                self.line_buf.push(ch);
            }
        }
        true
    }

    fn finish_line(&mut self, out: &mut Vec<SseInbound>) -> bool {
        let line = std::mem::take(&mut self.line_buf);
        if line.is_empty() {
            self.dispatch(out);
            return true;
        }
        if line.starts_with(':') {
            return true;
        }
        let (field, mut val) = match line.find(':') {
            Some(idx) => (&line[..idx], &line[idx + 1..]),
            None => (line.as_str(), ""),
        };
        if let Some(stripped) = val.strip_prefix(' ') {
            val = stripped;
        }
        match field {
            "event" => {
                if val.len() > MAX_SSE_EVENT_NAME_BYTES {
                    self.overflowed = true;
                    return false;
                }
                self.event_name = val.to_string();
            }
            "data" => {
                self.data_bytes = self.data_bytes.saturating_add(val.len()).saturating_add(1);
                if self.data_bytes > MAX_SSE_EVENT_BYTES {
                    self.overflowed = true;
                    return false;
                }
                self.data_lines.push(val.to_string());
            }
            "id" if !val.contains('\0') => {
                if val.len() > MAX_SSE_LAST_EVENT_ID_BYTES {
                    self.overflowed = true;
                    return false;
                }
                self.last_id = Arc::from(val);
            }
            "retry" if !val.is_empty() && val.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(ms) = val.parse::<u64>() {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
        if out.len() > MAX_SSE_PENDING_EVENTS {
            self.overflowed = true;
            return false;
        }
        true
    }

    fn dispatch(&mut self, out: &mut Vec<SseInbound>) {
        self.data_bytes = 0;
        if self.data_lines.is_empty() {
            self.event_name.clear();
            return;
        }
        let event_name = if self.event_name.is_empty() {
            "message".to_string()
        } else {
            std::mem::take(&mut self.event_name)
        };
        let data = std::mem::take(&mut self.data_lines).join("\n");
        let retry_ms = self.retry_ms.take();
        out.push(SseInbound::Event {
            event_name,
            data,
            last_id: Arc::clone(&self.last_id),
            retry_ms,
        });
    }
}

async fn send_inbound(
    in_tx: &mpsc::Sender<SseInbound>,
    inbound_bytes: &AtomicUsize,
    abort_rx: &mut oneshot::Receiver<()>,
    ev: SseInbound,
) -> bool {
    let bytes = ev.payload_bytes();
    if bytes > 0 {
        let prev = inbound_bytes.fetch_add(bytes, Ordering::AcqRel);
        if prev.saturating_add(bytes) > SSE_INBOUND_MAX_BYTES {
            inbound_bytes.fetch_sub(bytes, Ordering::Release);
            let _ = in_tx.try_send(SseInbound::Error { fatal: true });
            return false;
        }
    }
    let ok = tokio::select! {
        _ = &mut *abort_rx => false,
        res = in_tx.send(ev) => res.is_ok(),
    };
    if !ok && bytes > 0 {
        inbound_bytes.fetch_sub(bytes, Ordering::Release);
    }
    ok
}

#[optimize(size)]
pub(crate) async fn op_sse_open_body(
    gs_cell: SharedState,
    url: String,
    last_event_id: String,
    with_credentials: bool,
) -> String {
    if tokio::runtime::Handle::try_current().is_err() {
        return sse_err_json("no async runtime", true);
    }
    let parsed = match url::Url::parse(&url) {
        Ok(u) => u,
        Err(_) => return sse_err_json(&format!("invalid URL '{url}'"), true),
    };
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
        hc.record_sandbox_violation(format!("sandbox: blocked offline EventSource to {parsed}"));
        return sse_err_json("net::ERR_INTERNET_DISCONNECTED", true);
    }
    if let Err(e) = super::ops::validate_fetch_url_with_private(&parsed, allow_private_init) {
        return sse_err_json(&e, true);
    }
    let norm_url = parsed.as_str();
    let (
        http_client,
        cookie_jar,
        intercept_tx,
        doc_origin,
        doc_site_url,
        doc_url_parsed,
        csp,
        blocked_urls,
    ) = {
        let gs = gs_cell.borrow();
        if let Some(pattern) = gs
            .blocked_urls
            .iter()
            .find(|p| {
                *p == "*" || norm_url.contains(p.as_str()) || super::ops::glob_match(p, norm_url)
            })
            .cloned()
        {
            return sse_err_json(&format!("blocked by pattern: {pattern}"), true);
        }
        let doc_url_str = gs.document.url();
        let doc_url_parsed = url::Url::parse(&doc_url_str).ok();
        if !gs
            .csp
            .borrow()
            .allows_connect(doc_url_parsed.as_ref(), &parsed)
        {
            return sse_err_json("blocked by Content-Security-Policy connect-src", true);
        }
        if gs.sse_registry.conns.len() >= SSE_STREAM_CAP {
            return sse_err_json("too many open EventSource connections", true);
        }
        let csp = gs.csp.borrow().clone();
        (
            gs.http_client.clone(),
            gs.cookie_jar.clone(),
            gs.intercept_tx.clone(),
            sse_doc_origin(&doc_url_str),
            sse_site_url(&doc_url_str),
            doc_url_parsed,
            csp,
            gs.blocked_urls.clone(),
        )
    };
    let last_event_id = sanitize_last_event_id(&last_event_id);

    let (in_tx, in_rx) = mpsc::channel::<SseInbound>(SSE_INBOUND_CAP);
    let inbound_bytes = Arc::new(AtomicUsize::new(0));
    let inbound_bytes_task = Arc::clone(&inbound_bytes);
    let (abort_tx, mut abort_rx) = oneshot::channel::<()>();

    let id = {
        let mut gs = gs_cell.borrow_mut();
        loop {
            gs.sse_registry.next_id = gs.sse_registry.next_id.wrapping_add(1).max(1);
            if !gs.sse_registry.conns.contains_key(&gs.sse_registry.next_id) {
                break;
            }
        }
        let id = gs.sse_registry.next_id;
        gs.sse_registry.conns.insert(
            id,
            SseConn {
                inbound: Rc::new(RefCell::new(in_rx)),
                inbound_bytes,
                abort_tx: Some(abort_tx),
            },
        );
        id
    };

    tokio::spawn(async move {
        let mut cur_url = parsed;
        let mut tainted_origin = false;
        let mut ever_crossed_site = false;
        let resp = 'hop: {
            for hop in 0..=SSE_MAX_REDIRECTS {
                // Pre-vet auto-proxy host against SSRF before routing through
                // a proxy client that omits SsrfGuardResolver.
                let allow_priv = http_client
                    .as_ref()
                    .is_some_and(|hc| hc.allow_private_network)
                    || diting_net::env_allows_private_network();
                let explicit_proxy = http_client.as_ref().and_then(|hc| hc.proxy_url()).is_some();
                let mut force_direct = false;
                if !allow_priv
                    && !explicit_proxy
                    && diting_env::env_knobs::should_auto_proxy(cur_url.as_str())
                    && diting_env::env_knobs::proxy_from_env().is_some()
                {
                    match diting_net::client::ssrf::pre_vet_auto_proxy_host(&cur_url, false).await {
                        diting_net::client::ssrf::AutoProxyVet::Blocked(_) => {
                            let _ = send_inbound(
                                &in_tx,
                                &inbound_bytes_task,
                                &mut abort_rx,
                                SseInbound::Error { fatal: true },
                            )
                            .await;
                            return;
                        }
                        diting_net::client::ssrf::AutoProxyVet::DeferredDns => {
                            // Never route an unvetted host through the unguarded
                            // auto-proxy; force the direct SsrfGuardResolver client.
                            force_direct = true;
                        }
                        diting_net::client::ssrf::AutoProxyVet::Allowed => {}
                    }
                }
                // Route through the owning HttpClient's unified proxy router
                // (or fall back to the shared request client honoring dynamic
                // auto-proxy rules when no HttpClient is attached).
                let client = match &http_client {
                    Some(hc) if force_direct => hc.direct_request_client().await,
                    Some(hc) => match hc.request_client_vetted(cur_url.as_str()).await {
                        Ok(c) => c,
                        Err(_) => {
                            let _ = send_inbound(
                                &in_tx,
                                &inbound_bytes_task,
                                &mut abort_rx,
                                SseInbound::Error { fatal: true },
                            )
                            .await;
                            return;
                        }
                    },
                    None => {
                        let auto_proxy = if force_direct {
                            None
                        } else {
                            diting_env::env_knobs::should_auto_proxy(cur_url.as_str())
                                .then(diting_env::env_knobs::proxy_from_env)
                                .flatten()
                        };
                        match super::ops::cached_request_client_with_private(
                            auto_proxy.as_deref(),
                            allow_priv,
                        ) {
                            Ok(c) => c,
                            Err(_) => {
                                let _ = send_inbound(
                                    &in_tx,
                                    &inbound_bytes_task,
                                    &mut abort_rx,
                                    SseInbound::Error { fatal: false },
                                )
                                .await;
                                return;
                            }
                        }
                    }
                };
                let cur_origin = cur_url.origin().ascii_serialization();
                let same_origin = match doc_origin.as_deref() {
                    Some(orig) => !tainted_origin && orig != "null" && orig == cur_origin,
                    None => true,
                };
                let eff_origin = if tainted_origin {
                    "null"
                } else {
                    doc_origin.as_deref().unwrap_or("")
                };
                let needs_cors = !same_origin && doc_origin.is_some();
                let cross_site = match doc_site_url.as_ref() {
                    Some(d) => !diting_net::site::is_same_site(d, &cur_url),
                    None => doc_origin.is_some(),
                };
                if cross_site {
                    ever_crossed_site = true;
                }
                let send_ctx = diting_net::cookies::SendContext::subresource(ever_crossed_site);
                let cookie_header = if with_credentials || same_origin {
                    cookie_jar
                        .as_ref()
                        .map(|j| j.get_cookie_header_for(&cur_url, &send_ctx))
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };
                let mut req_headers = HashMap::new();
                req_headers.insert("Accept".to_string(), "text/event-stream".to_string());
                req_headers.insert("Cache-Control".to_string(), "no-cache".to_string());
                if needs_cors && !eff_origin.is_empty() {
                    req_headers.insert("Origin".to_string(), eff_origin.to_string());
                }
                if !last_event_id.is_empty() {
                    req_headers.insert("Last-Event-ID".to_string(), last_event_id.clone());
                }
                let mut intercept_hdr_override: Option<HashMap<String, String>> = None;
                if let Some(ref itx) = intercept_tx {
                    let (res_tx, res_rx) = oneshot::channel();
                    let mut pause_hdrs = req_headers.clone();
                    if let Some(ref c) = cookie_header {
                        pause_hdrs.insert("Cookie".to_string(), c.clone());
                    }
                    let sent = itx
                        .send(diting_net::InterceptedRequest {
                            url: cur_url.to_string(),
                            method: "GET".to_string(),
                            headers: pause_hdrs,
                            post_data: None,
                            resource_type: "EventSource".to_string(),
                            request_id: String::new(),
                            initial_url: None,
                            redirect_hops: Vec::new(),
                            response_status: None,
                            response_headers: None,
                            response_body: None,
                            resolver: res_tx,
                        })
                        .await;
                    if sent.is_ok() {
                        let timeout_ms =
                            diting_net::INTERCEPT_RESOLUTION_TIMEOUT_MS.load(Ordering::Relaxed);
                        let resolution = tokio::select! {
                            _ = &mut abort_rx => return,
                            r = tokio::time::timeout(
                                std::time::Duration::from_millis(timeout_ms),
                                res_rx,
                            ) => r.ok().and_then(Result::ok),
                        };
                        match resolution {
                            Some(diting_net::InterceptResolution::Fail { .. }) => {
                                let _ = send_inbound(
                                    &in_tx,
                                    &inbound_bytes_task,
                                    &mut abort_rx,
                                    SseInbound::Error { fatal: true },
                                )
                                .await;
                                return;
                            }
                            Some(diting_net::InterceptResolution::Fulfill {
                                status,
                                headers,
                                body,
                            }) => {
                                let ct_ok = headers
                                    .iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                                    .map(|(_, v)| v.as_str())
                                    .is_some_and(|ct| {
                                        ct.split(';')
                                            .next()
                                            .unwrap_or("")
                                            .trim()
                                            .eq_ignore_ascii_case("text/event-stream")
                                    });
                                if status != 200 || !ct_ok {
                                    let _ = send_inbound(
                                        &in_tx,
                                        &inbound_bytes_task,
                                        &mut abort_rx,
                                        SseInbound::Error { fatal: true },
                                    )
                                    .await;
                                    return;
                                }
                                let final_origin = cur_url.origin().ascii_serialization();
                                if !send_inbound(
                                    &in_tx,
                                    &inbound_bytes_task,
                                    &mut abort_rx,
                                    SseInbound::Open {
                                        origin: final_origin,
                                    },
                                )
                                .await
                                {
                                    return;
                                }
                                let mut parser = SseParser::new(last_event_id);
                                let mut pending = Vec::new();
                                if !parser.feed_bytes(&body, &mut pending) {
                                    let _ = send_inbound(
                                        &in_tx,
                                        &inbound_bytes_task,
                                        &mut abort_rx,
                                        SseInbound::Error { fatal: true },
                                    )
                                    .await;
                                    return;
                                }
                                for ev in pending.drain(..) {
                                    if !send_inbound(&in_tx, &inbound_bytes_task, &mut abort_rx, ev)
                                        .await
                                    {
                                        return;
                                    }
                                }
                                let _ = send_inbound(
                                    &in_tx,
                                    &inbound_bytes_task,
                                    &mut abort_rx,
                                    SseInbound::Eof {
                                        retry_ms: parser.retry_ms,
                                    },
                                )
                                .await;
                                return;
                            }
                            Some(diting_net::InterceptResolution::Continue {
                                url: new_url,
                                headers: new_headers,
                                ..
                            }) => {
                                if let Some(u) = new_url
                                    && let Ok(parsed_new) = url::Url::parse(&u)
                                {
                                    if super::ops::validate_fetch_url_with_private(
                                        &parsed_new,
                                        allow_priv,
                                    )
                                    .is_err()
                                    {
                                        let _ = send_inbound(
                                            &in_tx,
                                            &inbound_bytes_task,
                                            &mut abort_rx,
                                            SseInbound::Error { fatal: true },
                                        )
                                        .await;
                                        return;
                                    }
                                    cur_url = parsed_new;
                                }
                                if let Some(h) = new_headers {
                                    intercept_hdr_override = Some(h);
                                }
                            }
                            Some(diting_net::InterceptResolution::Auth { .. }) | None => {}
                        }
                    }
                }
                let mut req = client.get(cur_url.as_str());
                if let Some(ov_h) = intercept_hdr_override {
                    for (k, v) in ov_h {
                        req = req.header(&k, v.as_bytes());
                    }
                } else {
                    req = req
                        .header("Accept", "text/event-stream")
                        .header("Cache-Control", "no-cache");
                    if needs_cors && !eff_origin.is_empty() {
                        req = req.header("Origin", eff_origin);
                    }
                    if !last_event_id.is_empty() {
                        req = req.header("Last-Event-ID", last_event_id.as_bytes());
                    }
                    if let Some(c) = cookie_header
                        .as_deref()
                        .and_then(diting_net::cookies::cookie_header_value)
                    {
                        req = req.header("Cookie", c);
                    }
                }
                let r = tokio::select! {
                    _ = &mut abort_rx => return,
                    res = tokio::time::timeout(SSE_HANDSHAKE_TIMEOUT, req.send()) => match res {
                        Ok(Ok(r)) => r,
                        Ok(Err(_)) | Err(_) => {
                            let _ = send_inbound(
                                &in_tx,
                                &inbound_bytes_task,
                                &mut abort_rx,
                                SseInbound::Error { fatal: false },
                            )
                            .await;
                            return;
                        }
                    }
                };
                let status = r.status().as_u16();
                if diting_net::is_redirect_status(status) {
                    if needs_cors
                        && !sse_cors_allows_response(r.headers(), eff_origin, with_credentials)
                    {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    }
                    if (with_credentials || same_origin)
                        && let Some(jar) = cookie_jar.as_ref()
                    {
                        for val in r.headers().get_all(diting_net::wire::header::SET_COOKIE) {
                            if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
                                jar.set_cookie_in_context(s, &cur_url, &send_ctx, "sse");
                            }
                        }
                    }
                    if hop == SSE_MAX_REDIRECTS {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    }
                    let Some(loc) = r.headers().get("location").and_then(|v| v.to_str().ok())
                    else {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    };
                    let Ok(next_url) = cur_url.join(loc.trim()) else {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    };
                    if !csp.allows_connect(doc_url_parsed.as_ref(), &next_url) {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::CspBlocked {
                                next_url: next_url.to_string(),
                            },
                        )
                        .await;
                        return;
                    }
                    if super::ops::validate_fetch_url_with_private(&next_url, allow_priv).is_err()
                        || blocked_urls.iter().any(|p| {
                            p == "*"
                                || next_url.as_str().contains(p.as_str())
                                || super::ops::glob_match(p, next_url.as_str())
                        })
                    {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    }
                    if needs_cors && next_url.origin().ascii_serialization() != cur_origin {
                        tainted_origin = true;
                    }
                    cur_url = next_url;
                    continue;
                }
                if needs_cors
                    && !sse_cors_allows_response(r.headers(), eff_origin, with_credentials)
                {
                    let _ = send_inbound(
                        &in_tx,
                        &inbound_bytes_task,
                        &mut abort_rx,
                        SseInbound::Error { fatal: true },
                    )
                    .await;
                    return;
                }
                if (with_credentials || same_origin)
                    && let Some(jar) = cookie_jar.as_ref()
                {
                    for val in r.headers().get_all(diting_net::wire::header::SET_COOKIE) {
                        if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
                            jar.set_cookie_in_context(s, &cur_url, &send_ctx, "sse");
                        }
                    }
                }
                break 'hop r;
            }
            return;
        };
        let status = resp.status().as_u16();
        let ct_ok = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| {
                ct.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            });
        if status != 200 || !ct_ok {
            let _ = send_inbound(
                &in_tx,
                &inbound_bytes_task,
                &mut abort_rx,
                SseInbound::Error { fatal: true },
            )
            .await;
            return;
        }
        let final_origin = cur_url.origin().ascii_serialization();
        if !send_inbound(
            &in_tx,
            &inbound_bytes_task,
            &mut abort_rx,
            SseInbound::Open {
                origin: final_origin,
            },
        )
        .await
        {
            return;
        }
        let mut resp = resp;
        let mut parser = SseParser::new(last_event_id);
        let mut pending = Vec::new();
        loop {
            let chunk_res = tokio::select! {
                _ = &mut abort_rx => {
                    drop(resp);
                    return;
                }
                c = resp.chunk() => c,
            };
            match chunk_res {
                Ok(Some(bytes)) => {
                    if !parser.feed_bytes(&bytes, &mut pending) {
                        let _ = send_inbound(
                            &in_tx,
                            &inbound_bytes_task,
                            &mut abort_rx,
                            SseInbound::Error { fatal: true },
                        )
                        .await;
                        return;
                    }
                    for ev in pending.drain(..) {
                        if !send_inbound(&in_tx, &inbound_bytes_task, &mut abort_rx, ev).await {
                            return;
                        }
                    }
                }
                Ok(None) => {
                    let _ = send_inbound(
                        &in_tx,
                        &inbound_bytes_task,
                        &mut abort_rx,
                        SseInbound::Eof {
                            retry_ms: parser.retry_ms.take(),
                        },
                    )
                    .await;
                    return;
                }
                Err(_) => {
                    let _ = send_inbound(
                        &in_tx,
                        &inbound_bytes_task,
                        &mut abort_rx,
                        SseInbound::Error { fatal: false },
                    )
                    .await;
                    return;
                }
            }
        }
    });

    serde_json::json!({ "id": id }).to_string()
}

pub(crate) async fn op_sse_next_body(gs_cell: SharedState, id: u64) -> String {
    let Ok(id_u32) = u32::try_from(id) else {
        return SseInbound::Error { fatal: true }.to_json();
    };
    let (rx, inbound_bytes) = {
        let gs = gs_cell.borrow();
        let Some(conn) = gs.sse_registry.conns.get(&id_u32) else {
            return SseInbound::Error { fatal: true }.to_json();
        };
        (conn.inbound.clone(), Arc::clone(&conn.inbound_bytes))
    };
    let next = std::future::poll_fn(|cx| {
        let mut guard = rx.borrow_mut();
        guard.poll_recv(cx)
    })
    .await;
    match next {
        Some(ev) => {
            if let SseInbound::CspBlocked { ref next_url } = ev
                && let Ok(target) = url::Url::parse(next_url)
            {
                let gs = gs_cell.borrow();
                let doc_url_s = gs.document.url();
                let doc_ref_s = gs.document.referrer();
                let doc_u = url::Url::parse(&doc_url_s).ok();
                let ctx =
                    crate::security::ViolationCtx::simple(doc_u.as_ref(), &doc_url_s, &doc_ref_s);
                let _ = gs
                    .csp
                    .borrow_mut()
                    .check_url_and_record(ctx, "connect", &target, None, true);
            }
            let bytes = ev.payload_bytes();
            if bytes > 0 {
                let _ = inbound_bytes.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    Some(cur.saturating_sub(bytes))
                });
            }
            ev.to_json()
        }
        None => {
            gs_cell.borrow_mut().sse_registry.conns.remove(&id_u32);
            SseInbound::Eof { retry_ms: None }.to_json()
        }
    }
}

#[diting_op]
pub(crate) fn op_sse_close(state: &OpState, id: u32) {
    let gs = state.borrow::<SharedState>().clone();
    let conn = gs.borrow_mut().sse_registry.conns.remove(&id);
    if let Some(mut conn) = conn
        && let Some(tx) = conn.abort_tx.take()
    {
        let _ = tx.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_strips_split_utf8_bom_and_caps_oversized_lines() {
        let mut p = SseParser::new(String::new());
        let mut out = Vec::new();
        // UTF-8 BOM split across 1-byte and 2-byte TCP chunks must still strip cleanly.
        assert!(p.feed_bytes(&[0xEF], &mut out));
        assert!(p.feed_bytes(&[0xBB, 0xBF], &mut out));
        assert!(p.feed_bytes(b"data: hello\n\n", &mut out));
        assert_eq!(out.len(), 1);
        match &out[0] {
            SseInbound::Event { data, .. } => assert_eq!(data, "hello"),
            _ => panic!("expected Event"),
        }

        // Oversized line without newline must fail closed instead of growing unbounded.
        let mut p2 = SseParser::new(String::new());
        let big = vec![b'a'; 1024 * 1024];
        let mut ok = true;
        for _ in 0..20 {
            if !p2.feed_bytes(&big, &mut out) {
                ok = false;
                break;
            }
        }
        assert!(!ok, "oversized SSE line must trip MAX_SSE_LINE_BYTES");
    }

    #[test]
    fn round53_sse_cors_and_last_event_id_sanitization() {
        use diting_net::wire::header::{HeaderMap, HeaderValue};

        let empty = HeaderMap::new();
        assert!(!sse_cors_allows_response(&empty, "https://a.test", false));
        assert!(!sse_cors_allows_response(&empty, "https://a.test", true));

        let mut star = HeaderMap::new();
        star.insert("access-control-allow-origin", HeaderValue::from_static("*"));
        assert!(sse_cors_allows_response(&star, "https://a.test", false));
        assert!(!sse_cors_allows_response(&star, "https://a.test", true));

        let mut cred_ok = HeaderMap::new();
        cred_ok.insert(
            "access-control-allow-origin",
            HeaderValue::from_static("https://a.test"),
        );
        cred_ok.insert(
            "access-control-allow-credentials",
            HeaderValue::from_static("true"),
        );
        assert!(sse_cors_allows_response(&cred_ok, "https://a.test", true));
        assert!(!sse_cors_allows_response(&cred_ok, "https://b.test", true));

        assert_eq!(sanitize_last_event_id("id1\r\nX-Evil: 1\0"), "id1X-Evil: 1");
        let long_utf8 = "中".repeat(MAX_SSE_LAST_EVENT_ID_BYTES);
        let capped = sanitize_last_event_id(&long_utf8);
        assert!(capped.len() <= MAX_SSE_LAST_EVENT_ID_BYTES);
    }

    #[test]
    fn round64_sse_parser_caps_last_id_event_name_and_pending_events() {
        let mut p = SseParser::new(String::new());
        let mut out = Vec::new();
        let huge_id = format!("id: {}\n", "a".repeat(MAX_SSE_LAST_EVENT_ID_BYTES + 1));
        assert!(
            !p.feed_bytes(huge_id.as_bytes(), &mut out),
            "oversized id: field must fail closed"
        );

        let mut p2 = SseParser::new(String::new());
        let huge_ev = format!("event: {}\n", "e".repeat(MAX_SSE_EVENT_NAME_BYTES + 1));
        assert!(
            !p2.feed_bytes(huge_ev.as_bytes(), &mut out),
            "oversized event: field must fail closed"
        );

        let mut p3 = SseParser::new(String::new());
        out.clear();
        let flood = "data: x\n\n".repeat(MAX_SSE_PENDING_EVENTS + 5);
        assert!(
            !p3.feed_bytes(flood.as_bytes(), &mut out),
            "single-chunk event flood must fail closed"
        );
    }
}
