(function(){
if (globalThis.__diting_media_hooked) return;
globalThis.__diting_media_hooked = true;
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
})();
