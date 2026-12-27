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
function _emitBidiEv(obj) {
  if (!_origConLog) return;
  try { _origConLog(_EV_PFX + __toJson(obj)); } catch (e) {}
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
try {
  if (typeof History === 'function' && History.prototype) {
    var _origPush = History.prototype.pushState;
    if (typeof _origPush === 'function') {
      History.prototype.pushState = function pushState() {
        var r = _FnCall.call(_FnApply, _origPush, this, arguments);
        try {
          var ev = _OCreate(null);
          ev.e = 'historyUpdated';
          ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
          _emitBidiEv(ev);
        } catch (e) {}
        return r;
      };
    }
    var _origReplace = History.prototype.replaceState;
    if (typeof _origReplace === 'function') {
      History.prototype.replaceState = function replaceState() {
        var r = _FnCall.call(_FnApply, _origReplace, this, arguments);
        try {
          var ev = _OCreate(null);
          ev.e = 'historyUpdated';
          ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
          _emitBidiEv(ev);
        } catch (e) {}
        return r;
      };
    }
  }
} catch (e) {}
try {
  if (typeof globalThis.addEventListener === 'function') {
    globalThis.addEventListener('popstate', function() {
      var ev = _OCreate(null);
      ev.e = 'historyUpdated';
      ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
      _emitBidiEv(ev);
    }, true);
    globalThis.addEventListener('hashchange', function() {
      if (globalThis.__diting_bidi_frag_cmd) return;
      var ev = _OCreate(null);
      ev.e = 'fragmentNavigated';
      ev.u = globalThis.location ? ('' + globalThis.location.href) : '';
      _emitBidiEv(ev);
    }, true);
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
          var r = _FnCall.call(_FnApply, orig, this, arguments);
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
        _FnCall.call(_locHrefD.set, this, v);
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
  var _docLocD = typeof Document === 'function' && Document.prototype ? _OGopd(Document.prototype, 'location') : null;
  if (_docLocD && typeof _docLocD.set === 'function' && _docLocD.configurable) {
    _ODef(Document.prototype, 'location', {
      get: _docLocD.get,
      set: function(v) {
        var before = globalThis.location ? ('' + globalThis.location.href) : '';
        var resolved = _resolveUrlStr(v);
        var sameFrag = _FnCall.call(_StrIndexOf, resolved, '#') !== -1 && _baseNoHash(before) === _baseNoHash(resolved) && _baseNoHash(before) !== '' && _baseNoHash(before) !== 'about:blank';
        _FnCall.call(_docLocD.set, this, v);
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
"#;
