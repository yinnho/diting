//! Generic tamper-proof Host Bridge (`window.__ditingHost`) and `:root` theme
//! CSS variable injection for UI compositor surfaces.
//!
//! Security properties:
//! - A unique per-session UUID v4 nonce authenticates BOTH directions:
//!   - Page -> Host calls travel over `globalThis.__diting_cdp.mintBinding`,
//!     which embeds the nonce inside V8 C++ callback data (invisible to JS and
//!     `Function.prototype.toString`). Any console message lacking the exact
//!     binding name + session nonce is dropped.
//!   - Host -> Page replies, events, and theme updates invoke a frozen,
//!     non-enumerable dispatcher (`globalThis.__ditingHostDispatch`) that checks
//!     the lexical closure nonce before settling Promises or mutating theme CSS.
//! - Runs as a privileged preload script (`add_privileged_preload_script`)
//!   BEFORE any caller-supplied `open.preload_js` and BEFORE page `<script>`s.

use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

const BINDING_PREFIX: &str = "\u{0}__diting_binding__:";
const BINDING_NAME: &str = "__diting_host_call";

/// Verified message emitted from page JS via `window.__ditingHost`.
#[derive(Clone, Debug, PartialEq)]
pub enum HostBridgeMessage {
    Call {
        id: u64,
        method: String,
        params: Value,
    },
    Toast {
        message: String,
    },
    CloseRequest,
}

/// Per-session Host Bridge state holding the secret nonce and latest theme.
pub struct HostBridge {
    nonce: String,
    state_path: Option<String>,
    theme: Value,
    installed_script: Option<String>,
}

impl HostBridge {
    pub fn new(state_path: Option<String>, initial_theme: Option<Value>) -> Self {
        let state_path = state_path.and_then(|s| {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        });
        let theme = match initial_theme {
            Some(Value::Object(map)) => Value::Object(map),
            _ => Value::Object(serde_json::Map::new()),
        };
        Self {
            nonce: Uuid::new_v4().to_string(),
            state_path,
            theme,
            installed_script: None,
        }
    }

    /// Build and register the privileged preload script on `page`.
    /// Replaces any previously registered bridge preload on reload.
    pub fn install_preload(&mut self, page: &mut crate::page::Page) {
        if let Some(prev) = self.installed_script.take() {
            page.inner.remove_privileged_preload_script(&prev);
        }
        let script = self.build_preload_script();
        page.inner.add_privileged_preload_script(script.clone());
        self.installed_script = Some(script);
    }

    /// Update stored theme (merged key-by-key so partial updates keep prior vars)
    /// and generate the privileged eval snippet to apply it live in the page.
    pub fn build_theme_update_eval(&mut self, theme: &Value) -> String {
        if let Some(incoming) = theme.as_object()
            && let Some(cur) = self.theme.as_object_mut()
        {
            for (k, v) in incoming {
                if v.is_string() || v.is_number() {
                    cur.insert(k.clone(), v.clone());
                }
            }
        }
        let nonce_lit = serde_json::to_string(&self.nonce).unwrap_or_else(|_| "\"\"".to_string());
        let theme_lit = serde_json::to_string(theme).unwrap_or_else(|_| "{}".to_string());
        format!("globalThis.__ditingHostDispatch({nonce_lit}, \"theme\", {theme_lit})")
    }

    /// Generate the privileged eval snippet that settles a pending
    /// `window.__ditingHost.call(...)` Promise.
    pub fn build_host_reply_eval(
        &self,
        id: u64,
        ok: bool,
        result: &Value,
        error: Option<&str>,
    ) -> String {
        let nonce_lit = serde_json::to_string(&self.nonce).unwrap_or_else(|_| "\"\"".to_string());
        let result_lit = serde_json::to_string(result).unwrap_or_else(|_| "null".to_string());
        let error_lit = match error {
            Some(msg) => serde_json::to_string(msg).unwrap_or_else(|_| "null".to_string()),
            None => "null".to_string(),
        };
        format!(
            "globalThis.__ditingHostDispatch({nonce_lit}, \"reply\", {id}, {ok}, {result_lit}, {error_lit})"
        )
    }

    /// Generate the privileged eval snippet that delivers `(event_type, payload)`
    /// to all registered `window.__ditingHost.onEvent` listeners.
    pub fn build_host_event_eval(&self, event_type: &str, payload: &Value) -> String {
        let nonce_lit = serde_json::to_string(&self.nonce).unwrap_or_else(|_| "\"\"".to_string());
        let type_lit = serde_json::to_string(event_type).unwrap_or_else(|_| "\"\"".to_string());
        let payload_lit = serde_json::to_string(payload).unwrap_or_else(|_| "null".to_string());
        format!(
            "globalThis.__ditingHostDispatch({nonce_lit}, \"event\", {type_lit}, {payload_lit})"
        )
    }

    /// Drain pending console messages from `page` and extract only authentic,
    /// nonce-verified [`HostBridgeMessage`] entries. Spoofed messages are ignored.
    pub fn drain_messages(&self, page: &mut crate::page::Page) -> Vec<HostBridgeMessage> {
        let raw_calls = page.inner.take_pending_console_calls();
        self.parse_console_calls(&raw_calls)
    }

    pub(crate) fn parse_console_calls(
        &self,
        calls: &[(String, String, String)],
    ) -> Vec<HostBridgeMessage> {
        let mut out = Vec::new();
        for (level, msg, _url) in calls {
            if level != "debug" {
                continue;
            }
            let Some(rest) = msg.strip_prefix(BINDING_PREFIX) else {
                continue;
            };
            let Ok(envelope) = serde_json::from_str::<Value>(rest) else {
                continue;
            };
            let name = envelope.get("name").and_then(Value::as_str).unwrap_or("");
            let nonce = envelope.get("nonce").and_then(Value::as_str).unwrap_or("");
            if name != BINDING_NAME || nonce != self.nonce {
                continue;
            }
            let Some(payload_str) = envelope.get("payload").and_then(Value::as_str) else {
                continue;
            };
            let Ok(payload) = serde_json::from_str::<Value>(payload_str) else {
                continue;
            };
            match payload.get("kind").and_then(Value::as_str).unwrap_or("") {
                "call" => {
                    let Some(id) = payload.get("id").and_then(Value::as_u64) else {
                        continue;
                    };
                    let Some(method) = payload.get("method").and_then(Value::as_str) else {
                        continue;
                    };
                    let params = payload.get("params").cloned().unwrap_or(Value::Null);
                    out.push(HostBridgeMessage::Call {
                        id,
                        method: method.to_string(),
                        params,
                    });
                }
                "toast" => {
                    let message = payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    out.push(HostBridgeMessage::Toast { message });
                }
                "close" => {
                    out.push(HostBridgeMessage::CloseRequest);
                }
                _ => {}
            }
        }
        out
    }

    fn build_preload_script(&self) -> String {
        let nonce_lit = serde_json::to_string(&self.nonce).unwrap_or_else(|_| "\"\"".to_string());
        let name_lit = serde_json::to_string(BINDING_NAME).unwrap_or_else(|_| "\"\"".to_string());
        let state_lit = match &self.state_path {
            Some(p) => serde_json::to_string(p).unwrap_or_else(|_| "null".to_string()),
            None => "null".to_string(),
        };
        let theme_lit = serde_json::to_string(&self.theme).unwrap_or_else(|_| "{}".to_string());

        format!(
            r#"(function() {{
  const _n = {nonce_lit};
  const _cdp = globalThis.__diting_cdp;
  const _send = (_cdp && typeof _cdp.mintBinding === "function")
    ? _cdp.mintBinding({name_lit}, _n)
    : null;
  const _stringify = JSON.stringify;
  const _Object = Object;
  const _Map = Map;
  const _Set = Set;
  const _Promise = Promise;
  const _Error = Error;
  const _String = String;
  const _Array = Array;

  const _pending = new _Map();
  const _listeners = new _Set();
  const _theme = _Object.create(null);
  let _nextId = 1;

  function _snapshotTheme() {{
    const out = {{}};
    const keys = _Object.keys(_theme);
    for (let i = 0; i < keys.length; i++) {{
      const k = keys[i];
      out[k] = _theme[k];
    }}
    return out;
  }}

  function _notify(type, payload) {{
    const snap = _Array.from(_listeners);
    for (let i = 0; i < snap.length; i++) {{
      try {{
        snap[i](type, payload);
      }} catch (_) {{}}
    }}
  }}

  function _applyTheme(obj, emitEvent) {{
    if (!obj || typeof obj !== "object" || _Array.isArray(obj)) return;
    const root = typeof document === "object" && document ? document.documentElement : null;
    const entries = _Object.entries(obj);
    for (let i = 0; i < entries.length; i++) {{
      const rawKey = entries[i][0];
      const val = entries[i][1];
      if (typeof val !== "string" && typeof val !== "number") continue;
      const key = _String(rawKey).replace(/[^a-zA-Z0-9_-]/g, "");
      if (!key) continue;
      const sval = _String(val);
      _theme[key] = val;
      if (root && root.style && typeof root.style.setProperty === "function") {{
        root.style.setProperty("--" + key, sval);
        if (key.indexOf("_") !== -1) {{
          root.style.setProperty("--" + key.replace(/_/g, "-"), sval);
        }}
      }}
      if (key === "mode" && root && root.dataset) {{
        root.dataset.theme = sval;
      }}
    }}
    if (emitEvent) {{
      _notify("theme_update", _snapshotTheme());
    }}
  }}

  const _host = _Object.freeze({{
    call: function call(method, params) {{
      const id = _nextId++;
      return new _Promise(function(resolve, reject) {{
        if (!_send) {{
          reject(new _Error("host bridge unavailable"));
          return;
        }}
        let wire;
        try {{
          wire = _stringify({{
            kind: "call",
            id: id,
            method: _String(method),
            params: params === undefined ? null : params,
          }});
        }} catch (err) {{
          reject(err);
          return;
        }}
        _pending.set(id, {{ resolve: resolve, reject: reject }});
        try {{
          _send(wire);
        }} catch (err) {{
          _pending.delete(id);
          reject(err);
        }}
      }});
    }},
    onEvent: function onEvent(fn) {{
      if (typeof fn !== "function") return function() {{}};
      _listeners.add(fn);
      return function unsubscribe() {{
        _listeners.delete(fn);
      }};
    }},
    theme: function theme() {{
      return _snapshotTheme();
    }},
    toast: function toast(message) {{
      if (!_send) return;
      try {{
        _send(_stringify({{ kind: "toast", message: _String(message) }}));
      }} catch (_) {{}}
    }},
    close: function close() {{
      if (!_send) return;
      try {{
        _send(_stringify({{ kind: "close" }}));
      }} catch (_) {{}}
    }},
    statePath: {state_lit},
  }});

  function _dispatch(token, op, a, b, c, d) {{
    if (token !== _n) return false;
    if (op === "reply") {{
      const entry = _pending.get(a);
      if (!entry) return false;
      _pending.delete(a);
      if (b) {{
        entry.resolve(c);
      }} else {{
        entry.reject(new _Error(d ? _String(d) : "host call failed"));
      }}
      return true;
    }}
    if (op === "event") {{
      _notify(_String(a), b);
      return true;
    }}
    if (op === "theme") {{
      _applyTheme(a, true);
      return true;
    }}
    return false;
  }}

  _Object.defineProperty(globalThis, "__ditingHost", {{
    value: _host,
    enumerable: true,
    writable: false,
    configurable: false,
  }});
  _Object.defineProperty(globalThis, "__ditingHostDispatch", {{
    value: _dispatch,
    enumerable: false,
    writable: false,
    configurable: false,
  }});

  _applyTheme({theme_lit}, false);
}})();"#
        )
    }
}

// ---------------------------------------------------------------------------
// Safe zero-`unsafe` UI Compositor Web Audio wire bridge (`WEB-AUDIO-CONTRACT.md`).
// All OS `memfd_create`/`mmap`/`SCM_RIGHTS` syscalls stay inside engine crate
// `diting_runtime::audio_ring` (R3).
// ---------------------------------------------------------------------------

/// Standard Baize host audio sample rate (48 kHz).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge; integrated into ui_compositor/{mod,session}.rs after merge.
pub const UI_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Standard Baize host audio channel count (interleaved stereo).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
pub const UI_AUDIO_CHANNELS: u16 = 2;
/// Fixed block duration in stereo frames (20 ms @ 48 kHz).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
pub const UI_AUDIO_BLOCK_FRAMES: u32 = 960;
/// Fixed block size in `f32` samples (`960 * 2 = 1920`, `7680` bytes).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
pub const UI_AUDIO_BLOCK_SAMPLES: usize = 1920;
/// Transport identifier for zero-copy Linux/Android `memfd` SPSC shared ring.
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
pub const UI_AUDIO_TRANSPORT_MEMFD: &str = "memfd_spsc";
/// Transport identifier for base64 NDJSON fallback blocks (macOS / restricted sandboxes).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
pub const UI_AUDIO_TRANSPORT_BLOCK: &str = "audio_block";

/// Policy reported in `audio_open.background_policy`.
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UiAudioBackgroundPolicy {
    Duck,
    Pause,
}

/// Safe NDJSON wire payload for `diting-ui.sock` Web Audio events (`WEB-AUDIO-CONTRACT.md` §2.1).
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event")]
pub enum UiAudioWireEvent {
    #[serde(rename = "audio_open")]
    Open {
        session: String,
        sample_rate: u32,
        channels: u16,
        format: &'static str,
        block_frames: u32,
        transport: &'static str,
        background_policy: UiAudioBackgroundPolicy,
    },
    #[serde(rename = "audio_block")]
    Block { session: String, pcm_b64: String },
    #[serde(rename = "audio_close")]
    Close { session: String },
}

/// Zero-`unsafe` per-session helper formatting Baize `audio_open` / `audio_block` / `audio_close`
/// NDJSON frames for `ui_compositor` UDS transport.
#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
#[derive(Clone, Debug)]
pub struct UiAudioBridge {
    session: String,
    background_policy: UiAudioBackgroundPolicy,
}

#[allow(dead_code)] // Wave 26C ready-to-wire host audio bridge.
impl UiAudioBridge {
    pub fn new(session: impl Into<String>, background_policy: UiAudioBackgroundPolicy) -> Self {
        Self {
            session: session.into(),
            background_policy,
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn background_policy(&self) -> UiAudioBackgroundPolicy {
        self.background_policy
    }

    pub fn open_event(&self, transport: &'static str) -> UiAudioWireEvent {
        UiAudioWireEvent::Open {
            session: self.session.clone(),
            sample_rate: UI_AUDIO_SAMPLE_RATE,
            channels: UI_AUDIO_CHANNELS,
            format: "f32le",
            block_frames: UI_AUDIO_BLOCK_FRAMES,
            transport,
            background_policy: self.background_policy,
        }
    }

    pub fn block_event(&self, interleaved_f32: &[f32]) -> Result<UiAudioWireEvent, String> {
        if interleaved_f32.is_empty() || !interleaved_f32.len().is_multiple_of(2) {
            return Err(format!(
                "invalid interleaved stereo f32 block length: {}",
                interleaved_f32.len()
            ));
        }
        let mut bytes = Vec::with_capacity(interleaved_f32.len() * 4);
        for &s in interleaved_f32 {
            let clean = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            bytes.extend_from_slice(&clean.to_le_bytes());
        }
        let pcm_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        Ok(UiAudioWireEvent::Block {
            session: self.session.clone(),
            pcm_b64,
        })
    }

    pub fn close_event(&self) -> UiAudioWireEvent {
        UiAudioWireEvent::Close {
            session: self.session.clone(),
        }
    }

    pub fn to_ndjson_line(event: &UiAudioWireEvent) -> Result<String, serde_json::Error> {
        let mut line = serde_json::to_string(event)?;
        line.push('\n');
        Ok(line)
    }
}

/// Install a per-thread [`diting::diting_js::audio_ring::BaizeAudioOutputHost`]
/// forwarding `audio_open` / `audio_block` / `audio_close` events onto a UI
/// compositor session's outbound `event_tx` channel.
#[cfg(feature = "screenshot")]
pub(crate) fn install_session_audio_host(
    session: String,
    event_tx: tokio::sync::mpsc::Sender<super::CompositorEvent>,
) -> diting::diting_js::audio_ring::ThreadAudioHostGuard {
    use diting::diting_js::audio_ring::{
        AudioWireEvent, BaizeAudioOutputHost, ThreadAudioHostGuard,
    };
    use std::sync::Arc;

    let host = Arc::new(BaizeAudioOutputHost::new(
        session,
        "duck",
        Arc::new(move |ev| {
            let ce = match ev {
                AudioWireEvent::Open {
                    session,
                    sample_rate,
                    channels,
                    format,
                    block_frames,
                    transport,
                    background_policy,
                    #[cfg(unix)]
                    memfd,
                } => super::CompositorEvent::AudioOpen {
                    session,
                    sample_rate,
                    channels,
                    format,
                    block_frames,
                    transport,
                    background_policy,
                    #[cfg(unix)]
                    memfd,
                },
                AudioWireEvent::Block { session, pcm_b64 } => {
                    super::CompositorEvent::AudioBlock { session, pcm_b64 }
                }
                AudioWireEvent::Close { session } => super::CompositorEvent::AudioClose { session },
            };
            event_tx.try_send(ce).is_ok()
        }),
    ));
    ThreadAudioHostGuard::enter(host)
}

#[cfg(test)]
mod audio_bridge_tests {
    use super::*;

    #[test]
    fn ui_audio_bridge_formats_baize_contract_events() {
        let bridge = UiAudioBridge::new("app-moba-3d", UiAudioBackgroundPolicy::Duck);
        assert_eq!(bridge.session(), "app-moba-3d");
        assert_eq!(bridge.background_policy(), UiAudioBackgroundPolicy::Duck);

        let open_line =
            UiAudioBridge::to_ndjson_line(&bridge.open_event(UI_AUDIO_TRANSPORT_MEMFD)).unwrap();
        assert!(open_line.ends_with('\n'));
        let open_v: Value = serde_json::from_str(open_line.trim()).unwrap();
        assert_eq!(open_v["event"], "audio_open");
        assert_eq!(open_v["session"], "app-moba-3d");
        assert_eq!(open_v["sample_rate"], 48_000);
        assert_eq!(open_v["channels"], 2);
        assert_eq!(open_v["format"], "f32le");
        assert_eq!(open_v["block_frames"], 960);
        assert_eq!(open_v["transport"], "memfd_spsc");
        assert_eq!(open_v["background_policy"], "duck");

        let pcm: Vec<f32> = (0..UI_AUDIO_BLOCK_SAMPLES)
            .map(|i| ((i as f32) * 0.01).sin() * 0.5)
            .collect();
        let blk_ev = bridge.block_event(&pcm).unwrap();
        let blk_line = UiAudioBridge::to_ndjson_line(&blk_ev).unwrap();
        let blk_v: Value = serde_json::from_str(blk_line.trim()).unwrap();
        assert_eq!(blk_v["event"], "audio_block");
        assert_eq!(blk_v["session"], "app-moba-3d");
        let b64 = blk_v["pcm_b64"].as_str().unwrap();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(raw.len(), 7_680);
        let (chunks, _) = raw.as_chunks::<4>();
        for (i, &chunk) in chunks.iter().enumerate() {
            let decoded = f32::from_le_bytes(chunk);
            assert_eq!(decoded.to_bits(), pcm[i].to_bits());
        }

        let close_line = UiAudioBridge::to_ndjson_line(&bridge.close_event()).unwrap();
        let close_v: Value = serde_json::from_str(close_line.trim()).unwrap();
        assert_eq!(close_v["event"], "audio_close");
        assert_eq!(close_v["session"], "app-moba-3d");
    }
}
