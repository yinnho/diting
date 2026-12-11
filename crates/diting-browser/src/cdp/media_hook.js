(function(){
if (globalThis.__diting_media_hooked) return;
globalThis.__diting_media_hooked = true;
try { delete globalThis.__ariaQuerySelector; delete globalThis.__ariaQuerySelectorAll; } catch (e) {}
var _emit = console.debug.bind(console);
var _pfx = "\u0000__diting_cdp_ev__:";
var _send = function(m, p) { _emit(_pfx + JSON.stringify({ method: m, params: p })); };

// 1. Web IDL-compliant MediaError
var _meSecret = Symbol('MediaError');
var _meMap = new WeakMap();
function MediaError(secret, code, message) {
  if (secret !== _meSecret) {
    throw new TypeError("Illegal constructor");
  }
  _meMap.set(this, { code: code, message: message });
}
Object.defineProperties(MediaError, {
  MEDIA_ERR_ABORTED: { value: 1, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_NETWORK: { value: 2, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_DECODE: { value: 3, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_SRC_NOT_SUPPORTED: { value: 4, enumerable: true, writable: false, configurable: false }
});
Object.defineProperties(MediaError.prototype, {
  MEDIA_ERR_ABORTED: { value: 1, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_NETWORK: { value: 2, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_DECODE: { value: 3, enumerable: true, writable: false, configurable: false },
  MEDIA_ERR_SRC_NOT_SUPPORTED: { value: 4, enumerable: true, writable: false, configurable: false },
  code: {
    get: function code() {
      var st = _meMap.get(this);
      if (!st) throw new TypeError("Illegal invocation");
      return st.code;
    },
    enumerable: true,
    configurable: true
  },
  message: {
    get: function message() {
      var st = _meMap.get(this);
      if (!st) throw new TypeError("Illegal invocation");
      return st.message;
    },
    enumerable: true,
    configurable: true
  }
});
try {
  Object.defineProperty(MediaError.prototype, Symbol.toStringTag, {
    value: 'MediaError', configurable: true
  });
} catch (e) {}
globalThis.MediaError = MediaError;

function _makeMediaError(code, msg) {
  return new MediaError(_meSecret, code, msg);
}

var _pendingMedia = Object.create(null);
var _mediaReqSeq = 0;

function _parseVtt(text) {
  var cues = [];
  if (!text) return cues;
  var blocks = String(text).replace(/\r\n/g, '\n').replace(/\r/g, '\n').split(/\n{2,}/);
  for (var i = 0; i < blocks.length; i++) {
    var lines = blocks[i].split('\n').map(function(l){ return l.trim(); }).filter(Boolean);
    if (!lines.length) continue;
    var tsIdx = -1;
    for (var j = 0; j < lines.length; j++) {
      if (lines[j].indexOf('-->') !== -1) { tsIdx = j; break; }
    }
    if (tsIdx === -1) continue;
    var cueText = lines.slice(tsIdx + 1).join('\n');
    if (cueText) cues.push({ text: cueText });
  }
  return cues;
}

globalThis.__diting_media_done = function(reqId, ok, text) {
  var entry = _pendingMedia[reqId];
  if (!entry) return;
  delete _pendingMedia[reqId];
  var el = entry.el;
  if (el.__ditingMediaGen !== entry.gen) return;
  if (entry.tag === 'track') {
    if (ok) {
      el.__ditingTrackReadyState = 2;
      if (el.__ditingTrackObj) {
        el.__ditingTrackObj._cues = _parseVtt(text);
      }
      el.dispatchEvent(new Event('load'));
    } else {
      el.__ditingTrackReadyState = 3;
      el.dispatchEvent(new Event('error'));
    }
  } else {
    if (ok) {
      el.__ditingMediaError = null;
      el.__ditingMediaNetworkState = 1;
      el.__ditingMediaReadyState = 4;
      el.dispatchEvent(new Event('loadedmetadata'));
    } else {
      el.__ditingMediaError = _makeMediaError(4, 'MEDIA_ELEMENT_ERROR: Failed to load resource');
      el.__ditingMediaNetworkState = 3;
      el.__ditingMediaReadyState = 0;
      el.dispatchEvent(new Event('error'));
    }
  }
};

function _startMediaLoad(el) {
  var raw = el.getAttribute && el.getAttribute('src');
  if (raw === null || raw === undefined || raw === '') {
    el.__ditingMediaNetworkState = 0;
    el.__ditingMediaReadyState = 0;
    return;
  }
  var s = String(raw);
  if (/^(?:blob:|data:)/i.test(s)) return;
  var gen = (el.__ditingMediaGen || 0) + 1;
  el.__ditingMediaGen = gen;
  var resolved = null;
  try {
    resolved = new URL(s, location.href).href;
  } catch (e) {
    el.__ditingMediaNetworkState = 3;
    el.__ditingMediaReadyState = 0;
    Promise.resolve().then(function() {
      if (el.__ditingMediaGen !== gen) return;
      el.__ditingMediaError = _makeMediaError(4, 'MEDIA_ELEMENT_ERROR: Format error');
      el.__ditingMediaNetworkState = 3;
      el.__ditingMediaReadyState = 0;
      el.dispatchEvent(new Event('error'));
    });
    return;
  }
  if (!/^https?:/i.test(resolved)) {
    Promise.resolve().then(function() {
      if (el.__ditingMediaGen !== gen) return;
      el.__ditingMediaError = _makeMediaError(4, 'MEDIA_ELEMENT_ERROR: Format error');
      el.__ditingMediaNetworkState = 3;
      el.__ditingMediaReadyState = 0;
      el.dispatchEvent(new Event('error'));
    });
    return;
  }
  el.__ditingMediaNetworkState = 2;
  el.__ditingMediaReadyState = 0;
  var reqId = 'm_' + (++_mediaReqSeq);
  var tag = (el.tagName || 'video').toLowerCase();
  _pendingMedia[reqId] = { el: el, tag: tag, gen: gen };
  _send('__diting_media_load', { id: reqId, tag: tag, url: resolved });
}

if (typeof HTMLMediaElement === 'function' && HTMLMediaElement.prototype) {
  var mp = HTMLMediaElement.prototype;
  var origSrcDesc = Object.getOwnPropertyDescriptor(mp, 'src');
  var origErrDesc = Object.getOwnPropertyDescriptor(mp, 'error');
  var origNetDesc = Object.getOwnPropertyDescriptor(mp, 'networkState');
  var origRdyDesc = Object.getOwnPropertyDescriptor(mp, 'readyState');
  var origLoad = mp.load;
  Object.defineProperty(mp, 'error', {
    get: function() {
      if ('__ditingMediaError' in this) return this.__ditingMediaError;
      return origErrDesc && origErrDesc.get ? origErrDesc.get.call(this) : null;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(mp, 'networkState', {
    get: function() {
      if (typeof this.__ditingMediaNetworkState === 'number') return this.__ditingMediaNetworkState;
      return origNetDesc && origNetDesc.get ? origNetDesc.get.call(this) : 0;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(mp, 'readyState', {
    get: function() {
      if (typeof this.__ditingMediaReadyState === 'number') return this.__ditingMediaReadyState;
      return origRdyDesc && origRdyDesc.get ? origRdyDesc.get.call(this) : 0;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(mp, 'src', {
    get: function() {
      return origSrcDesc && origSrcDesc.get ? origSrcDesc.get.call(this) : (this.getAttribute('src') || '');
    },
    set: function(v) {
      var s = String(v);
      this.setAttribute('src', s);
      if (/^(?:blob:|data:)/i.test(s)) {
        if (origSrcDesc && origSrcDesc.set) origSrcDesc.set.call(this, v);
        return;
      }
      this.__ditingMediaError = null;
      _startMediaLoad(this);
    },
    enumerable: true,
    configurable: true
  });
  mp.load = function load() {
    this.__ditingMediaError = null;
    this.__ditingMediaGen = (this.__ditingMediaGen || 0) + 1;
    var raw = this.getAttribute && this.getAttribute('src');
    if (raw && /^(?:blob:|data:)/i.test(raw) && typeof origLoad === 'function') {
      return origLoad.call(this);
    }
    _startMediaLoad(this);
  };
}

function _maybeStartTrackLoad(el) {
  var raw = el.getAttribute && el.getAttribute('src');
  if (!raw) return;
  var tr = el.__ditingTrackObj;
  var mode = tr ? tr._mode : 'disabled';
  if (mode !== 'hidden' && mode !== 'showing' && !el.hasAttribute('default')) return;
  var resolved;
  try {
    resolved = new URL(String(raw), location.href).href;
  } catch (e) {
    return;
  }
  if (!/^https?:/i.test(resolved)) return;
  if (el.__ditingTrackLoadedUrl === resolved) return;
  el.__ditingTrackLoadedUrl = resolved;
  var gen = (el.__ditingMediaGen || 0) + 1;
  el.__ditingMediaGen = gen;
  el.__ditingTrackReadyState = 1;
  var reqId = 'm_' + (++_mediaReqSeq);
  _pendingMedia[reqId] = { el: el, tag: 'track', gen: gen };
  _send('__diting_media_load', { id: reqId, tag: 'track', url: resolved });
}

if (typeof HTMLTrackElement === 'function' && HTMLTrackElement.prototype) {
  var tp = HTMLTrackElement.prototype;
  var origTrackSrc = Object.getOwnPropertyDescriptor(tp, 'src');
  Object.defineProperty(tp, 'readyState', {
    get: function() {
      return typeof this.__ditingTrackReadyState === 'number' ? this.__ditingTrackReadyState : 0;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(tp, 'track', {
    get: function() {
      var self = this;
      if (!self.__ditingTrackObj) {
        self.__ditingTrackObj = {
          _mode: self.hasAttribute('default') ? 'showing' : 'disabled',
          _cues: [],
          get mode() { return this._mode; },
          set mode(v) {
            this._mode = String(v);
            if (this._mode === 'hidden' || this._mode === 'showing') {
              _maybeStartTrackLoad(self);
            }
          },
          get cues() {
            if (this._mode === 'disabled') return null;
            return this._cues;
          },
          get kind() { return self.getAttribute('kind') || 'subtitles'; }
        };
      }
      return self.__ditingTrackObj;
    },
    enumerable: true,
    configurable: true
  });
  Object.defineProperty(tp, 'src', {
    get: function() {
      return origTrackSrc && origTrackSrc.get ? origTrackSrc.get.call(this) : (this.getAttribute('src') || '');
    },
    set: function(v) {
      this.setAttribute('src', String(v));
      this.__ditingTrackLoadedUrl = null;
      _maybeStartTrackLoad(this);
    },
    enumerable: true,
    configurable: true
  });
}

// 2. DedicatedWorker & SharedWorker CDP target bridge (WebIDL-preserving)
if (typeof Worker === 'function' && !globalThis.__diting_worker_hooked) {
  globalThis.__diting_worker_hooked = true;
  var _OrigWorker = Worker;
  var _OrigWorkerDesc = Object.getOwnPropertyDescriptor(globalThis, 'Worker');
  var _workerSeq = 0;
  var _workers = Object.create(null);
  var _WrappedWorker = ({
    Worker: function(scriptURL) {
      if (!new.target) {
        return _OrigWorker.apply(this, arguments);
      }
      var w = Reflect.construct(_OrigWorker, arguments, new.target);
      var wid = (w && w.__diting_wid) ? String(w.__diting_wid) : ('w_' + (++_workerSeq));
      var resolved = (w && typeof w._url === 'string' && w._url) ? w._url : '';
      var wname = (w && typeof w._name === 'string') ? w._name : '';
      _workers[wid] = w;
      if (w && !w.__diting_wid) {
        try {
          Object.defineProperty(w, '__diting_wid', {
            value: wid,
            writable: false,
            enumerable: false,
            configurable: true
          });
        } catch (e) {}
      }
      _send('__diting_worker_created', { wid: wid, url: resolved, name: wname, shared: false });
      return w;
    }
  }).Worker;
  Object.defineProperty(_WrappedWorker, 'prototype', {
    value: _OrigWorker.prototype,
    writable: false,
    enumerable: false,
    configurable: false
  });
  try { Object.setPrototypeOf(_WrappedWorker, Object.getPrototypeOf(_OrigWorker)); } catch (e) {}
  try {
    Object.defineProperty(_OrigWorker.prototype, 'constructor', {
      value: _WrappedWorker,
      writable: true,
      enumerable: false,
      configurable: true
    });
  } catch (e) {}
  var _origTerminate = _OrigWorker.prototype && _OrigWorker.prototype.terminate;
  if (typeof _origTerminate === 'function') {
    var _wrappedTerminate = ({
      terminate: function() {
        var wid = this && this.__diting_wid;
        var ret = _origTerminate.apply(this, arguments);
        if (wid && _workers[wid]) {
          delete _workers[wid];
          _send('__diting_worker_destroyed', { wid: wid });
        }
        return ret;
      }
    }).terminate;
    Object.defineProperty(_OrigWorker.prototype, 'terminate', {
      value: _wrappedTerminate,
      writable: true,
      enumerable: true,
      configurable: true
    });
  }
  Object.defineProperty(globalThis, 'Worker', {
    value: _WrappedWorker,
    writable: _OrigWorkerDesc ? !!_OrigWorkerDesc.writable : true,
    enumerable: _OrigWorkerDesc ? !!_OrigWorkerDesc.enumerable : false,
    configurable: _OrigWorkerDesc ? !!_OrigWorkerDesc.configurable : true
  });

  if (typeof SharedWorker === 'function' && !globalThis.__diting_shared_worker_hooked) {
    globalThis.__diting_shared_worker_hooked = true;
    var _OrigSharedWorker = SharedWorker;
    var _OrigSharedDesc = Object.getOwnPropertyDescriptor(globalThis, 'SharedWorker');
    var _WrappedSharedWorker = ({
      SharedWorker: function(scriptURL) {
        if (!new.target) {
          return _OrigSharedWorker.apply(this, arguments);
        }
        var w = Reflect.construct(_OrigSharedWorker, arguments, new.target);
        var wid = (w && w.__diting_wid) ? String(w.__diting_wid) : ('sw_' + (++_workerSeq));
        var resolved = (w && typeof w._url === 'string' && w._url) ? w._url : '';
        var wname = (w && typeof w._name === 'string') ? w._name : '';
        _workers[wid] = w;
        if (w && !w.__diting_wid) {
          try {
            Object.defineProperty(w, '__diting_wid', {
              value: wid,
              writable: false,
              enumerable: false,
              configurable: true
            });
          } catch (e) {}
        }
        _send('__diting_worker_created', { wid: wid, url: resolved, name: wname, shared: true });
        return w;
      }
    }).SharedWorker;
    Object.defineProperty(_WrappedSharedWorker, 'prototype', {
      value: _OrigSharedWorker.prototype,
      writable: false,
      enumerable: false,
      configurable: false
    });
    try { Object.setPrototypeOf(_WrappedSharedWorker, Object.getPrototypeOf(_OrigSharedWorker)); } catch (e) {}
    try {
      Object.defineProperty(_OrigSharedWorker.prototype, 'constructor', {
        value: _WrappedSharedWorker,
        writable: true,
        enumerable: false,
        configurable: true
      });
    } catch (e) {}
    Object.defineProperty(globalThis, 'SharedWorker', {
      value: _WrappedSharedWorker,
      writable: _OrigSharedDesc ? !!_OrigSharedDesc.writable : true,
      enumerable: _OrigSharedDesc ? !!_OrigSharedDesc.enumerable : false,
      configurable: _OrigSharedDesc ? !!_OrigSharedDesc.configurable : true
    });
  }

  globalThis.__diting_worker_eval = function(wid, expr, isCall, args, awaitPromise) {
    var w = _workers[wid];
    if (!w) return { ok: false, error: 'Worker terminated', logs: [] };
    var ws = w._workerSelf || (w._inst && w._inst.scope);
    if (!ws) {
      var u;
      try { u = new URL(w._url || '', location.href); } catch (e) { u = location; }
      ws = {
        name: w._name || '',
        location: {
          href: u.href,
          origin: u.origin,
          protocol: u.protocol,
          host: u.host,
          hostname: u.hostname,
          port: u.port,
          pathname: u.pathname,
          search: u.search,
          hash: u.hash
        }
      };
      ws.self = ws;
      ws.globalThis = ws;
      w._workerSelf = ws;
    }
    var logs = [];
    var wConsole = {
      log: function() { logs.push({ type: 'log', args: Array.prototype.slice.call(arguments) }); },
      info: function() { logs.push({ type: 'info', args: Array.prototype.slice.call(arguments) }); },
      warn: function() { logs.push({ type: 'warning', args: Array.prototype.slice.call(arguments) }); },
      error: function() { logs.push({ type: 'error', args: Array.prototype.slice.call(arguments) }); },
      debug: function() { logs.push({ type: 'debug', args: Array.prototype.slice.call(arguments) }); }
    };
    var pack = function(val) {
      if (val === undefined) return { ok: true, isUndefined: true, logs: logs };
      return { ok: true, isUndefined: false, value: val, logs: logs };
    };
    try {
      var body = isCall
        ? 'with (self) { return (function(console, document, window, self, globalThis) { return (' + expr + ').apply(self, __args); })(__wConsole, undefined, undefined, self, self); }'
        : 'with (self) { return (function(console, document, window, self, globalThis) { return (' + expr + '); })(__wConsole, undefined, undefined, self, self); }';
      var runner = new Function('self', '__wConsole', 'name', 'location', '__args', body);
      var res = runner(ws, wConsole, ws.name !== undefined ? ws.name : (w._name || ''), ws.location, args || []);
      if (awaitPromise && res && typeof res.then === 'function') {
        return res.then(pack, function(err) {
          return { ok: false, error: err && err.message ? String(err.message) : String(err), logs: logs };
        });
      }
      return pack(res);
    } catch (err) {
      return { ok: false, error: err && err.message ? String(err.message) : String(err), logs: logs };
    }
  };
}

// 3. Console typed argument bridge so object/array arguments round-trip via jsonValue()
if (typeof console === 'object' && console && !globalThis.__diting_console_wrapped) {
  globalThis.__diting_console_wrapped = true;
  var _cMethods = ['log', 'info', 'warn', 'error', 'debug'];
  var _toRemoteArg = function(a) {
    if (a === undefined) return { type: 'undefined' };
    if (a === null) return { type: 'object', subtype: 'null', value: null };
    var t = typeof a;
    if (t === 'string' || t === 'boolean') return { type: t, value: a };
    if (t === 'number') {
      if (!isFinite(a) || Object.is(a, -0)) {
        var us = Object.is(a, -0) ? '-0' : String(a);
        return { type: 'number', unserializableValue: us, description: us };
      }
      return { type: 'number', value: a, description: String(a) };
    }
    if (t === 'object') {
      if (typeof a.nodeType === 'number') {
        return {
          type: 'object',
          subtype: 'node',
          description: a.tagName ? a.tagName.toLowerCase() : (a.nodeName || 'Node')
        };
      }
      var isArr = Array.isArray(a);
      var out = {
        type: 'object',
        className: isArr ? 'Array' : 'Object',
        description: isArr ? ('Array(' + a.length + ')') : 'Object'
      };
      if (isArr) out.subtype = 'array';
      try {
        var jsonText = JSON.stringify(a);
        if (jsonText !== undefined) out.value = JSON.parse(jsonText);
      } catch (e) {}
      return out;
    }
    return { type: t, description: String(a) };
  };
  for (var _ci = 0; _ci < _cMethods.length; _ci++) {
    (function(m) {
      var orig = console[m];
      if (typeof orig !== 'function') return;
      console[m] = function() {
        var isInternal = arguments.length === 1 && typeof arguments[0] === 'string' && arguments[0].charCodeAt(0) === 0;
        if (!isInternal && arguments.length > 0 && globalThis.__diting_cdp_cargs) {
          var arr = [];
          for (var j = 0; j < arguments.length; j++) arr.push(_toRemoteArg(arguments[j]));
          try {
            if (globalThis._OPS && typeof globalThis._OPS.op_console_msg === 'function') {
              globalThis._OPS.op_console_msg('debug', '\x00__diting_cargs__:' + JSON.stringify(arr));
            }
          } catch (e) {}
          var prev = globalThis.__diting_cdp_cargs;
          globalThis.__diting_cdp_cargs = false;
          try { return orig.apply(this, arguments); } finally { globalThis.__diting_cdp_cargs = prev; }
        }
        return orig.apply(this, arguments);
      };
    })(_cMethods[_ci]);
  }
}
})();
