//! Script-initiated `window.open` / `window.close` / `window.open(url, '_self')`
//! bridge for CDP popup targets, child navigation, and self-close teardown.

use serde_json::{json, Value};

use super::page_side::CDP_EVENT_PREFIX;
use super::{info_of, new_id, Hub, Out, PageSlot, SharedHub, World};
use crate::session::{send_command, SessionCommand, SESSIONS};

/// Init script installed on every CDP page target so `window.open(...)` and
/// `window.close()` signal the CDP hub via the hidden `CDP_EVENT_PREFIX` channel.
pub(super) const POPUP_HOOK_JS: &str = r#"(function(){
if (globalThis.__diting_popup_hooked) return;
globalThis.__diting_popup_hooked = true;
try {
  var _b = new Set(Object.getOwnPropertyNames(globalThis));
  if (typeof Window === 'function' && Window.prototype) {
    Object.getOwnPropertyNames(Window.prototype).forEach(function(k){ _b.add(k); });
  }
  if (typeof EventTarget === 'function' && EventTarget.prototype) {
    Object.getOwnPropertyNames(EventTarget.prototype).forEach(function(k){ _b.add(k); });
  }
  ['undefined','NaN','Infinity','eval','window','self','globalThis'].forEach(function(k){ _b.add(k); });
  globalThis.__diting_builtins = _b;
} catch (e) {}
var _emit = console.debug.bind(console);
var _pfx = "\u0000__diting_cdp_ev__:";
var _send = function(m, p) { _emit(_pfx + JSON.stringify({ method: m, params: p })); };
var _seq = 0;
var _popups = Object.create(null);
var _namedPopups = Object.create(null);
globalThis.__diting_popups = _popups;
function _resolve(u) {
  if (u === undefined || u === null || u === '' || u === 'about:blank') return 'about:blank';
  try { return new URL(String(u), location.href).href; } catch (e) { return String(u); }
}
window.open = function open(url, target, features) {
  var tgt = (target === undefined || target === null) ? '' : String(target);
  var resolved = _resolve(url);
  if (tgt === '_self') {
    _send('__diting_self_nav', { url: resolved });
    return window;
  }
  if (tgt && tgt !== '_blank' && tgt !== '_parent' && tgt !== '_top') {
    var existing = _namedPopups[tgt];
    if (existing && !existing.closed) {
      existing.location.href = resolved;
      return existing;
    }
  }
  var pid = 'popup_' + (++_seq);
  var curUrl = resolved;
  var handle = {
    closed: false,
    opener: window,
    name: (tgt && tgt !== '_blank') ? tgt : '',
    location: {
      get href() { return curUrl; },
      set href(v) {
        curUrl = _resolve(v);
        _send('__diting_popup_nav', { popupId: pid, url: curUrl });
      },
      assign: function(v) { handle.location.href = v; },
      replace: function(v) { handle.location.href = v; },
      toString: function() { return curUrl; }
    },
    close: function() {
      if (!handle.closed) {
        handle.closed = true;
        if (handle.name && _namedPopups[handle.name] === handle) {
          delete _namedPopups[handle.name];
        }
        _send('__diting_popup_close', { popupId: pid });
      }
    },
    focus: function() {},
    blur: function() {},
    postMessage: function(msg, targetOrigin) {
      _send('__diting_popup_postmsg', { popupId: pid, msg: msg, origin: location.origin });
    }
  };
  var feat = (features === undefined || features === null) ? '' : String(features).toLowerCase();
  var noopener = /(?:^|[,\s])(?:noopener|noreferrer)(?:$|[,\s=])/.test(feat);
  var openerOrigin = '';
  var sessionSnapshot = [];
  try {
    openerOrigin = String(location.origin || '');
    if (typeof sessionStorage !== 'undefined' && sessionStorage) {
      for (var si = 0; si < sessionStorage.length; si++) {
        var sk = sessionStorage.key(si);
        if (sk !== null) {
          var sv = sessionStorage.getItem(sk);
          if (sv !== null) sessionSnapshot.push([String(sk), String(sv)]);
        }
      }
    }
  } catch (e) {}
  _popups[pid] = handle;
  if (handle.name) _namedPopups[handle.name] = handle;
  var featRaw = (features === undefined || features === null) ? '' : String(features);
  _send('Page.windowOpen', {
    url: resolved,
    windowName: tgt,
    windowFeatures: featRaw ? featRaw.split(',').map(function(s){ return s.trim(); }).filter(Boolean) : [],
    userGesture: true
  });
  _send('__diting_window_open', {
    popupId: pid,
    url: resolved,
    target: tgt,
    noopener: noopener,
    background: false,
    openerOrigin: openerOrigin,
    sessionSnapshot: sessionSnapshot
  });
  return noopener ? null : handle;
};
function _intL(fn) {
  try { Object.defineProperty(fn, '__diting_internal_listener', { value: true }); } catch (e) {}
  return fn;
}
if (typeof window.addEventListener === 'function') {
  window.addEventListener('click', _intL(function(ev) {
    if (!ev || ev.defaultPrevented) return;
    var el = ev.target;
    while (el && el.nodeType === 1) {
      var tag = el.tagName && el.tagName.toUpperCase();
      if (tag === 'A' || tag === 'AREA') {
        var href = el.getAttribute && el.getAttribute('href');
        var tgt = (el.getAttribute && el.getAttribute('target')) || '';
        if (href && !/^\s*javascript:/i.test(href) && tgt && tgt !== '_self' && tgt !== '_parent' && tgt !== '_top') {
          var hasNamedFrame = false;
          if (tgt.toLowerCase() !== '_blank' && typeof document !== 'undefined' && document && document.querySelectorAll) {
            var frames = document.querySelectorAll('iframe, frame');
            for (var fi = 0; fi < frames.length; fi++) {
              if (frames[fi].getAttribute && frames[fi].getAttribute('name') === tgt) {
                hasNamedFrame = true;
                break;
              }
            }
          }
          if (!hasNamedFrame) {
            ev.preventDefault();
            var rel = String((el.getAttribute && el.getAttribute('rel')) || '').toLowerCase().split(/\s+/);
            var implicitNoopener = tgt.toLowerCase() === '_blank' && rel.indexOf('opener') === -1;
            var explicitNoopener = rel.indexOf('noopener') !== -1 || rel.indexOf('noreferrer') !== -1;
            window.open(href, tgt, (implicitNoopener || explicitNoopener) ? 'noopener' : '');
          }
        }
        break;
      }
      if (el.matches && el.matches('audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]')) {
        return;
      }
      el = el.parentNode;
    }
  }));
  window.addEventListener('auxclick', _intL(function(ev) {
    if (!ev || ev.defaultPrevented || ev.button !== 1) return;
    var el = ev.target;
    while (el && el.nodeType === 1) {
      var tag = el.tagName && el.tagName.toUpperCase();
      if (tag === 'A' || tag === 'AREA') {
        var href = el.getAttribute && el.getAttribute('href');
        if (href) {
          ev.preventDefault();
          var pid = 'popup_' + (++_seq);
          _send('__diting_window_open', { popupId: pid, url: _resolve(href), target: '_blank', noopener: true, background: true });
        }
        break;
      }
      el = el.parentNode;
    }
  }));
}
window.close = function close() {
  _send('__diting_window_close', {});
};
if (typeof XMLHttpRequest === 'function' && XMLHttpRequest.prototype) {
  var _origOpen = XMLHttpRequest.prototype.open;
  var _origSend = XMLHttpRequest.prototype.send;
  if (typeof _origOpen === 'function' && typeof _origSend === 'function') {
    XMLHttpRequest.prototype.open = function(method, url) {
      this.__diting_xhr_m = String(method || 'GET').toUpperCase();
      this.__diting_xhr_u = _resolve(url);
      this.__diting_xhr_async = (arguments.length < 3) ? true : Boolean(arguments[2]);
      return _origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      var u = this.__diting_xhr_u;
      if (u) {
        _send('__diting_xhr_hint', { url: u, method: this.__diting_xhr_m || 'GET' });
      }
      try {
        return _origSend.apply(this, arguments);
      } catch (e) {
        if (!this.__diting_xhr_async && u && e && e.name === 'NetworkError' && e.message === 'A network error occurred.') {
          throw new DOMException("Failed to execute 'send' on 'XMLHttpRequest': Failed to load '" + u + "'.", 'NetworkError');
        }
        throw e;
      }
    };
  }
}
if (typeof EventSource === 'function') {
  var _OrigES = EventSource;
  var _WrappedES = function EventSource(url, init) {
    if (!new.target) {
      throw new TypeError("Failed to construct 'EventSource': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
    }
    if (!globalThis.__diting_fetch_enabled) {
      if (arguments.length === 0) return new _OrigES();
      if (arguments.length === 1) return new _OrigES(url);
      return new _OrigES(url, init);
    }
    var self = Object.create(_OrigES.prototype);
    var resolved = _resolve(url);
    var withCreds = Boolean(init && init.withCredentials);
    var state = 0;
    var closed = false;
    var listeners = Object.create(null);
    var fire = function(ev) {
      var prop = self['on' + ev.type];
      if (typeof prop === 'function') { try { prop.call(self, ev); } catch (_) {} }
      var arr = listeners[ev.type];
      if (arr) {
        arr.slice().forEach(function(fn) {
          try { if (typeof fn === 'function') fn.call(self, ev); else if (fn && typeof fn.handleEvent === 'function') fn.handleEvent(ev); } catch (_) {}
        });
      }
    };
    Object.defineProperties(self, {
      url: { get: function() { return resolved; }, enumerable: true },
      withCredentials: { get: function() { return withCreds; }, enumerable: true },
      readyState: { get: function() { return state; }, enumerable: true },
      CONNECTING: { value: 0 }, OPEN: { value: 1 }, CLOSED: { value: 2 }
    });
    self.onopen = null; self.onmessage = null; self.onerror = null;
    self.addEventListener = function(t, fn) { (listeners[t] || (listeners[t] = [])).push(fn); };
    self.removeEventListener = function(t, fn) { if (listeners[t]) listeners[t] = listeners[t].filter(function(f){ return f !== fn; }); };
    self.dispatchEvent = function(ev) { fire(ev); return true; };
    self.close = function() { closed = true; state = 2; };
    fetch(resolved, { method: 'GET', headers: { 'Accept': 'text/event-stream', 'Cache-Control': 'no-cache' }, credentials: withCreds ? 'include' : 'same-origin' })
      .then(function(resp) {
        if (closed) return;
        var ct = (resp.headers && resp.headers.get('content-type')) || '';
        if (!resp.ok || ct.toLowerCase().indexOf('text/event-stream') === -1) {
          state = 2; fire(new Event('error')); return;
        }
        state = 1; fire(new Event('open'));
        return resp.text().then(function(txt) {
          if (closed) return;
          var blocks = txt.replace(/\r\n/g, '\n').replace(/\r/g, '\n').split('\n\n');
          for (var i = 0; i < blocks.length; i++) {
            if (closed) break;
            var lines = blocks[i].split('\n');
            var evType = 'message', dataLines = [], lastId = '';
            for (var j = 0; j < lines.length; j++) {
              var ln = lines[j];
              if (!ln || ln[0] === ':') continue;
              var col = ln.indexOf(':');
              var field = col === -1 ? ln : ln.slice(0, col);
              var val = col === -1 ? '' : ln.slice(col + 1);
              if (val[0] === ' ') val = val.slice(1);
              if (field === 'event') evType = val;
              else if (field === 'data') dataLines.push(val);
              else if (field === 'id') lastId = val;
            }
            if (dataLines.length) {
              var origin = '';
              try { origin = new URL(resolved).origin; } catch (_) {}
              fire(new MessageEvent(evType, { data: dataLines.join('\n'), origin: origin, lastEventId: lastId }));
            }
          }
        });
      })
      .catch(function() { if (!closed) { state = 2; fire(new Event('error')); } });
    return self;
  };
  _WrappedES.prototype = _OrigES.prototype;
  _WrappedES.CONNECTING = 0; _WrappedES.OPEN = 1; _WrappedES.CLOSED = 2;
  globalThis.EventSource = _WrappedES;
}
try {
  Object.defineProperty(globalThis, '__diting_onStorageMutation', {
    configurable: true,
    writable: true,
    enumerable: false,
    value: function(origin, isLocal, key, oldVal, newVal) {
      _send('__diting_dom_storage', {
        securityOrigin: origin || (location && location.origin) || '',
        isLocalStorage: !!isLocal,
        key: key === undefined ? null : key,
        oldValue: oldVal === undefined ? null : oldVal,
        newValue: newVal === undefined ? null : newVal
      });
    }
  });
} catch (e) {}
function _applyXmlViewer() {
  try {
    var ct = String((document && document.contentType) || '').toLowerCase();
    if (ct !== 'application/xml' && ct !== 'text/xml') return;
    if (document.__diting_xml_viewer_done) return;
    var pre = document.body && document.body.querySelector && document.body.querySelector('pre');
    if (!pre) return;
    document.__diting_xml_viewer_done = true;
    var raw = String(pre.textContent || '');
    if (typeof XMLDocument === 'function' && XMLDocument.prototype) {
      Object.setPrototypeOf(document, XMLDocument.prototype);
    }
    if (document.documentElement) {
      Object.defineProperty(document.documentElement, 'nodeName', {
        configurable: true,
        get: function() { return String(this.localName || 'html').toLowerCase(); }
      });
    }
    var srcDiv = document.createElement('div');
    srcDiv.id = 'webkit-xml-viewer-source-xml';
    srcDiv.setAttribute('style', 'display: none;');
    try {
      var parsed = (typeof DOMParser === 'function')
        ? new DOMParser().parseFromString(raw, 'application/xml')
        : null;
      var root = parsed && parsed.documentElement;
      if (root) {
        function cloneXml(n) {
          if (n.nodeType === 1) {
            var el = document.createElement(String(n.localName || n.tagName || 'node').toLowerCase());
            if (n.attributes) {
              for (var ai = 0; ai < n.attributes.length; ai++) {
                el.setAttribute(n.attributes[ai].name, n.attributes[ai].value);
              }
            }
            if (n.childNodes) {
              for (var ci = 0; ci < n.childNodes.length; ci++) {
                var ch = cloneXml(n.childNodes[ci]);
                if (ch) el.appendChild(ch);
              }
            }
            return el;
          }
          if (n.nodeType === 3) return document.createTextNode(n.nodeValue || '');
          if (n.nodeType === 8) return document.createComment(n.nodeValue || '');
          return null;
        }
        var cloned = cloneXml(root);
        if (cloned) srcDiv.appendChild(cloned);
      }
    } catch (_) {}
    var hdr = document.createElement('div');
    hdr.className = 'header';
    var sp = document.createElement('span');
    sp.textContent = 'This XML file does not appear to have any style information associated with it. The document tree is shown below.';
    hdr.appendChild(sp);
    var pp = document.createElement('div');
    pp.className = 'pretty-print';
    pp.textContent = raw;
    while (document.body.firstChild) document.body.removeChild(document.body.firstChild);
    document.body.appendChild(srcDiv);
    document.body.appendChild(hdr);
    document.body.appendChild(pp);
  } catch (e) {}
}
_applyXmlViewer();
try {
  var _bcs = new Set();
  Object.defineProperty(globalThis, '__diting_onBroadcastOpen', {
    configurable: true, writable: true, enumerable: false,
    value: function(ch) { if (ch) _bcs.add(ch); }
  });
  Object.defineProperty(globalThis, '__diting_onBroadcastClose', {
    configurable: true, writable: true, enumerable: false,
    value: function(ch) { if (ch) _bcs.delete(ch); }
  });
  Object.defineProperty(globalThis, '__diting_onBroadcastPost', {
    configurable: true, writable: true, enumerable: false,
    value: function(origin, name, data) {
      try {
        _send('__diting_bc_post', {
          origin: String(origin || (location && location.origin) || ''),
          name: String(name || ''),
          payload: JSON.stringify(data)
        });
      } catch (_) {}
    }
  });
  Object.defineProperty(globalThis, '__diting_deliverBroadcast', {
    configurable: true, writable: true, enumerable: false,
    value: function(origin, name, payloadJson) {
      var data;
      try { data = JSON.parse(payloadJson); } catch (_) { return; }
      _bcs.forEach(function(ch) {
        if (!ch || ch._closed || ch.name !== name) return;
        var chOrig = String(ch._origin || (location && location.origin) || '');
        if (origin && chOrig && chOrig !== origin) return;
        try {
          ch.dispatchEvent(new MessageEvent('message', { data: data, origin: origin }));
        } catch (_) {}
      });
    }
  });
} catch (e) {}
if (typeof document !== 'undefined' && document && typeof document.addEventListener === 'function') {
  document.addEventListener('DOMContentLoaded', _intL(_applyXmlViewer));
  document.addEventListener('load', _intL(function(ev) {
    var t = ev && ev.target;
    if (!t || t.tagName !== 'IFRAME') return;
    try {
      var cw = t.contentWindow;
      var live = globalThis.__diting_live_bindings;
      if (cw && live) {
        for (var bn in live) {
          if (Object.prototype.hasOwnProperty.call(live, bn) && typeof cw[bn] !== 'function') {
            cw[bn] = live[bn];
          }
        }
      }
    } catch (_) {}
  }), true);
}
})();"#;

pub(super) fn hook_js() -> String {
    format!("{POPUP_HOOK_JS}\n{}", include_str!("media_hook.js"))
}

/// Maximum number of live CDP page targets one client owner may spawn via
/// script-initiated `window.open` popups (prevents popup fork-bomb OOM).
const MAX_PAGES_PER_OWNER: usize = 64;
const MAX_SESSION_SNAPSHOT_ENTRIES: usize = 512;
const MAX_SESSION_SNAPSHOT_FIELD_BYTES: usize = 64 * 1024;
const MAX_BROADCAST_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Enforce scheme SOP for script-initiated CDP navigations (`window.open`,
/// `_self`, `popup.location.href`): non-`file:` pages may never escalate into
/// `file:`, and unsupported schemes (`javascript:`, `ftp:`, etc.) cannot drive
/// `NavigateCdp`.
pub(super) fn js_nav_allowed(source_url: &str, target_url: &str) -> bool {
    let trimmed = target_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    match parsed.scheme() {
        "http" | "https" | "about" | "data" | "blob" => true,
        "file" => url::Url::parse(source_url.trim())
            .ok()
            .is_some_and(|src| src.scheme() == "file"),
        _ => false,
    }
}

/// Handle internal `__diting_*` popup/self-nav/self-close signals emitted by
/// `POPUP_HOOK_JS`. Returns `true` when consumed so they never leak to CDP clients.
pub(super) fn maybe_handle(hub: &mut Hub, target_id: &str, method: &str, params: &Value) -> bool {
    let Some(shared) = hub.self_ref.as_ref().and_then(|w| w.upgrade()) else {
        return false;
    };
    let tid = target_id.to_string();
    match method {
        "__diting_media_load" => {
            super::media_load::spawn_media_load(shared, tid, params.clone());
            true
        }
        "__diting_worker_created" => {
            super::workers::on_worker_created(hub, target_id, params);
            true
        }
        "__diting_worker_destroyed" => {
            super::workers::on_worker_destroyed(hub, target_id, params);
            true
        }
        "__diting_worker_req" => {
            super::workers::on_worker_request_will_be_sent(hub, target_id, params);
            true
        }
        "__diting_worker_console" => {
            super::workers::on_worker_console(hub, target_id, params);
            true
        }
        "__diting_self_nav" => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            let source_url = hub
                .pages
                .get(target_id)
                .map(|p| p.url.clone())
                .unwrap_or_default();
            if !js_nav_allowed(&source_url, &url) {
                return true;
            }
            tokio::spawn(async move {
                // Let the originating Runtime.evaluate / Runtime.callFunctionOn
                // reply flush onto the WebSocket before realm teardown begins.
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                super::navigation::navigate_target_bg(shared, tid, url).await;
            });
            true
        }
        "__diting_window_open" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            let source_url = hub
                .pages
                .get(target_id)
                .map(|p| p.url.clone())
                .unwrap_or_default();
            if !js_nav_allowed(&source_url, &url) {
                return true;
            }
            let noopener = params
                .get("noopener")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let background = params
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            // Derive opener origin authoritatively from Rust page state rather
            // than trusting JS-supplied `params["openerOrigin"]`.
            let opener_origin = super::security_origin(&source_url);
            let opener_origin = if opener_origin == "://" {
                String::new()
            } else {
                opener_origin
            };
            let session_snapshot: Vec<(String, String)> = params
                .get("sessionSnapshot")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(MAX_SESSION_SNAPSHOT_ENTRIES)
                        .filter_map(|item| {
                            let pair = item.as_array()?;
                            let k = pair.first()?.as_str()?;
                            let v = pair.get(1)?.as_str()?;
                            if k.len() > MAX_SESSION_SNAPSHOT_FIELD_BYTES
                                || v.len() > MAX_SESSION_SNAPSHOT_FIELD_BYTES
                            {
                                return None;
                            }
                            Some((k.to_string(), v.to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            tokio::spawn(async move {
                open_popup_target(
                    shared,
                    tid,
                    popup_id,
                    url,
                    noopener,
                    background,
                    opener_origin,
                    session_snapshot,
                )
                .await;
            });
            true
        }
        "__diting_popup_session_seeded" => {
            let engine = hub.pages.get(target_id).map(|p| p.engine_session.clone());
            if let Some(engine) = engine {
                tokio::spawn(async move {
                    let _ = send_command(&engine, |reply| SessionCommand::Page {
                        op: crate::session::PageOp::RemoveInitScript {
                            identifier: "__diting_popup_session_seed".to_string(),
                        },
                        reply,
                    })
                    .await;
                });
            }
            true
        }
        "__diting_popup_nav" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            let source_url = hub
                .pages
                .get(target_id)
                .map(|p| p.url.clone())
                .unwrap_or_default();
            if !js_nav_allowed(&source_url, &url) {
                return true;
            }
            tokio::spawn(async move {
                navigate_popup_target(shared, tid, popup_id, url).await;
            });
            true
        }
        "__diting_popup_close" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            tokio::spawn(async move {
                close_popup_target(shared, tid, popup_id).await;
            });
            true
        }
        "__diting_window_close" => {
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                let _ = super::target::close_http_target(shared, &tid).await;
            });
            true
        }
        "__diting_xhr_hint" => {
            if let (Some(url), Some(m)) = (
                params.get("url").and_then(Value::as_str),
                params.get("method").and_then(Value::as_str),
            ) {
                if let Some(page) = hub.pages.get(target_id) {
                    if let Ok(mut q) = page.pending_xhr_hints.lock() {
                        if q.len() >= 128 {
                            q.pop_front();
                        }
                        q.push_back((url.to_string(), m.to_ascii_uppercase()));
                    }
                }
            }
            true
        }
        "__diting_bc_post" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let payload = params
                .get("payload")
                .and_then(Value::as_str)
                .unwrap_or("null")
                .to_string();
            if payload.len() > MAX_BROADCAST_PAYLOAD_BYTES {
                return true;
            }
            // Derive BroadcastChannel sender origin authoritatively from Rust's
            // tracked page URL rather than trusting JS-supplied `params["origin"]`.
            if let Some((owner, context, sender_url)) = hub
                .pages
                .get(target_id)
                .map(|p| (p.owner, p.context.clone(), p.url.clone()))
            {
                let origin = super::security_origin(&sender_url);
                if origin == "://" {
                    return true;
                }
                let peers: Vec<String> = hub
                    .pages
                    .values()
                    .filter(|p| {
                        p.target_id != target_id
                            && p.owner == owner
                            && p.context == context
                            && super::security_origin(&p.url) == origin
                    })
                    .map(|p| p.engine_session.clone())
                    .collect();
                if !peers.is_empty() {
                    tokio::spawn(async move {
                        let o_lit =
                            serde_json::to_string(&origin).unwrap_or_else(|_| "\"\"".into());
                        let n_lit = serde_json::to_string(&name).unwrap_or_else(|_| "\"\"".into());
                        let p_lit =
                            serde_json::to_string(&payload).unwrap_or_else(|_| "\"null\"".into());
                        let js = format!(
                            "if (typeof globalThis.__diting_deliverBroadcast === 'function') globalThis.__diting_deliverBroadcast({o_lit}, {n_lit}, {p_lit});"
                        );
                        for eng in peers {
                            let _ = send_command(&eng, |reply| SessionCommand::Eval {
                                script: js.clone(),
                                timeout_ms: Some(1500),
                                reply,
                            })
                            .await;
                        }
                    });
                }
            }
            true
        }
        "__diting_popup_postmsg" => true,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn open_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
    noopener: bool,
    background: bool,
    opener_origin: String,
    session_snapshot: Vec<(String, String)>,
) {
    let Some((_slot_guard, owner, context, base_ctx, context_jar, context_cache, context_proxy)) =
        ({
            let mut guard = hub.lock().await;
            let info = guard
                .pages
                .get(&opener_target_id)
                .map(|p| (p.owner, p.context.clone()));
            info.and_then(|(owner, ctx)| {
                let live_for_owner = guard.pages.values().filter(|p| p.owner == owner).count();
                if live_for_owner >= MAX_PAGES_PER_OWNER {
                    return None;
                }
                let slot_guard = guard.reserve_page_slot(super::target::MAX_CDP_PAGES)?;
                let b = guard.next_page_ctx_base + 1;
                guard.next_page_ctx_base += 1000;
                let jar = guard
                    .context_jars
                    .entry(ctx.clone())
                    .or_insert_with(|| std::sync::Arc::new(diting::diting_net::CookieJar::new()))
                    .clone();
                let cache = guard
                    .context_caches
                    .entry(ctx.clone())
                    .or_insert_with(|| std::sync::Arc::new(diting::diting_net::HttpCache::new()))
                    .clone();
                let proxy = guard.context_proxies.get(&ctx).cloned();
                Some((slot_guard, owner, ctx, b, Some(jar), cache, proxy))
            })
        })
    else {
        return;
    };

    let storage_partition = if context == super::CONTEXT_ID {
        format!("cdp:{owner}:{context}")
    } else {
        format!("cdp:ctx:{context}")
    };
    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some("about:blank"),
            context_jar,
            Some(context_cache),
            Some(storage_partition),
            context_proxy,
        )
    };
    if send_command(&engine, |reply| SessionCommand::InitialNavigation { reply })
        .await
        .is_err()
    {
        crate::session::close_session_and_wait(&engine).await;
        return;
    }
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_ti_natives".to_string(),
            source: super::text_input::TEXT_INPUT_NATIVES_JS.to_string(),
            run_immediately: true,
        },
        reply,
    })
    .await;
    let _ = send_command(&engine, |reply| SessionCommand::Page {
        op: crate::session::PageOp::AddInitScript {
            identifier: "__diting_popup_hook".to_string(),
            source: hook_js(),
            run_immediately: true,
        },
        reply,
    })
    .await;
    if !opener_origin.is_empty() && !session_snapshot.is_empty() {
        let orig_lit = serde_json::to_string(&opener_origin).unwrap_or_else(|_| "\"\"".into());
        let entries_lit = serde_json::to_string(&session_snapshot).unwrap_or_else(|_| "[]".into());
        let pfx_lit = serde_json::to_string(CDP_EVENT_PREFIX).unwrap_or_else(|_| "\"\"".into());
        let seed_src = format!(
            "(function(){{\
                try {{\
                    if (location.origin !== {orig_lit}) return;\
                    if (globalThis.__diting_popup_session_done) return;\
                    globalThis.__diting_popup_session_done = true;\
                    var entries = {entries_lit};\
                    for (var i = 0; i < entries.length; i++) {{\
                        if (sessionStorage.getItem(entries[i][0]) === null) {{\
                            sessionStorage.setItem(entries[i][0], entries[i][1]);\
                        }}\
                    }}\
                    console.debug({pfx_lit} + JSON.stringify({{ method: '__diting_popup_session_seeded', params: {{}} }}));\
                }} catch (e) {{}}\
            }})();"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_popup_session_seed".to_string(),
                source: seed_src,
                run_immediately: false,
            },
            reply,
        })
        .await;
    }

    let want_nav = !url.is_empty() && url != "about:blank";
    let child_target_id = new_id();
    let page = PageSlot {
        owner,
        target_id: child_target_id.clone(),
        engine_session: engine.clone(),
        context,
        url: "about:blank".to_string(),
        unreachable_url: None,
        opener_id: Some(opener_target_id.clone()),
        opener_frame_id: Some(opener_target_id.clone()),
        can_access_opener: !noopener,
        pending_popup_url: None,
        title: String::new(),
        loader: 1,
        announced: std::collections::HashSet::new(),
        announced_order: std::collections::VecDeque::new(),
        request_extra_announced: std::collections::HashSet::new(),
        response_extra_announced: std::collections::HashSet::new(),
        announced_req_hops: std::collections::HashMap::new(),
        announced_req_extra_hops: std::collections::HashMap::new(),
        announced_resp_extra_hops: std::collections::HashMap::new(),
        doc_rows: std::collections::HashMap::new(),
        fetch: None,
        dialog: None,
        extra_headers: std::collections::HashMap::new(),
        next_ctx: base_ctx + 1,
        dom_next: 1,
        worlds: vec![World {
            id: base_ctx,
            name: None,
            frame_id: None,
            owner_session: None,
        }],
        child_frames: Vec::new(),
        bindings: std::collections::HashMap::new(),
        init_scripts: Vec::new(),
        init_worlds: Vec::new(),
        init_world_scripts: Vec::new(),
        native_intl: None,
        history_id_base: super::hub::alloc_history_id_base(),
        history_meta: super::history_meta::HistoryMeta::default(),
        object_groups: std::collections::HashMap::new(),
        object_frames: std::collections::HashMap::new(),
        dom_front_pushed: false,
        io_streams: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        ignore_input_events: false,
        intercept_file_chooser: false,
        v8_inspector: None,
        main_csp: None,
        csp_issue_emitted: false,
        audit_issues: Vec::new(),
        manifest_cache: None,
        geolocation_script_id: None,
        file_chooser_script_id: None,
        touch_active: false,
        pending_xhr_hints: std::sync::Mutex::new(std::collections::VecDeque::new()),
        push_tx: None,
        mime_type: "text/html".to_string(),
        deferred_load_loader: None,
        parser_tail_loader: None,
        pause_kind: std::sync::Arc::new(std::sync::Mutex::new(None)),
        paused_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        resumed_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
        log_entries: std::sync::Mutex::new(Vec::new()),
        binding_nonce: uuid::Uuid::new_v4().simple().to_string(),
    };
    let mut page = page;
    page.push_tx = super::push::follow(hub.clone(), child_target_id.clone(), &engine).await;

    let mut out = Out::default();
    let defer_for_debugger;
    let mut prev_active_engine: Option<String> = None;
    let win_sync: Option<(i64, i64)>;
    {
        let mut guard = hub.lock().await;
        if (page.context != super::CONTEXT_ID && !guard.contexts.contains(&page.context))
            || !guard.pages.contains_key(&opener_target_id)
        {
            drop(guard);
            crate::session::close_session_and_wait(&engine).await;
            return;
        }
        let auto_clients: Vec<(u64, bool, bool)> = guard
            .clients
            .iter()
            .filter(|(_, slot)| slot.auto_attach)
            .map(|(cid, slot)| (*cid, slot.auto_attach_tabs, slot.wait_debugger))
            .collect();
        defer_for_debugger = want_nav && auto_clients.iter().any(|(_, _, w)| *w);
        if defer_for_debugger {
            page.pending_popup_url = Some(url.clone());
        }
        let (_, win_bounds, sync_win_vp) = guard.windows.bind_target(
            &child_target_id,
            &page.context,
            false,
            super::window::WindowInit::default(),
        );
        win_sync = sync_win_vp.then_some((win_bounds.width, win_bounds.height));
        let info = info_of(&guard, &page);
        guard.pages.insert(child_target_id.clone(), page);
        if !background {
            if let Some(prev_id) = guard.active_target.replace(child_target_id.clone()) {
                guard.activation_order.retain(|id| id != &child_target_id);
                guard.activation_order.push(child_target_id.clone());
                if prev_id != child_target_id {
                    prev_active_engine =
                        guard.pages.get(&prev_id).map(|p| p.engine_session.clone());
                    let sc: Vec<(u64, Option<String>)> = guard
                        .sessions
                        .values()
                        .filter(|s| s.on(&prev_id) && s.screencast_on)
                        .map(|s| (s.client, guard.level(Some(s.id.as_str()))))
                        .collect();
                    for to in sc {
                        super::deliver(
                            &guard,
                            &mut out,
                            0,
                            to,
                            "Page.screencastVisibilityChanged",
                            json!({ "visible": false }),
                        );
                    }
                }
            }
        }
        if !popup_id.is_empty() {
            guard.popup_targets.insert(
                (opener_target_id.clone(), popup_id),
                child_target_id.clone(),
            );
        }
        for to in guard.discover_targets() {
            super::deliver(
                &guard,
                &mut out,
                0,
                to,
                "Target.targetCreated",
                json!({ "targetInfo": info }),
            );
        }
        for (ac, wants_tabs, waiting) in auto_clients {
            if wants_tabs {
                let _ = super::inspector_extra::attach_tab(
                    &mut guard,
                    &child_target_id,
                    ac,
                    None,
                    true,
                    waiting,
                    &mut out,
                );
            } else {
                let _ =
                    guard.attach_page_from(&child_target_id, 0, ac, None, true, waiting, &mut out);
            }
        }
    }
    for (outbox, frame) in out.spill {
        let _ = outbox.send(frame);
    }
    if let Some((w, h)) = win_sync {
        super::window::sync_engine_viewport(&engine, w, h).await;
    }
    if background {
        super::inspector_extra::set_page_visibility(&engine, false).await;
    } else if let Some(prev_eng) = prev_active_engine {
        super::inspector_extra::set_page_visibility(&prev_eng, false).await;
    }
    super::trace::maybe_start_page_profiler(&hub, &child_target_id).await;
    if want_nav && !defer_for_debugger {
        super::navigation::navigate_target_bg(hub, child_target_id, url).await;
        if background {
            super::inspector_extra::set_page_visibility(&engine, false).await;
        }
    }
}

async fn wait_popup_target(hub: &SharedHub, opener_id: &str, popup_id: &str) -> Option<String> {
    for _ in 0..200 {
        if let Some(tid) = hub
            .lock()
            .await
            .popup_targets
            .get(&(opener_id.to_string(), popup_id.to_string()))
            .cloned()
        {
            return Some(tid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    None
}

async fn navigate_popup_target(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    url: String,
) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        super::navigation::navigate_target_bg(hub, child_tid, url).await;
    }
}

async fn close_popup_target(hub: SharedHub, opener_target_id: String, popup_id: String) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        let _ = super::target::close_http_target(hub, &child_tid).await;
    }
}

#[cfg(test)]
mod tests {
    use super::js_nav_allowed;

    #[test]
    fn round41_js_nav_allowed_blocks_cross_scheme_file_and_javascript() {
        assert!(!js_nav_allowed(
            "https://evil.example/p",
            "file:///etc/passwd"
        ));
        assert!(!js_nav_allowed(
            "http://127.0.0.1:8080/",
            "file:///etc/passwd"
        ));
        assert!(!js_nav_allowed("about:blank", "file:///etc/passwd"));
        assert!(!js_nav_allowed(
            "https://evil.example/",
            "javascript:alert(1)"
        ));
        assert!(js_nav_allowed("file:///tmp/a.html", "file:///tmp/b.html"));
        assert!(js_nav_allowed("https://a.example/", "https://b.example/"));
        assert!(js_nav_allowed("https://a.example/", "about:blank"));
        assert!(js_nav_allowed("https://a.example/", ""));
    }
}
