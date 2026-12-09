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

use diting_ops::diting_op;
use diting_runtime::state::OpState;
use tokio::sync::{mpsc, oneshot};

use super::ops::SharedState;

const SSE_STREAM_CAP: usize = 16;

pub(crate) enum SseInbound {
    Open,
    Event {
        event_name: String,
        data: String,
        last_id: String,
        retry_ms: Option<u64>,
    },
    Error {
        fatal: bool,
    },
    Eof,
}

impl SseInbound {
    pub(crate) fn to_json(&self) -> String {
        match self {
            SseInbound::Open => "{\"kind\":\"open\"}".to_string(),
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
                obj.insert("lastEventId".into(), last_id.clone().into());
                if let Some(ms) = retry_ms {
                    obj.insert("retry".into(), (*ms).into());
                }
                serde_json::Value::Object(obj).to_string()
            }
            SseInbound::Error { fatal } => {
                format!("{{\"kind\":\"error\",\"fatal\":{fatal}}}")
            }
            SseInbound::Eof => "{\"kind\":\"eof\"}".to_string(),
        }
    }
}

pub(crate) struct SseConn {
    pub inbound: Rc<RefCell<mpsc::UnboundedReceiver<SseInbound>>>,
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
    last_id: String,
    retry_ms: Option<u64>,
    bom_checked: bool,
}

impl SseParser {
    fn new(initial_last_id: String) -> Self {
        Self {
            utf8_carry: Vec::new(),
            line_buf: String::new(),
            saw_cr: false,
            event_name: String::new(),
            data_lines: Vec::new(),
            last_id: initial_last_id,
            retry_ms: None,
            bom_checked: false,
        }
    }

    fn feed_bytes(&mut self, chunk: &[u8], out: &mut Vec<SseInbound>) {
        if chunk.is_empty() {
            return;
        }
        let mut bytes = if self.utf8_carry.is_empty() {
            chunk.to_vec()
        } else {
            let mut merged = std::mem::take(&mut self.utf8_carry);
            merged.extend_from_slice(chunk);
            merged
        };
        if !self.bom_checked {
            self.bom_checked = true;
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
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
                self.finish_line(out);
            } else if ch == '\n' {
                self.finish_line(out);
            } else {
                self.line_buf.push(ch);
            }
        }
    }

    fn finish_line(&mut self, out: &mut Vec<SseInbound>) {
        let line = std::mem::take(&mut self.line_buf);
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, mut val) = match line.find(':') {
            Some(idx) => (&line[..idx], &line[idx + 1..]),
            None => (line.as_str(), ""),
        };
        if let Some(stripped) = val.strip_prefix(' ') {
            val = stripped;
        }
        match field {
            "event" => self.event_name = val.to_string(),
            "data" => self.data_lines.push(val.to_string()),
            "id" if !val.contains('\0') => self.last_id = val.to_string(),
            "retry" => {
                if !val.is_empty() && val.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(ms) = val.parse::<u64>() {
                        self.retry_ms = Some(ms);
                    }
                }
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseInbound>) {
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
            last_id: self.last_id.clone(),
            retry_ms,
        });
    }
}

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
    if let Err(e) = super::ops::validate_fetch_url(&parsed) {
        return sse_err_json(&e, true);
    }
    let (proxy_url, cookie_header) = {
        let gs = gs_cell.borrow();
        if let Some(pattern) = gs
            .blocked_urls
            .iter()
            .find(|p| *p == "*" || url.contains(p.as_str()) || super::ops::glob_match(p, &url))
            .cloned()
        {
            return sse_err_json(&format!("blocked by pattern: {pattern}"), true);
        }
        if gs.sse_registry.conns.len() >= SSE_STREAM_CAP {
            return sse_err_json("too many open EventSource connections", true);
        }
        let doc_url_str = gs.document.url();
        let doc_parsed = url::Url::parse(&doc_url_str).ok();
        let same_origin = doc_parsed
            .as_ref()
            .is_some_and(|d| d.origin() == parsed.origin());
        let cookie = if with_credentials || same_origin {
            let cross_site = doc_parsed
                .as_ref()
                .is_some_and(|d| !diting_net::site::is_same_site(d, &parsed));
            let send_ctx = diting_net::cookies::SendContext::subresource(cross_site);
            gs.cookie_jar
                .as_ref()
                .map(|j| j.get_cookie_header_for(&parsed, &send_ctx))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        (
            gs.http_client
                .as_ref()
                .and_then(|c| c.proxy_url().map(str::to_string)),
            cookie,
        )
    };

    let client = match super::ops::cached_request_client(proxy_url.as_deref()) {
        Ok(c) => c,
        Err(e) => return sse_err_json(&e, false),
    };

    let (in_tx, in_rx) = mpsc::unbounded_channel::<SseInbound>();
    let (abort_tx, mut abort_rx) = oneshot::channel::<()>();

    let id = {
        let mut gs = gs_cell.borrow_mut();
        gs.sse_registry.next_id = gs.sse_registry.next_id.wrapping_add(1).max(1);
        let id = gs.sse_registry.next_id;
        gs.sse_registry.conns.insert(
            id,
            SseConn {
                inbound: Rc::new(RefCell::new(in_rx)),
                abort_tx: Some(abort_tx),
            },
        );
        id
    };

    tokio::spawn(async move {
        let mut req = client
            .get(&url)
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache");
        if !last_event_id.is_empty() {
            req = req.header("Last-Event-ID", &last_event_id);
        }
        if let Some(c) = cookie_header {
            if !c.is_empty() {
                req = req.header("Cookie", c);
            }
        }
        let resp = tokio::select! {
            _ = &mut abort_rx => return,
            res = req.send() => match res {
                Ok(r) => r,
                Err(_) => {
                    let _ = in_tx.send(SseInbound::Error { fatal: false });
                    return;
                }
            }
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
            let _ = in_tx.send(SseInbound::Error { fatal: true });
            return;
        }
        if in_tx.send(SseInbound::Open).is_err() {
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
                    parser.feed_bytes(&bytes, &mut pending);
                    for ev in pending.drain(..) {
                        if in_tx.send(ev).is_err() {
                            return;
                        }
                    }
                }
                Ok(None) => {
                    let _ = in_tx.send(SseInbound::Eof);
                    return;
                }
                Err(_) => {
                    let _ = in_tx.send(SseInbound::Error { fatal: false });
                    return;
                }
            }
        }
    });

    serde_json::json!({ "id": id }).to_string()
}

pub(crate) async fn op_sse_next_body(gs_cell: SharedState, id: u64) -> String {
    let rx = {
        let gs = gs_cell.borrow();
        let Some(conn) = gs.sse_registry.conns.get(&(id as u32)) else {
            return SseInbound::Error { fatal: true }.to_json();
        };
        conn.inbound.clone()
    };
    let next = std::future::poll_fn(|cx| {
        let mut guard = rx.borrow_mut();
        guard.poll_recv(cx)
    })
    .await;
    match next {
        Some(ev) => ev.to_json(),
        None => {
            gs_cell.borrow_mut().sse_registry.conns.remove(&(id as u32));
            SseInbound::Eof.to_json()
        }
    }
}

#[diting_op]
pub(crate) fn op_sse_close(state: &OpState, id: u32) {
    let gs = state.borrow::<SharedState>().clone();
    let conn = gs.borrow_mut().sse_registry.conns.remove(&id);
    if let Some(mut conn) = conn {
        if let Some(tx) = conn.abort_tx.take() {
            let _ = tx.send(());
        }
    }
}
