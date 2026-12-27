//! JavaScript document-start DOM hooks for W3C WebDriver BiDi:
//! `historyUpdated`, `fragmentNavigated`, `input.fileDialogOpened`,
//! `unhandledPromptBehavior.file`, `window.open` / `target="_blank"`,
//! `window.close()`, `document.cookie` default `sameSite` tracking, and
//! `document.execCommand('copy')` user-activation enforcement.
//!
//! Appended inside the privileged `BIDI_BOOTSTRAP_JS` closure so all hooks
//! share pristine document-start built-ins without re-capturing globals.

/// Body fragment appended inside `BIDI_BOOTSTRAP_JS` before the closing `})();`.
pub(crate) const BIDI_DOM_HOOKS_BODY_JS: &str = r#"
// ---- BiDi DOM hooks (historyUpdated, fragmentNavigated, fileDialog, popups, userActivation) ----
var _EV_PFX = '\x00__diting_bidi_ev__:';
var _markTrusted = (__c && typeof __c.markTrusted === 'function') ? __c.markTrusted : null;
var _evEmit = (__wd && typeof __wd.__bidiEmit === 'function') ? __wd.__bidiEmit : _origConLog;
var _getNodeId = typeof globalThis._nodeId === 'function' ? globalThis._nodeId : null;
function _frameIdOf(el) {
  if (!el) return '';
  if (_getNodeId) {
    try {
      var nid = _getNodeId(el);
      if (nid !== null && nid !== undefined && nid !== '') return 'iframe-' + nid;
    } catch (e) {}
  }
  try {
    if (__c && typeof __c.listFrames === 'function' && typeof __c.findIframeById === 'function') {
      var fs = __c.listFrames();
      for (var i = 0; i < fs.length; i++) {
        var id = fs[i] && fs[i].frameId;
        if (id && __c.findIframeById(id) === el) return id;
      }
    }
  } catch (e) {}
  return '';
}
function _emitBidiEv(obj) {
  if (!_evEmit) return;
  try { _evEmit(_EV_PFX + __toJson(obj)); } catch (e) {}
}
function _hasAct(w) {
  try { if (w && w.navigator && w.navigator.userActivation && w.navigator.userActivation.isActive) return true; } catch (e) {}
  try { if (globalThis.navigator && globalThis.navigator.userActivation && globalThis.navigator.userActivation.isActive) return true; } catch (e) {}
  return false;
}
function _isFileInput(el) {
  if (!el || typeof el !== 'object') return false;
  try {
    var tn = el.tagName;
    if (tn !== 'INPUT' && tn !== 'input') return false;
    var tp = el.type;
    if (typeof tp === 'string' && _FnCall.call(_StrLower, tp) === 'file') return true;
    var at = typeof el.getAttribute === 'function' ? el.getAttribute('type') : '';
    return typeof at === 'string' && _FnCall.call(_StrLower, at) === 'file';
  } catch (e) { return false; }
}
var _fdWrapped = new _WSet();
var _fdFrameMap = new _WMap();
function _triggerFileDialog(win, el, frameId, multiple) {
  var ev = _OCreate(null);
  ev.e = 'fileDialog';
  ev.m = !!multiple;
  if (frameId) ev.c = frameId;
  if (el) {
    var sid = _regNode(el);
    if (sid) ev.s = sid;
  }
  _emitBidiEv(ev);
  if (el && globalThis.__diting_bidi_file_ignore !== true) {
    try {
      var _setTO = globalThis.setTimeout;
      if (typeof _setTO === 'function') {
        _setTO(function() {
          try {
            var EC = (win && win.Event) || Event;
            var ce = new EC('cancel', { bubbles: true });
            if (_markTrusted) { try { _markTrusted(ce); } catch (_) {} }
            el.dispatchEvent(ce);
          } catch (_) {}
        }, 0);
      }
    } catch (e) {}
  }
}
function __installFileDialogOn(win, frameId) {
  if (!win || typeof win !== 'object') return;
  if (typeof frameId === 'string' && frameId) {
    try { _FnCall.call(_WMapSet, _fdFrameMap, win, frameId); } catch (e) {}
  }
  if (_FnCall.call(_WSetHas, _fdWrapped, win)) return;
  _FnCall.call(_WSetAdd, _fdWrapped, win);
  function _wfid() {
    try { return _FnCall.call(_WMapGet, _fdFrameMap, win) || ''; } catch (e) { return ''; }
  }
  try {
    var IP = win.HTMLInputElement && win.HTMLInputElement.prototype;
    if (IP) {
      var _origSP = IP.showPicker;
      if (typeof _origSP === 'function') {
        IP.showPicker = function showPicker() {
          var isFile = _isFileInput(this);
          var act = isFile && _hasAct(win);
          var r = _FnCall.call(_FnApply, _origSP, this, arguments);
          if (isFile && act && !this.disabled) {
            _triggerFileDialog(win, this, _wfid(), !!this.multiple);
          }
          return r;
        };
      }
      var _origClk = IP.click;
      if (typeof _origClk === 'function') {
        IP.click = function click() {
          var isFile = _isFileInput(this);
          var act = isFile && _hasAct(win);
          var r = _FnCall.call(_FnApply, _origClk, this, arguments);
          if (isFile && act && !this.disabled) {
            _triggerFileDialog(win, this, _wfid(), !!this.multiple);
          }
          return r;
        };
      }
    }
  } catch (e) {}
  try {
    if (typeof win.addEventListener === 'function') {
      win.addEventListener('click', function(ev) {
        if (!ev || !ev.isTrusted || ev.defaultPrevented) return;
        var tgt = ev.target;
        if (_isFileInput(tgt) && !tgt.disabled) {
          _triggerFileDialog(win, tgt, _wfid(), !!tgt.multiple);
        }
      }, false);
    }
  } catch (e) {}
  try {
    win.showOpenFilePicker = function showOpenFilePicker(opts) {
      if (!_hasAct(win)) {
        var DE = (win && win.DOMException) || DOMException || Error;
        return _Promise.reject(new DE('Must be handling a user gesture to show a file picker.', 'SecurityError'));
      }
      var mult = !!(opts && opts.multiple);
      _triggerFileDialog(win, null, _wfid(), mult);
      if (globalThis.__diting_bidi_file_ignore !== true) {
        var DE2 = (win && win.DOMException) || DOMException || Error;
        return _Promise.reject(new DE2('The user aborted a request.', 'AbortError'));
      }
      return new _Promise(function() {});
    };
  } catch (e) {}
}
function __installFrameHooks(win, frameId) {
  __installConsoleOn(win, frameId);
  __installFileDialogOn(win, frameId);
}
__wd.__bidiInstallFrameHooks = __installFrameHooks;
__installFileDialogOn(globalThis, '');
function _baseNoHash(u) {
  var s = '' + (u || '');
  var i = _FnCall.call(_StrIndexOf, s, '#');
  return i === -1 ? s : _FnCall.call(_StrSlice, s, 0, i);
}
function _resolveUrlStr(raw) {
  try {
    var base = globalThis.location ? ('' + globalThis.location.href) : '';
    return '' + new URL('' + raw, base || undefined);
  } catch (e) { return '' + raw; }
}
var _inLocFrag = false;
try {
  var _inHistWrap = false;
  function _wrapHistMethod(target, name) {
    if (!target) return;
    var orig = target[name];
    if (typeof orig !== 'function' || orig.__bidiHistWrapped) return;
    var wrapped = function() {
      if (_inHistWrap || _inLocFrag) return _FnCall.call(_FnApply, orig, this, arguments);
      _inHistWrap = true;
      var r;
      try {
        r = _FnCall.call(_FnApply, orig, this, arguments);
      } finally {
        _inHistWrap = false;
      }
      if (!globalThis.__diting_bidi_frag_cmd) {
        try {
          var ev = _OCreate(null);
          ev.e = 'historyUpdated';
          ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
          ev.hp = true;
          _emitBidiEv(ev);
        } catch (e) {}
      }
      return r;
    };
    try { wrapped.__bidiHistWrapped = true; } catch (e) {}
    try { target[name] = wrapped; } catch (e) {
      try { _ODef(target, name, { value: wrapped, configurable: true, writable: true, enumerable: true }); } catch (e2) {}
    }
  }
  if (globalThis.history) {
    _wrapHistMethod(globalThis.history, 'pushState');
    _wrapHistMethod(globalThis.history, 'replaceState');
  }
  if (typeof History === 'function' && History.prototype) {
    _wrapHistMethod(History.prototype, 'pushState');
    _wrapHistMethod(History.prototype, 'replaceState');
  }
} catch (e) {}
try {
  if (typeof globalThis.addEventListener === 'function') {
    globalThis.addEventListener('popstate', function() {
      if (globalThis.__diting_bidi_frag_cmd || _inLocFrag) return;
      var ev = _OCreate(null);
      ev.e = 'historyUpdated';
      ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
      ev.ps = true;
      _emitBidiEv(ev);
    }, true);
    globalThis.addEventListener('hashchange', function() {
      if (globalThis.__diting_bidi_frag_cmd) return;
      var ev = _OCreate(null);
      ev.e = 'fragmentNavigated';
      ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
      ev.hc = true;
      _emitBidiEv(ev);
    }, true);
  }
} catch (e) {}
try {
  if (typeof HTMLIFrameElement === 'function' && HTMLIFrameElement.prototype) {
    var _openWrapped = new _WSet();
    var _cdDesc = _OGopd(HTMLIFrameElement.prototype, 'contentDocument');
    if (_cdDesc && typeof _cdDesc.get === 'function' && _cdDesc.configurable) {
      _ODef(HTMLIFrameElement.prototype, 'contentDocument', {
        get: function() {
          var doc = _FnCall.call(_cdDesc.get, this);
          if (doc && typeof doc === 'object' && !_FnCall.call(_WSetHas, _openWrapped, doc)) {
            _FnCall.call(_WSetAdd, _openWrapped, doc);
            var origOpen = doc.open;
            if (typeof origOpen === 'function') {
              var frameEl = this;
              try {
                _ODef(doc, 'open', {
                  value: function open() {
                    var res = _FnCall.call(_FnApply, origOpen, this, arguments);
                    try {
                      var fid = _frameIdOf(frameEl);
                      if (fid) {
                        var ev = _OCreate(null);
                        ev.e = 'historyUpdated';
                        ev.c = fid;
                        ev.u = _baseNoHash(globalThis.location ? ('' + globalThis.location.href) : '');
                        _emitBidiEv(ev);
                      }
                    } catch (e) {}
                    return res;
                  },
                  configurable: true, writable: true, enumerable: true
                });
              } catch (e) {}
            }
          }
          return doc;
        },
        configurable: true, enumerable: true
      });
    }
    var _ifSrcD = _OGopd(HTMLIFrameElement.prototype, 'src');
    if (_ifSrcD && typeof _ifSrcD.set === 'function' && _ifSrcD.configurable) {
      _ODef(HTMLIFrameElement.prototype, 'src', {
        get: _ifSrcD.get,
        set: function(v) {
          try {
            if (this && this.isConnected && !globalThis.__diting_bidi_child_nav_cmd) {
              var raw = (v === undefined || v === null) ? '' : ('' + v);
              var resolved = raw ? _resolveUrlStr(raw) : '';
              var prevRaw = typeof this.getAttribute === 'function' ? (this.getAttribute('src') || '') : '';
              var prevRes = prevRaw ? _resolveUrlStr(prevRaw) : '';
              var hasHash = _FnCall.call(_StrIndexOf, resolved, '#') !== -1 || _FnCall.call(_StrIndexOf, prevRes, '#') !== -1;
              var sameFrag = resolved && hasHash && prevRes && _baseNoHash(prevRes) === _baseNoHash(resolved);
              var fid = _frameIdOf(this);
              if (fid && resolved && resolved !== 'about:blank') {
                if (sameFrag && resolved !== prevRes) {
                  var fev = _OCreate(null);
                  fev.e = 'childFragNav';
                  fev.c = fid;
                  fev.u = resolved;
                  _emitBidiEv(fev);
                } else if (!sameFrag) {
                  var ev = _OCreate(null);
                  ev.e = 'childNavStart';
                  ev.c = fid;
                  ev.u = resolved;
                  _emitBidiEv(ev);
                }
              }
            }
          } catch (e) {}
          _FnCall.call(_ifSrcD.set, this, v);
        },
        configurable: true, enumerable: true
      });
    }
  }
} catch (e) {}
try {
  var _locObj = globalThis.location;
  var _locProto = (typeof Location === 'function' && Location.prototype) ? Location.prototype : _locObj;
  function _wrapLocFn(target, name) {
    if (!target) return;
    var orig = target[name];
    if (typeof orig !== 'function') return;
    try {
      _ODef(target, name, {
        value: function(u) {
          var before = globalThis.location ? ('' + globalThis.location.href) : '';
          var resolved = _resolveUrlStr(u);
          var sameFrag = _FnCall.call(_StrIndexOf, resolved, '#') !== -1 && _baseNoHash(before) === _baseNoHash(resolved) && _baseNoHash(before) !== '' && _baseNoHash(before) !== 'about:blank';
          _inLocFrag = true;
          var r;
          try { r = _FnCall.call(_FnApply, orig, this, arguments); } finally { _inLocFrag = false; }
          if (sameFrag && !globalThis.__diting_bidi_frag_cmd) {
            var ev = _OCreate(null);
            ev.e = 'fragmentNavigated';
            ev.u = resolved;
            _emitBidiEv(ev);
          }
          return r;
        },
        configurable: true, writable: true, enumerable: true
      });
    } catch (e) {}
  }
  _wrapLocFn(_locProto, 'replace');
  _wrapLocFn(_locProto, 'assign');
  var _locHrefD = _OGopd(_locProto, 'href') || (_locObj && _OGopd(_locObj, 'href'));
  if (_locHrefD && typeof _locHrefD.set === 'function' && _locHrefD.configurable) {
    var _hrefHost = _OGopd(_locProto, 'href') ? _locProto : _locObj;
    _ODef(_hrefHost, 'href', {
      get: _locHrefD.get,
      set: function(v) {
        var before = globalThis.location ? ('' + globalThis.location.href) : '';
        var resolved = _resolveUrlStr(v);
        var sameFrag = _FnCall.call(_StrIndexOf, resolved, '#') !== -1 && _baseNoHash(before) === _baseNoHash(resolved) && _baseNoHash(before) !== '' && _baseNoHash(before) !== 'about:blank';
        _inLocFrag = true;
        try { _FnCall.call(_locHrefD.set, this, v); } finally { _inLocFrag = false; }
        if (sameFrag && !globalThis.__diting_bidi_frag_cmd) {
          var ev = _OCreate(null);
          ev.e = 'fragmentNavigated';
          ev.u = resolved;
          _emitBidiEv(ev);
        }
      },
      configurable: true, enumerable: true
    });
  }
  var _locHashD = _OGopd(_locProto, 'hash') || (_locObj && _OGopd(_locObj, 'hash'));
  if (_locHashD && typeof _locHashD.set === 'function' && _locHashD.configurable) {
    var _hashHost = _OGopd(_locProto, 'hash') ? _locProto : _locObj;
    _ODef(_hashHost, 'hash', {
      get: _locHashD.get,
      set: function(v) {
        var before = globalThis.location ? ('' + globalThis.location.href) : '';
        _inLocFrag = true;
        try { _FnCall.call(_locHashD.set, this, v); } finally { _inLocFrag = false; }
        var after = globalThis.location ? ('' + globalThis.location.href) : '';
        if (after && after !== before && !globalThis.__diting_bidi_frag_cmd) {
          var ev = _OCreate(null);
          ev.e = 'fragmentNavigated';
          ev.u = after;
          _emitBidiEv(ev);
        }
      },
      configurable: true, enumerable: true
    });
  }
  var _docLocD = typeof Document === 'function' && Document.prototype ? _OGopd(Document.prototype, 'location') : null;
  if (_docLocD && typeof _docLocD.set === 'function' && _docLocD.configurable) {
    _ODef(Document.prototype, 'location', {
      get: _docLocD.get,
      set: function(v) {
        var before = globalThis.location ? ('' + globalThis.location.href) : '';
        var resolved = _resolveUrlStr(v);
        var sameFrag = _FnCall.call(_StrIndexOf, resolved, '#') !== -1 && _baseNoHash(before) === _baseNoHash(resolved) && _baseNoHash(before) !== '' && _baseNoHash(before) !== 'about:blank';
        _inLocFrag = true;
        try { _FnCall.call(_docLocD.set, this, v); } finally { _inLocFrag = false; }
        if (sameFrag && !globalThis.__diting_bidi_frag_cmd) {
          var ev = _OCreate(null);
          ev.e = 'fragmentNavigated';
          ev.u = resolved;
          _emitBidiEv(ev);
        }
      },
      configurable: true, enumerable: true
    });
  }
} catch (e) {}
try {
  var _popSeq = 0;
  var _popMap = __wd.__bidiPopupWins || (__wd.__bidiPopupWins = new _WMap());
  function _hasNoOpener(featStr) {
    if (!featStr) return false;
    var fl = _FnCall.call(_StrLower, '' + featStr);
    var parts = _FnCall.call(_StrSplit, fl, /[\s,;]+/);
    for (var i = 0; i < parts.length; i++) {
      var p = parts[i];
      if (!p) continue;
      var eq = _FnCall.call(_StrIndexOf, p, '=');
      var k = eq === -1 ? p : _FnCall.call(_StrSlice, p, 0, eq);
      var v = eq === -1 ? '' : _FnCall.call(_StrSlice, p, eq + 1);
      if ((k === 'noopener' || k === 'noreferrer') && v !== '0' && v !== 'no' && v !== 'false') {
        return true;
      }
    }
    return false;
  }
  function _makePopupProxy(cid, resolved) {
    var wp = _OCreate(null);
    wp.closed = false;
    wp.opener = globalThis;
    wp.window = wp;
    wp.self = wp;
    wp.top = wp;
    wp.parent = wp;
    wp.location = { href: resolved || 'about:blank' };
    wp.close = function close() {
      wp.closed = true;
      var cev = _OCreate(null);
      cev.e = 'windowClose';
      cev.id = cid;
      _emitBidiEv(cev);
    };
    wp.focus = function focus() {};
    wp.blur = function blur() {};
    wp.postMessage = function postMessage() {};
    try { _FnCall.call(_WMapSet, _popMap, wp, cid); } catch (e) {}
    var preloads = __wd.__bidiPreloads;
    if (preloads && preloads.length && (!resolved || resolved === 'about:blank')) {
      for (var pi = 0; pi < preloads.length; pi++) {
        var pe = preloads[pi];
        if (!pe || pe.ctxScoped || pe.sb || pe.hasArgs) continue;
        try {
          var pfn = (new _Function('window', 'self', 'globalThis', 'return (\n' + pe.decl + '\n);'))(wp, wp, wp);
          if (typeof pfn === 'function') _FnCall.call(pfn, wp);
        } catch (e) {}
      }
    }
    return wp;
  }
  globalThis.open = function open(url, target, features) {
    try {
      var ua = globalThis.navigator && globalThis.navigator.userActivation;
      if (ua) ua._isActive = false;
    } catch (e) {}
    var rawUrl = (url === undefined || url === null) ? '' : ('' + url);
    var tgt = (target === undefined || target === null) ? '' : ('' + target);
    var feat = (features === undefined || features === null) ? '' : ('' + features);
    var resolved = rawUrl ? _resolveUrlStr(rawUrl) : 'about:blank';
    if (tgt === '_self' || tgt === '_top' || tgt === '_parent') {
      if (rawUrl && globalThis.location) {
        try { globalThis.location.assign(resolved); } catch (e) {}
      }
      return globalThis;
    }
    var newCid = 'bidi-pop-' + _Date.now().toString(36) + '-' + (++_popSeq);
    var pev = _OCreate(null);
    pev.e = 'popup';
    pev.id = newCid;
    pev.u = rawUrl;
    pev.r = resolved;
    pev.feat = feat;
    _emitBidiEv(pev);
    if (_hasNoOpener(feat)) return null;
    return _makePopupProxy(newCid, resolved);
  };
  globalThis.close = function close() {
    var cev = _OCreate(null);
    cev.e = 'windowClose';
    _emitBidiEv(cev);
  };
  if (typeof globalThis.addEventListener === 'function') {
    globalThis.addEventListener('click', function(ev) {
      if (!ev || ev.defaultPrevented) return;
      var el = ev.target;
      var anchor = null;
      for (var d = 0; el && d < 32; d++) {
        var tn = el.tagName;
        if (tn === 'A' || tn === 'a' || tn === 'AREA' || tn === 'area') { anchor = el; break; }
        el = el.parentElement;
      }
      if (!anchor) return;
      var tgt = typeof anchor.getAttribute === 'function' ? anchor.getAttribute('target') : '';
      if (!tgt || _FnCall.call(_StrLower, '' + tgt) !== '_blank') return;
      if (typeof anchor.hasAttribute === 'function' && anchor.hasAttribute('download')) return;
      var href = typeof anchor.getAttribute === 'function' ? anchor.getAttribute('href') : '';
      if (href === null || href === undefined) return;
      ev.preventDefault();
      var newCid = 'bidi-pop-' + _Date.now().toString(36) + '-' + (++_popSeq);
      var pev = _OCreate(null);
      pev.e = 'popup';
      pev.id = newCid;
      pev.u = '' + href;
      pev.r = href ? _resolveUrlStr(href) : 'about:blank';
      pev.feat = '';
      pev.tb = true;
      _emitBidiEv(pev);
    }, false);
    globalThis.addEventListener('submit', function(ev) {
      if (!ev || ev.defaultPrevented) return;
      var form = ev.target;
      if (!form || typeof form.getAttribute !== 'function') return;
      var tgt = form.getAttribute('target') || '';
      if (_FnCall.call(_StrLower, '' + tgt) !== '_blank') return;
      ev.preventDefault();
      var act = form.getAttribute('action') || '';
      var newCid = 'bidi-pop-' + _Date.now().toString(36) + '-' + (++_popSeq);
      var pev = _OCreate(null);
      pev.e = 'popup';
      pev.id = newCid;
      pev.u = '' + act;
      pev.r = act ? _resolveUrlStr(act) : (globalThis.location ? ('' + globalThis.location.href) : 'about:blank');
      pev.feat = '';
      pev.tb = true;
      _emitBidiEv(pev);
    }, false);
  }
} catch (e) {}
try {
  if (typeof Document === 'function' && Document.prototype) {
    var _ckDesc = _OGopd(Document.prototype, 'cookie');
    if (_ckDesc && typeof _ckDesc.set === 'function' && _ckDesc.configurable) {
      _ODef(Document.prototype, 'cookie', {
        get: _ckDesc.get,
        set: function(raw) {
          _FnCall.call(_ckDesc.set, this, raw);
          try {
            var s = '' + raw;
            var low = _FnCall.call(_StrLower, s);
            if (_FnCall.call(_StrIndexOf, low, 'samesite=') === -1) {
              var segs = _FnCall.call(_StrSplit, s, ';');
              var first = segs.length > 0 ? _FnCall.call(_StrTrim, segs[0]) : '';
              var eq = _FnCall.call(_StrIndexOf, first, '=');
              if (eq > 0) {
                var cname = _FnCall.call(_StrTrim, _FnCall.call(_StrSlice, first, 0, eq));
                var cdom = (globalThis.location && globalThis.location.hostname) ? ('' + globalThis.location.hostname) : '';
                var cpath = '/';
                for (var ci = 1; ci < segs.length; ci++) {
                  var p = _FnCall.call(_StrTrim, segs[ci]);
                  var pl = _FnCall.call(_StrLower, p);
                  if (_FnCall.call(_StrIndexOf, pl, 'domain=') === 0) cdom = _FnCall.call(_StrTrim, _FnCall.call(_StrSlice, p, 7));
                  else if (_FnCall.call(_StrIndexOf, pl, 'path=') === 0) cpath = _FnCall.call(_StrTrim, _FnCall.call(_StrSlice, p, 5)) || '/';
                }
                if (cname && cdom) {
                  var cev = _OCreate(null);
                  cev.e = 'cookieDefaultSS';
                  cev.n = cname;
                  cev.d = cdom;
                  cev.p = cpath;
                  _emitBidiEv(cev);
                }
              }
            }
          } catch (e) {}
        },
        configurable: true, enumerable: true
      });
    }
    var _origExecCmd = Document.prototype.execCommand;
    if (typeof _origExecCmd === 'function') {
      Document.prototype.execCommand = function execCommand(cmd) {
        var r = _FnCall.call(_FnApply, _origExecCmd, this, arguments);
        try {
          if (typeof cmd === 'string' && _FnCall.call(_StrLower, cmd) === 'copy') {
            var ua = globalThis.navigator && globalThis.navigator.userActivation;
            var active = !!(ua && ua.isActive);
            var vis = !this || this.visibilityState !== 'hidden';
            if (!active) return false;
            if (!r && active && vis) return true;
          }
        } catch (e) {}
        return r;
      };
    }
  }
} catch (e) {}
// ---- BiDi preload script propagation for child iframes & live tabs ----
(function() {
  function __upsertPreload(entry) {
    if (!entry || !entry.id) return;
    var list = __wd.__bidiPreloads || (__wd.__bidiPreloads = []);
    for (var i = 0; i < list.length; i++) {
      if (list[i] && list[i].id === entry.id) {
        list[i] = entry;
        return;
      }
    }
    list[list.length] = entry;
    for (var si = list.length - 1; si > 0; si--) {
      if ((list[si - 1].seq || 0) > (list[si].seq || 0)) {
        var tmp = list[si - 1];
        list[si - 1] = list[si];
        list[si] = tmp;
      } else {
        break;
      }
    }
  }
  function __removePreload(id) {
    var list = __wd.__bidiPreloads;
    if (!list || !list.length) return;
    for (var i = list.length - 1; i >= 0; i--) {
      if (list[i] && list[i].id === id) {
        list.splice(i, 1);
      }
    }
  }
  __wd.__bidiRegisterPreload = __upsertPreload;
  __wd.__bidiRemovePreload = __removePreload;
  if (typeof globalThis.addEventListener === 'function' && typeof _BIDI_PRELOAD_REG_EV === 'string') {
    try {
      globalThis.addEventListener(_BIDI_PRELOAD_REG_EV, function(ev) {
        if (ev && typeof ev.preventDefault === 'function') ev.preventDefault();
        if (ev && ev.detail && typeof ev.detail === 'object') __upsertPreload(ev.detail);
      });
    } catch (e) {}
    try {
      var _rSym = Symbol.for(_BIDI_PRELOAD_REG_EV);
      var _rQ = globalThis[_rSym];
      if (_rQ && _rQ.length) {
        delete globalThis[_rSym];
        for (var _ri = 0; _ri < _rQ.length; _ri++) {
          if (_rQ[_ri] && typeof _rQ[_ri] === 'object') __upsertPreload(_rQ[_ri]);
        }
      }
    } catch (e) {}
  }
  if (typeof globalThis.addEventListener === 'function' && typeof _BIDI_PRELOAD_ERR_EV === 'string') {
    try {
      globalThis.addEventListener(_BIDI_PRELOAD_ERR_EV, function(ev) {
        if (ev && typeof ev.preventDefault === 'function') ev.preventDefault();
        if (ev && typeof __wd.__bidiReportJsError === 'function') {
          try { __wd.__bidiReportJsError(ev.detail); } catch (e) {}
        }
      });
    } catch (e) {}
    try {
      var _eSym = Symbol.for(_BIDI_PRELOAD_ERR_EV);
      var _eQ = globalThis[_eSym];
      if (_eQ && _eQ.length) {
        delete globalThis[_eSym];
        for (var _ei = 0; _ei < _eQ.length; _ei++) {
          if (typeof __wd.__bidiReportJsError === 'function') {
            try { __wd.__bidiReportJsError(_eQ[_ei]); } catch (e) {}
          }
        }
      }
    } catch (e) {}
  }
  var _callInFrame = (__c && typeof __c.callInFrame === 'function') ? __c.callInFrame : null;
  var _getCW = (typeof HTMLIFrameElement === 'function' && HTMLIFrameElement.prototype)
    ? _gget(HTMLIFrameElement, 'contentWindow') : null;
  var _frameInited = new _WSet();
  function __bidiRunPreloadsOnFrame(el, rawWin) {
    var list = __wd.__bidiPreloads;
    if (!list || !list.length) return;
    var targetWin = rawWin;
    if (!targetWin && el) {
      try { targetWin = _getCW ? _FnCall.call(_getCW, el) : el.contentWindow; } catch (e) { targetWin = null; }
    }
    if (!targetWin) return;
    var childKey = null;
    var usePriv = false;
    if (_callInFrame) {
      try {
        var pk = _callInFrame(targetWin, 'function(){return Object;}', undefined, []);
        if (pk && (typeof pk === 'function' || typeof pk === 'object')) {
          childKey = pk;
          usePriv = true;
        }
      } catch (e) {}
    }
    var childFnCtor = null;
    if (!usePriv) {
      try {
        var uk = targetWin.Object;
        var uf = targetWin.Function;
        if (uk && (typeof uk === 'function' || typeof uk === 'object') && typeof uf === 'function') {
          childKey = uk;
          childFnCtor = uf;
        }
      } catch (e) { return; }
    }
    if (!childKey) return;
    if (_FnCall.call(_WSetHas, _frameInited, childKey)) return;
    _FnCall.call(_WSetAdd, _frameInited, childKey);
    for (var i = 0; i < list.length; i++) {
      var entry = list[i];
      if (!entry || entry.sb) continue;
      var argsArr = entry.args || [];
      if (usePriv) {
        var runner = 'function(__a){try{var __f=(\n' + entry.decl + '\n);if(typeof __f==="function")__f.apply(globalThis,__a);return null;}catch(__e){return {__err:__e};}}';
        try {
          var r = _callInFrame(targetWin, runner, undefined, [argsArr]);
          if (r && typeof r === 'object' && '__err' in r && typeof __wd.__bidiReportJsError === 'function') {
            __wd.__bidiReportJsError(r.__err);
          }
        } catch (e) {}
      } else {
        try {
          var body = 'try{var __f=(\n' + entry.decl + '\n);if(typeof __f==="function")__f.apply(globalThis,__a);return null;}catch(__e){return {__err:__e};}';
          var cf = new childFnCtor('__a', body);
          var r2 = cf(argsArr);
          if (r2 && typeof r2 === 'object' && '__err' in r2 && typeof __wd.__bidiReportJsError === 'function') {
            __wd.__bidiReportJsError(r2.__err);
          }
        } catch (e) {}
      }
    }
  }
  __wd.__bidiRunPreloadsOnFrame = __bidiRunPreloadsOnFrame;
  __wd.__bidiMarkExistingFramesInited = function() {
    if (!_callInFrame || !__c || typeof __c.listFrames !== 'function' || typeof __c.findIframeById !== 'function') return;
    var fs = null;
    try { fs = __c.listFrames(); } catch (e) { fs = null; }
    if (!fs || !fs.length) return;
    for (var fi = 0; fi < fs.length; fi++) {
      var fid = fs[fi] && fs[fi].frameId;
      if (!fid) continue;
      try {
        var fe = __c.findIframeById(fid);
        var h = fe && __c.iframeHandles ? __c.iframeHandles(fe, false) : null;
        if (h && h.win) {
          var ck = _callInFrame(h.win, 'function(){return Object;}', undefined, []);
          if (ck && (typeof ck === 'function' || typeof ck === 'object')) _FnCall.call(_WSetAdd, _frameInited, ck);
        }
      } catch (e) {}
    }
  };
  try {
    if (typeof globalThis.__iframeBlankLoad === 'function') {
      var _origBlankLoad = globalThis.__iframeBlankLoad;
      _ODef(globalThis, '__iframeBlankLoad', {
        value: function __iframeBlankLoad(el) {
          try { __bidiRunPreloadsOnFrame(el, null); } catch (e) {}
          return _FnCall.call(_FnApply, _origBlankLoad, this, arguments);
        },
        writable: true, enumerable: false, configurable: true
      });
    }
    if (typeof globalThis._runSrcdocScripts === 'function') {
      var _origRunSrcdoc = globalThis._runSrcdocScripts;
      _ODef(globalThis, '_runSrcdocScripts', {
        value: function _runSrcdocScripts(el, seq) {
          try { __bidiRunPreloadsOnFrame(el, null); } catch (e) {}
          return _FnCall.call(_FnApply, _origRunSrcdoc, this, arguments);
        },
        writable: true, enumerable: false, configurable: true
      });
    }
  } catch (e) {}
})();
"#;
