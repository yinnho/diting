//! Script-initiated `window.open` / `window.close` / `window.open(url, '_self')`
//! bridge for CDP popup targets, child navigation, and self-close teardown.

use serde_json::Value;

use super::Hub;
use super::popup_spawn::{
    close_popup_target, deliver_popup_postmessage, enqueue_postmsg_fifo, navigate_popup_target,
    open_popup_target,
};
use crate::session::{SessionCommand, send_command};

/// Init script installed on every CDP page target so `window.open(...)` and
/// `window.close()` signal the CDP hub via the hidden `CDP_EVENT_PREFIX` channel.
pub(super) const POPUP_HOOK_JS: &str = r#"(function(){
if (globalThis.__diting_popup_hooked) return;
try {
  var _O = Object;
  var _gopd = _O.getOwnPropertyDescriptor;
  var _gopn = _O.getOwnPropertyNames;
  var _gops = _O.getOwnPropertySymbols;
  var _gpo = _O.getPrototypeOf;
  var _create = _O.create;
  var _hasOwn = _O.prototype.hasOwnProperty;
  var _WM = WeakMap;
  var _wmGet = _WM.prototype.get;
  var _wmSet = _WM.prototype.set;
  var _wmHas = _WM.prototype.has;
  var _Set = Set;
  var _setAdd = _Set.prototype.add;
  var _setHas = _Set.prototype.has;
  var _setForEach = _Set.prototype.forEach;
  var _Proxy = Proxy;
  var _rGet = Reflect.get;
  var _rDef = Reflect.defineProperty;
  var _rOwn = Reflect.ownKeys;
  var _call = Function.prototype.call.bind(Function.prototype.call);
  var _bind = Function.prototype.call.bind(Function.prototype.bind);
  var _b = new _Set();
  var _cw = _create(null);
  var _addClean = function(obj) {
    if (!obj) return;
    var ks = _gopn(obj);
    for (var i = 0; i < ks.length; i++) {
      var k = ks[i];
      if (k.indexOf('__diting') === 0) continue;
      _call(_setAdd, _b, k);
      if (!_call(_hasOwn, _cw, k)) {
        var d = _gopd(obj, k);
        if (d) {
          if (d.get || d.set) {
            _cw[k] = { get: d.get, set: d.set, enumerable: !!d.enumerable };
          } else if (typeof d.value === 'function') {
            _cw[k] = { value: d.value, enumerable: !!d.enumerable };
          } else if (d.value !== null && typeof d.value === 'object' && k !== 'opener') {
            _cw[k] = { value: d.value, enumerable: !!d.enumerable };
          }
        }
      }
    }
  };
  _addClean(globalThis);
  if (typeof Window === 'function' && Window.prototype) {
    _addClean(Window.prototype);
  }
  if (typeof EventTarget === 'function' && EventTarget.prototype) {
    _addClean(EventTarget.prototype);
  }
  ['undefined','NaN','Infinity','eval','window','self','globalThis'].forEach(function(k){ _call(_setAdd, _b, k); });
  if (globalThis.__diting_cdp) {
    globalThis.__diting_cdp.isoBuiltins = _b;
    globalThis.__diting_cdp.isoCleanWin = _cw;
    globalThis.__diting_cdp.hasOwn = function(o, k) { return _call(_hasOwn, o, k); };
    globalThis.__diting_cdp.fnCall = _call;
    var _cp = new _WM();
    var _objProto = _O.prototype;
    var _snapProto = function(p) {
      if (!p || typeof p !== 'object' || p === _objProto || _call(_wmHas, _cp, p)) return;
      var m = _create(null);
      var pks = _gopn(p);
      for (var j = 0; j < pks.length; j++) {
        var pk = pks[j];
        var pd = _gopd(p, pk);
        if (pd) m[pk] = pd;
      }
      var psyms = _gops(p);
      for (var j = 0; j < psyms.length; j++) {
        var ps = psyms[j];
        var pd2 = _gopd(p, ps);
        if (pd2) m[ps] = pd2;
      }
      _call(_wmSet, _cp, p, m);
    };
    var _esBuiltins = _create(null);
    ['Object','Function','Array','String','Number','Boolean','Symbol','BigInt','RegExp','Date',
     'Error','EvalError','RangeError','ReferenceError','SyntaxError','TypeError','URIError',
     'AggregateError','SuppressedError','Promise','Map','Set','WeakMap','WeakSet','WeakRef',
     'FinalizationRegistry','Proxy','Reflect','JSON','Math','Intl','Atomics','ArrayBuffer',
     'SharedArrayBuffer','DataView','Int8Array','Uint8Array','Uint8ClampedArray','Int16Array',
     'Uint16Array','Int32Array','Uint32Array','Float16Array','Float32Array','Float64Array',
     'BigInt64Array','BigUint64Array','WebAssembly','Iterator','DisposableStack','AsyncDisposableStack'
    ].forEach(function(k){ _esBuiltins[k] = 1; });
    var _cwKeys = _gopn(_cw);
    for (var _ci = 0; _ci < _cwKeys.length; _ci++) {
      var _ck = _cwKeys[_ci];
      if (_esBuiltins[_ck]) continue;
      var _c0 = _ck.charCodeAt(0);
      if (_c0 < 65 || _c0 > 90) continue;
      var cd = _cw[_ck];
      var fn = cd && cd.value;
      if (typeof fn === 'function' && fn.prototype) {
        var cur = fn.prototype;
        for (var depth = 0; depth < 12 && cur && cur !== _objProto; depth++) {
          _snapProto(cur);
          cur = _gpo(cur);
        }
      }
    }
    globalThis.__diting_cdp.isoCleanProtos = _cp;
    globalThis.__diting_cdp.isoCleanProtoGet = function(p) {
      return p ? _call(_wmGet, _cp, p) : undefined;
    };
    globalThis.__diting_cdp.getIsoProto = function(id, hostWin) {
      var __cdp = globalThis.__diting_cdp;
      var __gw = __cdp.iso_worlds || (__cdp.iso_worlds = _create(null));
      if (__gw[id]) return __gw[id];
      var hw = hostWin || globalThis;
      var isMain = (hw === globalThis);
      var bag = _create(null);
      var bound = _create(null);
      var bi = (__cdp && __cdp.isoBuiltins) || globalThis.__diting_builtins;
      var cw = isMain ? (__cdp && __cdp.isoCleanWin) : null;
      var inNamed = false;
      var isAllowed = function(p) {
        if (typeof p !== 'string') return false;
        if (p.indexOf('__diting') === 0) return false;
        if (globalThis.__diting_bindings && globalThis.__diting_bindings[p]) return true;
        return bi ? _call(_setHas, bi, p) : (p in hw);
      };
      var findDesc = function(obj, p) {
        var cur = obj;
        while (cur && cur !== _objProto) {
          var d = _gopd(cur, p);
          if (d) return d;
          cur = _gpo(cur);
        }
        return undefined;
      };
      var namedEl = function(t, p) {
        if (inNamed || typeof p !== 'string' || !p || p.charCodeAt(0) === 95) return null;
        var d = _call(_hasOwn, t, 'document') ? t.document : null;
        if (!d || typeof d.getElementById !== 'function') return null;
        inNamed = true;
        try {
          var el = d.getElementById(p);
          return el || null;
        } catch (e) { return null; } finally { inNamed = false; }
      };
      var wrapFn = function(p, v) {
        if (typeof v === 'function' && !('prototype' in v) && !(p.length > 0 && p.charCodeAt(0) >= 65 && p.charCodeAt(0) <= 90)) {
          return bound[p] || (bound[p] = _bind(v, hw));
        }
        return v;
      };
      var protoProxy = new _Proxy(bag, {
        has: function(t, p) {
          if (_call(_hasOwn, t, p)) return true;
          if (typeof p === 'symbol') return (p in t);
          if (isAllowed(p)) return true;
          if (p in t) return true;
          return namedEl(t, p) !== null;
        },
        get: function(t, p, receiver) {
          if (_call(_hasOwn, t, p)) return t[p];
          if (typeof p === 'symbol') return _rGet(t, p, receiver);
          if (isAllowed(p)) {
            if (cw && _call(_hasOwn, cw, p)) {
              var cd = cw[p];
              if (cd.get) return _call(cd.get, hw);
              return wrapFn(p, cd.value);
            }
            return wrapFn(p, _rGet(hw, p, hw));
          }
          if (p in t) return _rGet(t, p, receiver);
          var nel = namedEl(t, p);
          return nel !== null ? nel : undefined;
        },
        set: function(t, p, v, receiver) {
          if (receiver && receiver !== protoProxy) {
            if (p === 'location' || p === 'name' || p === 'status') {
              var cd = cw && _call(_hasOwn, cw, p) ? cw[p] : findDesc(hw, p);
              if (cd && typeof cd.set === 'function') {
                _call(cd.set, hw, v);
                return true;
              }
            }
            return _rDef(receiver, p, { value: v, writable: true, enumerable: true, configurable: true });
          }
          t[p] = v;
          return true;
        },
        deleteProperty: function(t, p) {
          delete t[p];
          return true;
        },
        getOwnPropertyDescriptor: function(t, p) {
          if (_call(_hasOwn, t, p)) return _gopd(t, p);
          if (typeof p !== 'string' || !isAllowed(p)) return undefined;
          var d = (cw && _call(_hasOwn, cw, p)) ? cw[p] : findDesc(hw, p);
          if (!d) return undefined;
          var val = d.get ? _call(d.get, hw) : wrapFn(p, 'value' in d ? d.value : _rGet(hw, p, hw));
          return { value: val, writable: true, enumerable: !!d.enumerable, configurable: true };
        },
        ownKeys: function(t) {
          var out = _rOwn(t);
          if (bi) {
            var seen = new _Set(out);
            _call(_setForEach, bi, function(k) {
              if (!_call(_setHas, seen, k)) { _call(_setAdd, seen, k); out.push(k); }
            });
          }
          return out;
        }
      });
      bag.__hostWin = hw;
      __gw[id] = protoProxy;
      delete bag.__hostWin;
      return protoProxy;
    };
  } else {
    globalThis.__diting_builtins = _b;
  }
} catch (e) {}
globalThis.__diting_popup_hooked = true;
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
        var minit = {
          data: decoded.data,
          origin: senderOrigin || '',
          source: src,
          ports: decoded.ports || []
        };
        if (decoded.data === undefined) minit.__rawUndefinedData = true;
        var mev = new MessageEvent('message', minit);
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
globalThis.__diting_adoptSameOriginPopup = function(popupId, url) {
  try {
    var h = popupId && _popups[popupId];
    if (!h || h.closed) return;
    if (typeof h.__ditingAdoptLocal === 'function') {
      h.__ditingAdoptLocal(url);
    }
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
window.open = function open() {
  if (this !== undefined && this !== null && this !== globalThis && !(typeof Window === 'function' && this instanceof Window)) {
    throw new TypeError("Illegal invocation");
  }
  var url = arguments[0], target = arguments[1], features = arguments[2];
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
    if (typeof document !== 'undefined' && document && typeof document.querySelectorAll === 'function') {
      var namedFrames = document.querySelectorAll('iframe, frame');
      for (var nfi = 0; nfi < namedFrames.length; nfi++) {
        var nf = namedFrames[nfi];
        if (nf && nf.getAttribute && nf.getAttribute('name') === tgt) {
          if (url !== undefined && url !== null && String(url) !== '') {
            nf.src = resolved;
          }
          return nf.contentWindow || null;
        }
      }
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
  var _loc = {
    get href() { return curUrl; },
    set href(v) {
      var raw = String(v);
      if (/^\s*javascript:/i.test(raw.replace(/[\t\n\r]/g, '')) && typeof handle.__ditingJsNav === 'function') {
        handle.__ditingJsNav(raw);
        return;
      }
      curUrl = _resolve(v);
      if (handle.__ditingSkipCdpOpen && typeof handle.__ditingLocalNav === 'function') {
        handle.__ditingLocalNav(curUrl);
        return;
      }
      _send('__diting_popup_nav', { popupId: pid, url: curUrl });
    },
    assign: function(v) { _loc.href = v; },
    replace: function(v) { _loc.href = v; },
    toString: function() { return curUrl; }
  };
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
    get location() { return _loc; },
    set location(v) { _loc.href = v; },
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
  var noreferrer = false;
  if (feat) {
    var fparts = feat.split(/[,\s]+/);
    for (var fi = 0; fi < fparts.length; fi++) {
      var fp = fparts[fi];
      if (!fp) continue;
      var eq = fp.indexOf('=');
      var fk = eq >= 0 ? fp.slice(0, eq).trim() : fp.trim();
      var fv = eq >= 0 ? fp.slice(eq + 1).trim() : '';
      if (fk === 'noopener' || fk === 'noreferrer') {
        var fval = false;
        if (eq < 0 || fv === '' || fv === 'yes' || fv === 'true') {
          fval = true;
        } else if (fv === 'no' || fv === 'false' || fv === '0') {
          fval = false;
        } else {
          var fnum = parseInt(fv, 10);
          fval = !isNaN(fnum) && fnum !== 0;
        }
        if (fk === 'noreferrer') {
          noreferrer = fval;
          if (fval) noopener = true;
        } else {
          noopener = fval || noreferrer;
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
    var _openPayload = {
      popupId: pid,
      url: resolved,
      target: tgt,
      noopener: noopener,
      noreferrer: noreferrer,
      background: false,
      openerOrigin: openerOrigin,
      sessionSnapshot: sessionSnapshot
    };
    if (!noopener && typeof queueMicrotask === 'function') {
      var _initKeys = Object.create(null);
      try {
        var _kn = Object.getOwnPropertyNames(handle);
        for (var _ki = 0; _ki < _kn.length; _ki++) _initKeys[_kn[_ki]] = true;
      } catch (e) {}
      queueMicrotask(function() {
        if (handle.__ditingSkipCdpOpen) return;
        var expandos = [];
        try {
          var curKeys = Object.keys(handle);
          for (var ci = 0; ci < curKeys.length && expandos.length < 64; ci++) {
            var ek = curKeys[ci];
            if (_initKeys[ek] || ek.indexOf('__diting') === 0 || ek === 'performance' || ek === 'stop' || ek === 'Array' || ek === 'onload' || ek === 'eval' || ek === 'setTimeout' || ek === 'setInterval' || ek === 'clearTimeout' || ek === 'clearInterval' || ek === 'SharedWorker' || ek === 'Worker' || ek === 'BroadcastChannel' || ek === 'MessageChannel' || ek === 'top' || ek === 'self' || ek === 'window' || ek === 'parent' || ek === 'origin' || ek === 'document' || ek === 'close' || ek === 'addEventListener' || ek === 'removeEventListener' || ek === 'dispatchEvent') continue;
            var ev = handle[ek];
            if (typeof ev === 'function' || typeof ev === 'symbol') continue;
            try {
              var s = JSON.stringify(ev);
              if (typeof s === 'string' && s.length <= 65536) expandos.push([ek, s]);
            } catch (e) {}
          }
        } catch (e) {}
        if (expandos.length > 0) _openPayload.windowExpandos = expandos;
        _send('__diting_window_open', _openPayload);
      });
    } else {
      _send('__diting_window_open', _openPayload);
    }
  }
  return noopener ? null : handle;
};
globalThis.__diting_openFormPostPopup = function(url, target, postMethod, postBody, noopener, noreferrer) {
  var tgt = (target === undefined || target === null) ? '_blank' : String(target);
  var resolved = _resolve(url);
  var pid = 'popup_' + (++_seq);
  var curUrl = resolved;
  var _loc = {
    get href() { return curUrl; },
    set href(v) {
      var raw = String(v);
      if (/^\s*javascript:/i.test(raw.replace(/[\t\n\r]/g, '')) && typeof handle.__ditingJsNav === 'function') {
        handle.__ditingJsNav(raw);
        return;
      }
      curUrl = _resolve(v);
      if (handle.__ditingSkipCdpOpen && typeof handle.__ditingLocalNav === 'function') {
        handle.__ditingLocalNav(curUrl);
        return;
      }
      _send('__diting_popup_nav', { popupId: pid, url: curUrl });
    },
    assign: function(v) { _loc.href = v; },
    replace: function(v) { _loc.href = v; },
    toString: function() { return curUrl; }
  };
  var handle = {
    closed: false,
    opener: window,
    name: (tgt && tgt !== '_blank') ? tgt : '',
    get origin() { try { return new URL(curUrl).origin; } catch (e) { return ''; } },
    document: { readyState: 'complete' },
    get location() { return _loc; },
    set location(v) { _loc.href = v; },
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
    noreferrer: !!noreferrer,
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
  if (this !== undefined && this !== null && this !== globalThis && !(typeof Window === 'function' && this instanceof Window)) {
    throw new TypeError("Illegal invocation");
  }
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
            let noreferrer = params
                .get("noreferrer")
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
            let window_expandos: Vec<(String, String)> = params
                .get("windowExpandos")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(64)
                        .filter_map(|item| {
                            let pair = item.as_array()?;
                            let k = pair.first()?.as_str()?;
                            let v = pair.get(1)?.as_str()?;
                            if k.len() > 256 || v.len() > MAX_SESSION_SNAPSHOT_FIELD_BYTES {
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
            let initiator_url = (!noreferrer && !source_url.is_empty()).then_some(source_url);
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
                    window_expandos,
                    post_method,
                    post_body,
                    initiator_url,
                )
                .await;
            });
            true
        }
        "__diting_popup_expandos_seeded" => {
            let engine = hub.pages.get(target_id).map(|p| p.engine_session.clone());
            if let Some(engine) = engine {
                tokio::spawn(async move {
                    let _ = send_command(&engine, |reply| SessionCommand::Page {
                        op: crate::session::PageOp::RemoveInitScript {
                            identifier: "__diting_popup_expandos_seed".to_string(),
                        },
                        reply,
                    })
                    .await;
                });
            }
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
            let noreferrer = params
                .get("noreferrer")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let initiator_url = (!noreferrer && !source_url.is_empty()).then_some(source_url);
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
        "__diting_popup_adopt" => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let route = hub.pages.get(target_id).and_then(|p| {
                if !p.can_access_opener {
                    return None;
                }
                let opener_id = p.opener_id.as_ref()?.clone();
                let pid = p.popup_id.clone().filter(|s| !s.is_empty())?;
                let opener = hub.pages.get(&opener_id)?;
                let eff_url = if url.is_empty() { p.url.clone() } else { url };
                let opener_orig = super::security_origin(&opener.url);
                let popup_orig = super::security_origin(&eff_url);
                if opener_orig == "://" || opener_orig != popup_orig {
                    return None;
                }
                Some((opener.engine_session.clone(), pid, eff_url))
            });
            if let Some((opener_eng, pid, eff_url)) = route {
                tokio::spawn(async move {
                    let pid_lit = serde_json::to_string(&pid).unwrap_or_else(|_| "\"\"".into());
                    let url_lit = serde_json::to_string(&eff_url).unwrap_or_else(|_| "\"\"".into());
                    let js = format!(
                        "if (typeof globalThis.__diting_adoptSameOriginPopup === 'function') globalThis.__diting_adoptSameOriginPopup({pid_lit}, {url_lit});"
                    );
                    let _ = send_command(&opener_eng, |reply| SessionCommand::Eval {
                        script: js,
                        timeout_ms: Some(3000),
                        reply,
                    })
                    .await;
                    let _ = super::target::close_http_target(shared, &tid).await;
                });
            }
            true
        }
        "__diting_xhr_hint" => {
            if let (Some(url), Some(m)) = (
                params.get("url").and_then(Value::as_str),
                params.get("method").and_then(Value::as_str),
            ) && let Some(page) = hub.pages.get(target_id)
                && let Ok(mut q) = page.pending_xhr_hints.lock()
            {
                if q.len() >= 128 {
                    q.pop_front();
                }
                q.push_back((url.to_string(), m.to_ascii_uppercase()));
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
                    if o == "://" { String::new() } else { o }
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
