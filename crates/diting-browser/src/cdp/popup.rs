//! Script-initiated `window.open` / `window.close` / `window.open(url, '_self')`
//! bridge for CDP popup targets, child navigation, and self-close teardown.

use serde_json::{json, Value};

use super::page_side::CDP_EVENT_PREFIX;
use super::{info_of, new_id, Hub, Out, PageSlot, SharedHub};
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
var _send = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventJsonEmitter === 'function')
  ? globalThis.__diting_cdp.mintEventJsonEmitter()
  : function() {};
var _wireEnc = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintPopupWireEncode === 'function')
  ? globalThis.__diting_cdp.mintPopupWireEncode()
  : null;
var _wireDec = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintPopupWireDecode === 'function')
  ? globalThis.__diting_cdp.mintPopupWireDecode()
  : null;
var _seq = 0;
var _popups = Object.create(null);
var _namedPopups = Object.create(null);
if (globalThis.__diting_cdp) {
  globalThis.__diting_cdp.popups = _popups;
  globalThis.__diting_cdp.namedPopups = _namedPopups;
}
globalThis.__diting_deliverPopupMsg = function(payloadJson, senderOrigin, targetOrigin, fromOpener, popupId, wireToken) {
  try {
    var tgt = (targetOrigin === undefined || targetOrigin === null) ? '*' : String(targetOrigin);
    var originOk = (tgt === '*' || tgt === '' || (tgt === '/' ? (senderOrigin && senderOrigin === location.origin) : (tgt === location.origin)));
    if (!originOk) {
      if (wireToken && _wireDec) { try { _wireDec(wireToken, true); } catch (e) {} }
      return;
    }
    var src = fromOpener ? (window.opener || null) : ((popupId && _popups[popupId]) || null);
    if (wireToken && _wireDec) {
      var decoded = _wireDec(wireToken, false);
      if (decoded && decoded.ok === false) {
        var merr = new MessageEvent('messageerror', { data: null, origin: senderOrigin || '', source: src });
        _wireDec(merr);
        window.dispatchEvent(merr);
        return;
      }
      if (decoded && decoded.ok === true) {
        var mev = new MessageEvent('message', {
          data: decoded.data,
          origin: senderOrigin || '',
          source: src,
          ports: decoded.ports || []
        });
        _wireDec(mev);
        window.dispatchEvent(mev);
        return;
      }
    }
    var data = null;
    try { data = JSON.parse(payloadJson); } catch (e) { data = payloadJson; }
    var ev = new MessageEvent('message', {
      data: data,
      origin: senderOrigin || '',
      source: src
    });
    if (_wireDec) _wireDec(ev);
    window.dispatchEvent(ev);
  } catch (e) {}
};
globalThis.__diting_markPopupClosed = function(popupId) {
  try {
    if (popupId && _popups[popupId]) _popups[popupId].closed = true;
  } catch (e) {}
};
function _resolve(u) {
  if (u === undefined || u === null || u === '' || u === 'about:blank') return 'about:blank';
  try { return new URL(String(u), location.href).href; } catch (e) { return String(u); }
}
function _resolveStrictOpen(u) {
  if (u === undefined || u === null || u === '') return 'about:blank';
  var s = String(u);
  if (s === 'about:blank') return 'about:blank';
  try {
    return new URL(s, location.href).href;
  } catch (e) {
    throw new DOMException("Failed to execute 'open' on 'Window': Unable to open a window with invalid URL '" + s + "'.", 'SyntaxError');
  }
}
var _prevOpen = typeof window.open === 'function' ? window.open : null;
window.open = function open(url, target, features) {
  var tgt = (target === undefined || target === null) ? '' : String(target);
  var resolved = _resolveStrictOpen(url);
  if (url !== undefined && url !== null && /^\s*javascript:/i.test(String(url).replace(/[\t\n\r]/g, '')) && _prevOpen) {
    return _prevOpen.apply(this, arguments);
  }
  if (tgt === '_self') {
    _send('__diting_self_nav', { url: resolved });
    return window;
  }
  if (tgt && tgt !== '_blank' && tgt !== '_parent' && tgt !== '_top') {
    var existing = _namedPopups[tgt];
    if (existing && !existing.closed) {
      if (url !== undefined && url !== null && String(url) !== '') {
        existing.location.href = resolved;
      }
      return existing;
    }
  }
  var pid = 'popup_' + (++_seq);
  var curUrl = resolved;
  var featStr = (features === undefined || features === null) ? '' : String(features);
  var _wm = /(?:^|[,\s])width\s*=\s*(-?\d+)/i.exec(featStr);
  var _hm = /(?:^|[,\s])height\s*=\s*(-?\d+)/i.exec(featStr);
  var _pw = _wm ? Math.max(100, parseInt(_wm[1], 10) || 100) : (window.outerWidth || 800);
  var _ph = _hm ? Math.max(100, parseInt(_hm[1], 10) || 100) : (window.outerHeight || 600);
  var _px = 0, _py = 0;
  var handle = {
    closed: false,
    opener: window,
    name: (tgt && tgt !== '_blank') ? tgt : '',
    get origin() { try { return new URL(curUrl).origin; } catch (e) { return ''; } },
    get innerWidth() { return _pw; },
    get innerHeight() { return _ph; },
    get outerWidth() { return _pw; },
    get outerHeight() { return _ph; },
    get screenX() { return _px; },
    get screenY() { return _py; },
    get screenLeft() { return _px; },
    get screenTop() { return _py; },
    resizeTo: function(w, h) {
      if (handle.closed) return;
      var nw = Number(w), nh = Number(h);
      if (isFinite(nw)) _pw = Math.max(100, Math.round(nw));
      if (isFinite(nh)) _ph = Math.max(100, Math.round(nh));
    },
    resizeBy: function(dw, dh) {
      handle.resizeTo(_pw + Number(dw), _ph + Number(dh));
    },
    moveTo: function(x, y) {
      var nx = Number(x), ny = Number(y);
      if (isFinite(nx)) _px = Math.round(nx);
      if (isFinite(ny)) _py = Math.round(ny);
    },
    moveBy: function(dx, dy) {
      handle.moveTo(_px + Number(dx), _py + Number(dy));
    },
    document: { readyState: 'complete' },
    addEventListener: function(ty, fn) {
      if (ty === 'load' && typeof fn === 'function') setTimeout(function(){ try { fn({ type: 'load' }); } catch(_) {} }, 0);
    },
    removeEventListener: function() {},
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
    postMessage: function(msg, targetOrigin, transfer) {
      var t = '*';
      var tx = transfer;
      if (typeof targetOrigin === 'object' && targetOrigin !== null) {
        t = (targetOrigin.targetOrigin === undefined || targetOrigin.targetOrigin === null) ? '/' : String(targetOrigin.targetOrigin);
        tx = targetOrigin.transfer;
      } else if (targetOrigin !== undefined && targetOrigin !== null) {
        t = String(targetOrigin);
      }
      var wireToken = 0;
      var payload = 'null';
      if (_wireEnc) {
        wireToken = _wireEnc(msg, tx);
      } else {
        try { payload = JSON.stringify(msg); } catch (e) {}
      }
      _send('__diting_popup_postmsg', { popupId: pid, payload: payload, targetOrigin: t, wireToken: wireToken });
    }
  };
  var feat = (features === undefined || features === null) ? '' : String(features).toLowerCase();
  var noopener = false;
  if (feat) {
    var fparts = feat.split(/[,\s]+/);
    for (var fi = 0; fi < fparts.length; fi++) {
      var fp = fparts[fi];
      if (!fp) continue;
      var eq = fp.indexOf('=');
      var fk = eq >= 0 ? fp.slice(0, eq).trim() : fp.trim();
      var fv = eq >= 0 ? fp.slice(eq + 1).trim() : '';
      if (fk === 'noopener' || fk === 'noreferrer') {
        if (eq < 0 || fv === '' || fv === 'yes' || fv === 'true') {
          noopener = true;
        } else if (fv === 'no' || fv === 'false' || fv === '0') {
          noopener = false;
        } else {
          var fnum = parseInt(fv, 10);
          noopener = !isNaN(fnum) && fnum !== 0;
        }
      }
    }
  }
  var openerOrigin = '';
  var sessionSnapshot = [];
  try {
    openerOrigin = String(location.origin || '');
    if (!noopener && typeof sessionStorage !== 'undefined' && sessionStorage) {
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
  try {
    Object.defineProperty(handle, '__ditingPopupId', { value: pid, configurable: true });
    Object.defineProperty(handle, '__ditingReplacePopupHandle', {
      value: function(realWin) {
        _popups[pid] = realWin;
        if (handle.name && _namedPopups[handle.name] === handle) {
          _namedPopups[handle.name] = realWin;
        }
      },
      configurable: true
    });
  } catch (e) {}
  if (handle.name) _namedPopups[handle.name] = handle;
  var featRaw = (features === undefined || features === null) ? '' : String(features);
  _send('Page.windowOpen', {
    url: resolved,
    windowName: tgt,
    windowFeatures: featRaw ? featRaw.split(',').map(function(s){ return s.trim(); }).filter(Boolean) : [],
    userGesture: true
  });
  var _isLocalInIsolate = /^(?:blob|data):/i.test(resolved);
  if (!_isLocalInIsolate) {
    _send('__diting_window_open', {
      popupId: pid,
      url: resolved,
      target: tgt,
      noopener: noopener,
      background: false,
      openerOrigin: openerOrigin,
      sessionSnapshot: sessionSnapshot
    });
  }
  return noopener ? null : handle;
};
globalThis.__diting_openFormPostPopup = function(url, target, postMethod, postBody, noopener) {
  var tgt = (target === undefined || target === null) ? '_blank' : String(target);
  var resolved = _resolve(url);
  var pid = 'popup_' + (++_seq);
  var curUrl = resolved;
  var handle = {
    closed: false,
    opener: window,
    name: (tgt && tgt !== '_blank') ? tgt : '',
    get origin() { try { return new URL(curUrl).origin; } catch (e) { return ''; } },
    document: { readyState: 'complete' },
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
    postMessage: function(msg, targetOrigin, transfer) {
      var t = '*';
      var tx = transfer;
      if (typeof targetOrigin === 'object' && targetOrigin !== null) {
        t = (targetOrigin.targetOrigin === undefined || targetOrigin.targetOrigin === null) ? '/' : String(targetOrigin.targetOrigin);
        tx = targetOrigin.transfer;
      } else if (targetOrigin !== undefined && targetOrigin !== null) {
        t = String(targetOrigin);
      }
      var wireToken = 0;
      var payload = 'null';
      if (_wireEnc) {
        wireToken = _wireEnc(msg, tx);
      } else {
        try { payload = JSON.stringify(msg); } catch (e) {}
      }
      _send('__diting_popup_postmsg', { popupId: pid, payload: payload, targetOrigin: t, wireToken: wireToken });
    }
  };
  var openerOrigin = '';
  try { openerOrigin = String(location.origin || ''); } catch (e) {}
  _popups[pid] = handle;
  try {
    Object.defineProperty(handle, '__ditingPopupId', { value: pid, configurable: true });
    Object.defineProperty(handle, '__ditingReplacePopupHandle', {
      value: function(realWin) {
        _popups[pid] = realWin;
        if (handle.name && _namedPopups[handle.name] === handle) {
          _namedPopups[handle.name] = realWin;
        }
      },
      configurable: true
    });
  } catch (e) {}
  if (handle.name) _namedPopups[handle.name] = handle;
  _send('__diting_window_open', {
    popupId: pid,
    url: resolved,
    target: tgt,
    noopener: !!noopener,
    background: false,
    openerOrigin: openerOrigin,
    sessionSnapshot: [],
    postMethod: String(postMethod || 'POST'),
    postBody: String(postBody || '')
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
            if (typeof globalThis.__ditingFirePing === 'function') globalThis.__ditingFirePing(el);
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
    XMLHttpRequest.prototype.open = function open(method, url) {
      if (arguments.length < 2) {
        return _origOpen.apply(this, arguments);
      }
      var m = String(method);
      var u = String(url);
      this.__diting_xhr_m = (m || 'GET').toUpperCase();
      this.__diting_xhr_u = _resolve(u);
      this.__diting_xhr_async = (arguments.length < 3) ? true : Boolean(arguments[2]);
      var fwd = [m, u];
      for (var i = 2; i < arguments.length; i++) fwd.push(arguments[i]);
      return _origOpen.apply(this, fwd);
    };
    XMLHttpRequest.prototype.send = function send() {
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
try {
  if (globalThis.__diting_cdp) {
    globalThis.__diting_cdp.onStorageMutation = function(origin, isLocal, key, oldVal, newVal) {
      _send('__diting_dom_storage', {
        securityOrigin: origin || (location && location.origin) || '',
        isLocalStorage: !!isLocal,
        key: key === undefined ? null : key,
        oldValue: oldVal === undefined ? null : oldVal,
        newValue: newVal === undefined ? null : newVal
      });
    };
  }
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
  var _bcs = new Map();
  if (globalThis.__diting_cdp) {
    globalThis.__diting_cdp.onBroadcastOpen = function(ch, orig) { if (ch) _bcs.set(ch, String(orig || '')); };
    globalThis.__diting_cdp.onBroadcastClose = function(ch) { if (ch) _bcs.delete(ch); };
    globalThis.__diting_cdp.onBroadcastPost = function(origin, name, data) {
      try {
        _send('__diting_bc_post', {
          origin: String(origin || (location && location.origin) || ''),
          name: String(name || ''),
          payload: JSON.stringify(data)
        });
      } catch (_) {}
    };
  }
  Object.defineProperty(globalThis, '__diting_deliverBroadcast', {
    configurable: true, writable: true, enumerable: false,
    value: function(origin, name, payloadJson) {
      var data;
      try { data = JSON.parse(payloadJson); } catch (_) { return; }
      _bcs.forEach(function(savedOrig, ch) {
        if (!ch || ch.name !== name) return;
        var chOrig = String(savedOrig || (location && location.origin) || '');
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
    format!(
        "{POPUP_HOOK_JS}\n{}\n{}",
        super::workers::WORKER_TARGET_HOOK_JS,
        super::page_side::CONSOLE_ARGS_HOOK_JS
    )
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
            let post_method = params
                .get("postMethod")
                .and_then(Value::as_str)
                .filter(|m| {
                    *m == "POST" || *m == "POST_TEXT_PLAIN" || m.starts_with("POST_MULTIPART:")
                })
                .map(str::to_string);
            let post_body = post_method.as_ref().map(|_| {
                params
                    .get("postBody")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            });
            let initiator_url = (!source_url.is_empty()).then_some(source_url);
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
                    post_method,
                    post_body,
                    initiator_url,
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
            let initiator_url = (!source_url.is_empty()).then_some(source_url);
            tokio::spawn(async move {
                navigate_popup_target(shared, tid, popup_id, url, initiator_url).await;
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
            let notify_opener = hub.pages.get(target_id).and_then(|p| {
                let opener_id = p.opener_id.as_ref()?;
                let pid = p.popup_id.as_ref()?.clone();
                let opener_eng = hub.pages.get(opener_id)?.engine_session.clone();
                Some((opener_eng, pid))
            });
            tokio::spawn(async move {
                if let Some((opener_eng, pid)) = notify_opener {
                    let pid_lit = serde_json::to_string(&pid).unwrap_or_else(|_| "\"\"".into());
                    let js = format!(
                        "if (typeof globalThis.__diting_markPopupClosed === 'function') globalThis.__diting_markPopupClosed({pid_lit});"
                    );
                    let _ = send_command(&opener_eng, |reply| SessionCommand::Eval {
                        script: js,
                        timeout_ms: Some(1500),
                        reply,
                    })
                    .await;
                }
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
        "__diting_popup_postmsg" => {
            let popup_id = params
                .get("popupId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let payload = params
                .get("payload")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    params
                        .get("msg")
                        .and_then(|v| serde_json::to_string(v).ok())
                        .unwrap_or_else(|| "null".to_string())
                });
            if popup_id.is_empty() || payload.len() > MAX_BROADCAST_PAYLOAD_BYTES {
                return true;
            }
            let wire_token = super::popup_wire::extract_wire_token(params);
            let target_origin = params
                .get("targetOrigin")
                .and_then(Value::as_str)
                .unwrap_or("*")
                .to_string();
            let sender_origin = hub
                .pages
                .get(target_id)
                .map(|p| super::security_origin(&p.url))
                .filter(|o| o != "://")
                .unwrap_or_default();
            enqueue_postmsg_fifo(
                format!("to_popup:{tid}:{popup_id}"),
                Box::pin(async move {
                    deliver_popup_postmessage(
                        shared,
                        tid,
                        popup_id,
                        payload,
                        sender_origin,
                        target_origin,
                        wire_token,
                    )
                    .await;
                }),
            );
            true
        }
        "__diting_opener_postmsg" => {
            let payload = params
                .get("payload")
                .and_then(Value::as_str)
                .unwrap_or("null")
                .to_string();
            if payload.len() > MAX_BROADCAST_PAYLOAD_BYTES {
                return true;
            }
            let wire_token = super::popup_wire::extract_wire_token(params);
            let target_origin = params
                .get("targetOrigin")
                .and_then(Value::as_str)
                .unwrap_or("*")
                .to_string();
            let route = hub.pages.get(target_id).and_then(|p| {
                if !p.can_access_opener {
                    return None;
                }
                let opener_id = p.opener_id.as_ref()?.clone();
                let opener_eng = hub.pages.get(&opener_id)?.engine_session.clone();
                let sender_origin = {
                    let o = super::security_origin(&p.url);
                    if o == "://" {
                        String::new()
                    } else {
                        o
                    }
                };
                let popup_id = p.popup_id.clone().unwrap_or_default();
                Some((opener_id, opener_eng, sender_origin, popup_id))
            });
            if let Some((opener_id, opener_eng, sender_origin, popup_id)) = route {
                enqueue_postmsg_fifo(
                    format!("to_opener:{opener_id}"),
                    Box::pin(async move {
                        let js = super::popup_wire::build_deliver_popup_msg_js(
                            &payload,
                            &sender_origin,
                            &target_origin,
                            false,
                            &popup_id,
                            wire_token,
                        );
                        let _ = send_command(&opener_eng, |reply| SessionCommand::Eval {
                            script: js,
                            timeout_ms: Some(3000),
                            reply,
                        })
                        .await;
                    }),
                );
            }
            true
        }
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
    post_method: Option<String>,
    post_body: Option<String>,
    initiator_url: Option<String>,
) {
    let Some((
        _slot_guard,
        owner,
        context,
        base_ctx,
        context_jar,
        context_cache,
        context_origin_ctx,
        context_proxy,
        inherit_ignore_cert,
    )) = ({
        let mut guard = hub.lock().await;
        let hub_ignore_cert = guard.ignore_cert_errors;
        let info = guard
            .pages
            .get(&opener_target_id)
            .map(|p| (p.owner, p.context.clone(), p.ignore_cert_errors));
        info.and_then(|(owner, ctx, opener_ignore_cert)| {
            let slot_guard = guard.reserve_owner_page_slot(
                owner,
                MAX_PAGES_PER_OWNER,
                super::target::MAX_CDP_PAGES,
            )?;
            let b = guard.next_page_ctx_base + 1;
            guard.next_page_ctx_base += 1000;
            let (jar, cache, origin_ctx, proxy) = guard
                .contexts
                .ensure_resources(&ctx, ctx == super::CONTEXT_ID);
            Some((
                slot_guard,
                owner,
                ctx,
                b,
                Some(jar),
                cache,
                origin_ctx,
                proxy,
                hub_ignore_cert || opener_ignore_cert,
            ))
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
            Some(context_origin_ctx),
            Some(storage_partition),
            context_proxy,
        )
    };
    let mut engine_guard = super::hub::EngineSessionDropGuard::new(engine.clone());
    if send_command(&engine, |reply| SessionCommand::InitialNavigation { reply })
        .await
        .is_err()
    {
        crate::session::close_session_and_wait(&engine).await;
        return;
    }
    super::target::install_default_init_scripts(&engine, true).await;
    if inherit_ignore_cert {
        let _ = super::emulation::page_run(
            &engine,
            "Security.setIgnoreCertificateErrors",
            &json!({ "ignore": true }),
        )
        .await;
    }
    if !noopener {
        let opener_orig_lit =
            serde_json::to_string(&opener_origin).unwrap_or_else(|_| "\"\"".into());
        let opener_ss_lit =
            serde_json::to_string(&session_snapshot).unwrap_or_else(|_| "[]".into());
        let opener_src = format!(
            "(function(){{\
            var _send = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintEventJsonEmitter === 'function')\
                ? globalThis.__diting_cdp.mintEventJsonEmitter()\
                : function() {{}};\
            var _wireEnc = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintPopupWireEncode === 'function')\
                ? globalThis.__diting_cdp.mintPopupWireEncode()\
                : null;\
            var _opOrig = {opener_orig_lit};\
            var _opSsMap = new Map({opener_ss_lit});\
            var _opSs = {{\
                get length() {{ return _opSsMap.size; }},\
                key: function(i) {{ var ks = Array.from(_opSsMap.keys()); return (i >= 0 && i < ks.length) ? ks[i] : null; }},\
                getItem: function(k) {{ k = String(k); return _opSsMap.has(k) ? _opSsMap.get(k) : null; }},\
                setItem: function(k, v) {{ _opSsMap.set(String(k), String(v)); }},\
                removeItem: function(k) {{ _opSsMap.delete(String(k)); }},\
                clear: function() {{ _opSsMap.clear(); }}\
            }};\
            var _op = {{\
                closed: false,\
                opener: null,\
                origin: _opOrig,\
                get localStorage() {{\
                    if (_opOrig && location.origin === _opOrig) return window.localStorage;\
                    throw new DOMException('Blocked a frame from accessing a cross-origin frame.', 'SecurityError');\
                }},\
                get sessionStorage() {{\
                    if (_opOrig && location.origin === _opOrig) return _opSs;\
                    throw new DOMException('Blocked a frame from accessing a cross-origin frame.', 'SecurityError');\
                }},\
                postMessage: function(msg, targetOrigin, transfer) {{\
                    var t = '*';\
                    var tx = transfer;\
                    if (typeof targetOrigin === 'object' && targetOrigin !== null) {{\
                        t = (targetOrigin.targetOrigin === undefined || targetOrigin.targetOrigin === null) ? '/' : String(targetOrigin.targetOrigin);\
                        tx = targetOrigin.transfer;\
                    }} else if (targetOrigin !== undefined && targetOrigin !== null) {{\
                        t = String(targetOrigin);\
                    }}\
                    var wireToken = 0;\
                    var payload = 'null';\
                    if (_wireEnc) {{\
                        wireToken = _wireEnc(msg, tx);\
                    }} else {{\
                        try {{ payload = JSON.stringify(msg); }} catch (e) {{}}\
                    }}\
                    _send('__diting_opener_postmsg', {{ payload: payload, targetOrigin: t, wireToken: wireToken }});\
                }},\
                focus: function() {{}},\
                blur: function() {{}}\
            }};\
            _op.top = _op; _op.self = _op; _op.window = _op; _op.parent = _op;\
            try {{\
                Object.defineProperty(window, 'opener', {{ value: _op, writable: true, configurable: true, enumerable: true }});\
            }} catch (e) {{ window.opener = _op; }}\
        }})();"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::AddInitScript {
                identifier: "__diting_popup_opener".to_string(),
                source: opener_src,
                run_immediately: true,
            },
            reply,
        })
        .await;
    }
    if !noopener && !opener_origin.is_empty() && !session_snapshot.is_empty() {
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
                    if (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.emitCdpEvent === 'function') {{\
                        globalThis.__diting_cdp.emitCdpEvent({pfx_lit} + '{{\"method\":\"__diting_popup_session_seeded\",\"params\":{{}}}}');\
                    }}\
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
    let mut page = PageSlot::new(
        owner,
        child_target_id.clone(),
        engine.clone(),
        context,
        "about:blank".to_string(),
        String::new(),
        base_ctx,
    );
    page.opener_id = Some(opener_target_id.clone());
    page.opener_frame_id = Some(opener_target_id.clone());
    page.can_access_opener = !noopener;
    page.popup_id = (!popup_id.is_empty()).then_some(popup_id.clone());
    page.ignore_cert_errors = inherit_ignore_cert;
    page.push_tx = super::push::follow(hub.clone(), child_target_id.clone(), &engine).await;

    let mut out = Out::default();
    let defer_for_debugger;
    let mut prev_active_engine: Option<String> = None;
    let win_sync: Option<(i64, i64)>;
    {
        let mut guard = hub.lock().await;
        if (owner != 0 && !guard.clients.contains_key(&owner))
            || (page.context != super::CONTEXT_ID
                && !guard.contexts.contains_non_default(&page.context))
            || !guard.pages.contains_key(&opener_target_id)
        {
            drop(guard);
            if let Some(dead) = engine_guard.disarm() {
                crate::session::close_session_and_wait(&dead).await;
            }
            return;
        }
        let _ = engine_guard.disarm();
        let auto_clients: Vec<(u64, bool, bool)> = guard
            .clients
            .iter()
            .filter(|(_, slot)| slot.auto_attach)
            .map(|(cid, slot)| (*cid, slot.auto_attach_tabs, slot.wait_debugger))
            .collect();
        defer_for_debugger = want_nav && auto_clients.iter().any(|(_, _, w)| *w);
        if defer_for_debugger {
            page.pending_popup_url = Some(super::hub::PendingPopupNav {
                url: url.clone(),
                method: post_method.clone(),
                body: post_body.clone(),
                initiator_url: initiator_url.clone(),
            });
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
    super::hub::drain_spill(out.spill);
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
        super::navigation::navigate_target_bg_opts(
            hub,
            child_target_id,
            url,
            post_method,
            post_body,
            initiator_url,
        )
        .await;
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
    initiator_url: Option<String>,
) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        super::navigation::navigate_target_bg_opts(hub, child_tid, url, None, None, initiator_url)
            .await;
    }
}

async fn close_popup_target(hub: SharedHub, opener_target_id: String, popup_id: String) {
    if let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await {
        let child_eng = hub
            .lock()
            .await
            .pages
            .get(&child_tid)
            .map(|p| p.engine_session.clone());
        if let Some(eng) = child_eng {
            let _ = send_command(&eng, |reply| SessionCommand::Eval {
                script: "if (typeof globalThis.__ditingDispatchPageUnload === 'function') globalThis.__ditingDispatchPageUnload();".to_string(),
                timeout_ms: Some(3000),
                reply,
            })
            .await;
        }
        let _ = super::target::close_http_target(hub, &child_tid).await;
    }
}

type PostMsgFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

fn enqueue_postmsg_fifo(key: String, mut fut: PostMsgFuture) {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    static QUEUES: LazyLock<Mutex<HashMap<String, UnboundedSender<PostMsgFuture>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    let mut map = QUEUES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tx) = map.get(&key) {
        match tx.send(fut) {
            Ok(()) => return,
            Err(e) => fut = e.0,
        }
    }
    let (tx, mut rx) = unbounded_channel::<PostMsgFuture>();
    let _ = tx.send(fut);
    let key_drop = key.clone();
    map.insert(key, tx);
    drop(map);
    tokio::spawn(async move {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv()).await {
                Ok(Some(f)) => f.await,
                _ => {
                    let mut m = QUEUES
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if rx.is_empty() {
                        m.remove(&key_drop);
                        break;
                    }
                }
            }
        }
    });
}

async fn deliver_popup_postmessage(
    hub: SharedHub,
    opener_target_id: String,
    popup_id: String,
    payload: String,
    sender_origin: String,
    target_origin: String,
    wire_token: u64,
) {
    let Some(child_tid) = wait_popup_target(&hub, &opener_target_id, &popup_id).await else {
        return;
    };
    let child_eng = hub
        .lock()
        .await
        .pages
        .get(&child_tid)
        .map(|p| p.engine_session.clone());
    let Some(child_eng) = child_eng else {
        return;
    };
    let js = super::popup_wire::build_deliver_popup_msg_js(
        &payload,
        &sender_origin,
        &target_origin,
        true,
        &popup_id,
        wire_token,
    );
    let _ = send_command(&child_eng, |reply| SessionCommand::Eval {
        script: js,
        timeout_ms: Some(3000),
        reply,
    })
    .await;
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
