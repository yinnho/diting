(function () { // @@SCOPE
// Iframe document/window realm shims.
// Split out of bootstrap.js wholesale (god-file ratchet, pure move): top level only
// declares bindings; every bootstrap helper it names is touched at call time.

class _IframeDocument {
  constructor(html, url, iframeEl) {
    this._url = url;
    this._iframeEl = iframeEl;
    // Own data facts via __def: the class chains to Document.prototype (B2c),
    // whose get-only accessors (nodeType/nodeName/...) would turn a plain
    // assignment into a TypeError. defineProperty lands the own prop the
    // accessors were shadowing anyway.
    __def(this, 'nodeType', 9);
    __def(this, 'nodeName', '#document');
    __def(this, 'readyState', 'complete');
    __def(this, 'characterSet', 'UTF-8');
    __def(this, 'contentType', 'text/html');
    __def(this, 'visibilityState', 'visible');
    __def(this, 'hidden', false);

    this._root = document.createElement('html');
    this._head = document.createElement('head');
    this._body = document.createElement('body');
    this._root.appendChild(this._head);
    this._root.appendChild(this._body);
    // Orphan-subtree marker (obscura #976): these nodes live outside the
    // main document, so `instanceof _IframeDocument` checks from the JS side
    // need a reachable pointer — Element.ownerDocument answers the MAIN
    // document for every element, so gBCR walks up parentNode looking for
    // this stamp instead.
    this._root._isIframeDocRoot = true;
    this._root._ownerDoc = this;
    globalThis.__diting_iframeDocCount = (globalThis.__diting_iframeDocCount || 0) + 1;
    // Keep <head> content as real nodes (not just strip it for the body
    // extract): srcdoc documents run their head scripts (see
    // _runSrcdocScripts), and title/meta land in the tree where
    // querySelector finds them. innerHTML never executes scripts, so this
    // only changes DOM shape — execution stays opt-in per load path.
    var headMatch = html.match(/<head[^>]*>([\s\S]*?)<\/head>/i);
    if (headMatch && headMatch[1].trim()) {
      this._head.innerHTML = headMatch[1];
    }
    var bodyContent = html
      .replace(/^<!DOCTYPE[^>]*>/i, '')
      .replace(/<\/?html[^>]*>/gi, '')
      .replace(/<head[^>]*>[\s\S]*?<\/head>/gi, '')
      .replace(/<\/?body[^>]*>/gi, '')
      .replace(/^\s+/, ''); // trim leading whitespace (before <body> content)
    if (bodyContent) {
      this._body.innerHTML = bodyContent;
    }

    this._title = '';
    if (this._head) {
      const titleEl = this._head.querySelector('title');
      if (titleEl) this._title = titleEl.textContent;
    }
    __hideOwn(this);
  }

  get documentElement() { return this._root; }
  // Own, spec-true: a Document has no parent. Without this the chain (B2c)
  // would resolve parentNode to Node.prototype's native-backed getter, which
  // throws Illegal invocation on a fake doc (no _nid) — the event path walk
  // and every parentNode-walking helper would die on the frame document.
  get parentNode() { return null; }
  get head() { return this._head; }
  get body() { return this._body; }
  get title() { return this._title; }
  set title(v) { this._title = v; }
  get URL() { return this._url; }
  get documentURI() { return this._url; }
  get location() { return this._iframeEl?.contentWindow?.location; }
  get defaultView() { return this._iframeEl?.contentWindow; }
  get ownerDocument() { return null; }
  get compatMode() { return 'CSS1Compat'; }
  get activeElement() { return this._body; }

  getElementById(id) {
    return this._root.querySelector('#' + id);
  }
  querySelector(sel) {
    // Scoped queries can never return the scope element itself, so the
    // delegated `_root.querySelector(':root')` misses the document element.
    if (typeof sel === 'string' && sel.trim() === ':root') return this._root;
    return this._root.querySelector(sel);
  }
  querySelectorAll(sel) {
    if (typeof sel === 'string' && sel.trim() === ':root') return _nodeList([this._root]);
    return this._root.querySelectorAll(sel);
  }
  // Hit testing inside the frame: real input pipelines descend into child
  // frames, so the CDP input path calls these through __diting_hitTarget.
  // The shared Document walk works unchanged here — querySelectorAll, body,
  // documentElement all delegate, and gBCR on frame elements already answers
  // in the iframe's own viewport (obscura #976 sub-run).
  elementFromPoint(x, y) {
    return Document.prototype.elementFromPoint.call(this, x, y);
  }
  elementsFromPoint(x, y) {
    return Document.prototype.elementsFromPoint.call(this, x, y);
  }
  getElementsByTagName(tag) {
    return this._root.querySelectorAll(tag);
  }
  getElementsByClassName(cls) {
    return _getElementsByClassName(this._root, cls);
  }
  createElement(tag) { return document.createElement(tag); }
  createElementNS(ns, tag) { return document.createElementNS(ns, tag); }
  createTextNode(text) { return document.createTextNode(text); }
  createComment(text) { return document.createComment(text); }
  createDocumentFragment() { return document.createDocumentFragment(); }
  createEvent(type) { return document.createEvent(type); }
  createRange() { return new Range(); }
  hasFocus() { return false; }

  // Same-origin/srcdoc/blank frames share the parent's cookie jar — the
  // frame inherits the parent origin, and Chrome pins `d.cookie = x` from
  // a srcdoc frame landing in the parent's read-back. The ops resolve
  // against the session URL, which for these frames IS the inherited
  // origin; cross-origin frames never reach here (contentDocument reads
  // null for them). About:blank parents gate-throw like Chrome (#274).
  get cookie() { __cookieGate(false); return _OPS.op_get_cookies(); }
  set cookie(v) { __cookieGate(true); if (!v) return; _OPS.op_set_cookie(v); }
  get implementation() { return document.implementation; }
  get styleSheets() { return []; }

  // (M3 B2c) The dispatch trio is GONE: listeners and dispatches on a frame
  // document resolve through the prototype chain (linked below the class) to
  // the NATIVE EventTarget core — same store, same algorithm, same Chrome
  // order (handler vs listeners, capture/bubble) as every other face. The
  // shim-store trio here (upstream #478 fix) predates the core.

  write(html) {
    if (this._body) this._body.innerHTML += html;
  }
  writeln(html) { this.write(html + '\n'); }
  open() { if (this._body) this._body.innerHTML = ''; }
  close() {}
}

const __frameOnHandlers = new WeakMap();
function _makeFrameLocation(win, iframeEl, initialUrl) {
  const resolveRel = (raw) => {
    const base = (win._url && win._url.includes('://')) ? win._url : _docBase();
    try { return new URL(String(raw), base).href; } catch (e) { return String(raw); }
  };
  const navigateTo = (raw) => {
    const next = resolveRel(raw);
    if (iframeEl && typeof globalThis.__diting_loadIframeSrc === 'function') {
      try { iframeEl.setAttribute('src', next); } catch (e) {}
      globalThis.__diting_loadIframeSrc(iframeEl, next, true);
    } else {
      win._url = next;
    }
  };
  const parse = () => {
    const u = win._url || 'about:blank';
    if (u === 'about:srcdoc') {
      const pOrigin = (function() { try { return new URL(_domParse("document_url") || "about:blank").origin; } catch (e) { return ''; } })();
      return { href: 'about:srcdoc', origin: pOrigin, protocol: 'about:', host: '', hostname: '', port: '', pathname: 'srcdoc', search: '', hash: '' };
    }
    try {
      const p = new URL(u);
      return { href: p.href, origin: p.origin, protocol: p.protocol, host: p.host, hostname: p.hostname, port: p.port, pathname: p.pathname, search: p.search, hash: p.hash };
    } catch (e) {
      return { href: u, origin: '', protocol: '', host: '', hostname: '', port: '', pathname: '/', search: '', hash: '' };
    }
  };
  return {
    get href() { return parse().href; },
    set href(v) { navigateTo(v); },
    get origin() { return parse().origin; },
    get protocol() { return parse().protocol; },
    get host() { return parse().host; },
    get hostname() { return parse().hostname; },
    get port() { return parse().port; },
    get pathname() { return parse().pathname; },
    get search() { return parse().search; },
    get hash() { return parse().hash; },
    toString() { return parse().href; },
    assign(v) { navigateTo(v); },
    replace(v) { navigateTo(v); },
    reload() { navigateTo(parse().href); },
  };
}
function _makeFrameHistory(win) {
  const stack = [{ state: null, url: win._url || 'about:blank' }];
  let idx = 0;
  let sr = 'auto';
  const resolveUrl = (url) => {
    const cur = win._url || 'about:blank';
    if (url === null || url === undefined) return cur;
    const raw = String(url);
    if ((cur.startsWith('about:') || !cur.includes('://')) && raw.startsWith('#')) {
      return cur.split('#')[0] + raw;
    }
    let curOrigin = 'null';
    try { curOrigin = new URL(cur).origin; } catch (e) {}
    let resolved;
    try { resolved = new URL(raw, cur); } catch (e) {
      throw new DOMException(
        "A history state object with URL '" + raw + "' cannot be created in a document with origin '" + curOrigin + "'",
        'SecurityError'
      );
    }
    if (resolved.origin !== curOrigin) {
      throw new DOMException(
        "A history state object with URL '" + resolved.href + "' cannot be created in a document with origin '" + curOrigin + "'",
        'SecurityError'
      );
    }
    return resolved.href;
  };
  const h = Object.create(globalThis.History ? globalThis.History.prototype : Object.prototype);
  Object.defineProperties(h, {
    length: { get() { return stack.length; }, enumerable: true, configurable: true },
    state: { get() { return stack[idx] ? stack[idx].state : null; }, enumerable: true, configurable: true },
    scrollRestoration: {
      get() { return sr; },
      set(v) { if (v === 'auto' || v === 'manual') sr = v; },
      enumerable: true, configurable: true,
    },
    pushState: {
      value(state, _title, url) {
        const nextUrl = resolveUrl(url);
        stack.length = idx + 1;
        stack.push({ state: state === undefined ? null : state, url: nextUrl });
        idx = stack.length - 1;
        win._url = nextUrl;
        if (win.document) win.document._url = nextUrl;
      },
      writable: true, enumerable: true, configurable: true,
    },
    replaceState: {
      value(state, _title, url) {
        const nextUrl = resolveUrl(url);
        stack[idx] = { state: state === undefined ? null : state, url: nextUrl };
        win._url = nextUrl;
        if (win.document) win.document._url = nextUrl;
      },
      writable: true, enumerable: true, configurable: true,
    },
    back: { value() { h.go(-1); }, writable: true, enumerable: true, configurable: true },
    forward: { value() { h.go(1); }, writable: true, enumerable: true, configurable: true },
    go: {
      value(delta) {
        const target = idx + (delta | 0);
        if (target < 0 || target >= stack.length || target === idx) return;
        idx = target;
        win._url = stack[idx].url;
        if (win.document) win.document._url = win._url;
      },
      writable: true, enumerable: true, configurable: true,
    },
  });
  return h;
}
const _XO_WIN_ALLOWED = new Set([
  'postMessage', 'closed', 'frames', 'length', 'location',
  'opener', 'parent', 'self', 'top', 'window', 'blur', 'close', 'focus', 'then',
]);
function _isSameOriginFrame(el) {
  if (!el) return true;
  if (el.hasAttribute && el.hasAttribute('srcdoc')) return true;
  const frameUrl = (el._iframeDoc && el._iframeDoc._url) || el.src || '';
  if (!frameUrl || frameUrl === 'about:blank' || frameUrl === 'about:srcdoc' || !frameUrl.includes('://')) return true;
  try {
    const pageOrigin = new URL(_domParse('document_url') || 'about:blank').origin;
    const frameOrigin = new URL(frameUrl).origin;
    return pageOrigin === frameOrigin;
  } catch (e) {
    return true;
  }
}
function _xoSecErr() {
  let pageOrigin = 'null';
  try { pageOrigin = new URL(_domParse('document_url') || 'about:blank').origin; } catch (e) {}
  return new DOMException(
    'Blocked a frame with origin "' + pageOrigin + '" from accessing a cross-origin frame.',
    'SecurityError'
  );
}
function _frameWindowFace(el) {
  if (!el || !el._iframeWin) return null;
  if (_isSameOriginFrame(el)) return el._iframeWin;
  if (el._iframeXWin) return el._iframeXWin;
  const target = el._iframeWin;
  const xoLoc = new Proxy({}, {
    get(_t, prop) {
      if (prop === 'replace') return (v) => { target.location.replace(v); };
      if (prop === 'then') return undefined;
      throw _xoSecErr();
    },
    set(_t, prop, val) {
      if (prop === 'href') { target.location.href = val; return true; }
      throw _xoSecErr();
    },
  });
  const proxy = new Proxy(target, {
    get(t, prop) {
      if (prop === 'then') return undefined;
      if (prop === 'location') return xoLoc;
      if (prop === 'window' || prop === 'self' || prop === 'frames') return proxy;
      if (typeof prop === 'string' && (/^\d+$/.test(prop) || _XO_WIN_ALLOWED.has(prop))) {
        const v = t[prop];
        return typeof v === 'function' ? v.bind(t) : v;
      }
      throw _xoSecErr();
    },
    set(t, prop, val) {
      if (prop === 'location') { t.location.href = val; return true; }
      throw _xoSecErr();
    },
    has(_t, prop) {
      if (typeof prop === 'string' && (/^\d+$/.test(prop) || _XO_WIN_ALLOWED.has(prop))) return true;
      return false;
    },
    ownKeys() { return []; },
    getOwnPropertyDescriptor(_t, prop) {
      if (typeof prop === 'string' && _XO_WIN_ALLOWED.has(prop)) {
        return { configurable: true, enumerable: false, writable: false, value: undefined };
      }
      throw _xoSecErr();
    },
  });
  __def(el, '_iframeXWin', proxy);
  return proxy;
}
Object.defineProperty(globalThis, '__diting_frameWindowFace', {
  value: _frameWindowFace, writable: true, enumerable: false, configurable: true,
});
(globalThis.__diting_hide_list || (globalThis.__diting_hide_list = [])).push('__diting_frameWindowFace');

class _IframeWindow {
  constructor(doc, url, iframeEl) {
    const ownerEl = iframeEl || (doc && doc._iframeEl) || null;
    this.document = doc;
    this._url = url;
    this.self = this;
    this.top = globalThis;
    this.parent = (ownerEl && ownerEl._parentWin) || globalThis;
    this.window = this;
    this.frames = this;
    this.frameElement = ownerEl;
    this.length = 0;
    this.name = (ownerEl && ownerEl.getAttribute && ownerEl.getAttribute('name')) || '';
    this.closed = false;
    this.navigator = globalThis.navigator;
    this.screen = globalThis.screen;
    // The frame's viewport IS the iframe element's laid-out box on the host
    // page (Chrome semantics; the CSS 300x150 replaced-box default stands
    // until host layout has measured it). Lazy getters: instances are
    // created per iframe at runtime, and the host box can change.
    const _vpSize = (axis) => {
      const ivp = _ditingIframeViewport(doc.documentElement);
      return axis === "w" ? ivp.w : ivp.h;
    };
    Object.defineProperty(this, 'innerWidth', { get: () => _vpSize("w"), configurable: true });
    Object.defineProperty(this, 'innerHeight', { get: () => _vpSize("h"), configurable: true });
    Object.defineProperty(this, 'outerWidth', { get: () => _vpSize("w"), configurable: true });
    Object.defineProperty(this, 'outerHeight', { get: () => _vpSize("h"), configurable: true });
    this.devicePixelRatio = globalThis.devicePixelRatio;
    this.localStorage = globalThis.localStorage;
    this.sessionStorage = globalThis.sessionStorage;
    this.performance = globalThis.performance;
    this.crypto = globalThis.crypto;
    this.console = globalThis.console;
    this.chrome = globalThis.chrome;
    this.location = _makeFrameLocation(this, ownerEl, url);
    this.history = _makeFrameHistory(this);
    // Scoped eval on the frame window: indirect calls like `globalThis.eval(s)`
    // (used by Playwright's UtilityScript inside child-frame contexts) must
    // resolve `document`/`window`/`location` against THIS frame, not the top
    // realm.
    this.eval = (code) => {
      if (typeof code !== 'string') return code;
      const w = this, d = this.document, f = this.frameElement;
      return (function(window, document, self, location, frames, parent, top, frameElement, globalThis) {
        return eval(code);
      }).call(w, w, d, w, w.location, w, w.parent || globalThis, globalThis, f, w);
    };
    // fp-diff-1014 #3: a real about:blank iframe window carries the FULL
    // global set (~1235 own keys); ours exposed ~25, so one
    // getOwnPropertyNames(contentWindow) told any jsvmp this is not a real
    // browsing context. Copy the main realm's standard globals (snapshot
    // precomputed once at bootstrap end). The `in` guard covers the whole
    // prototype chain: anything _IframeWindow.prototype already implements
    // (postMessage gates on the IFRAME's origin — copying main's would gate
    // on the caller's) keeps its per-window behavior, just stays off the
    // own-key census. Identity-bearing state assigned above is covered by
    // the same guard plus the explicit skip set in the snapshot.
    const __fg = globalThis.__diting_frame_globals;
    if (__fg) {
      for (let i = 0; i < __fg.length; i++) {
        const e = __fg[i];
        if (!(e[0] in this)) {
          Object.defineProperty(this, e[0], e[1]);
        }
      }
    }
    // Chrome's iframe window owns these as own enumerable properties; the
    // `in` guard above skips them because the prototype chain already has
    // them. Anti-bot window-vs-clean-iframe diffs (xhs b1 field x82) list
    // every name that is own on the main window but not on a fresh frame.
    // Functions are shared; accessors get frame-local getters so the frame
    // never reads the main window's scroll state.
    const __ownForced = ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval',
      'requestAnimationFrame', 'isSecureContext', 'scrollX', 'scrollY', 'pageXOffset',
      'pageYOffset', 'matchMedia', 'getComputedStyle', 'getSelection', 'focus', 'blur'];
    for (let i = 0; i < __ownForced.length; i++) {
      const k = __ownForced[i];
      if (Object.prototype.hasOwnProperty.call(this, k)) continue;
      const d = Object.getOwnPropertyDescriptor(globalThis, k);
      if (!d) continue;
      try {
        if ('value' in d) {
          Object.defineProperty(this, k, d);
        } else {
          const secure = k === 'isSecureContext';
          const g = Object.getOwnPropertyDescriptor({ get [k]() {
            return secure ? d.get.call(globalThis) : 0;
          } }, k).get;
          _markNative(g);
          Object.defineProperty(this, k, { get: g, set: d.set, enumerable: d.enumerable, configurable: d.configurable });
        }
      } catch (e) {}
    }
    // Census parity: every other built-in name the main window owns at
    // bootstrap end (close, postMessage, on* handlers, ...) becomes an own
    // property carrying the inherited descriptor. Read the bootstrap-time
    // snapshot (`__diting_frame_own_names`) rather than live
    // `Object.getOwnPropertyNames(globalThis)` so author globals installed by
    // parent-page scripts (e.g. `webpackChunk`, `Vue`, `React`) NEVER leak
    // into an iframe's window and hijack same-origin iframe bundles into the
    // parent document.
    {
      const __mainNames = globalThis.__diting_frame_own_names || Object.getOwnPropertyNames(globalThis);
      for (let i = 0; i < __mainNames.length; i++) {
        const k = __mainNames[i];
        if (k === 'constructor' || k.startsWith('_') || k.includes('diting') || k.includes('Diting')) continue;
        if (Object.prototype.hasOwnProperty.call(this, k)) continue;
        let o = Object.getPrototypeOf(this), d = null;
        while (o && !d) { d = Object.getOwnPropertyDescriptor(o, k); o = Object.getPrototypeOf(o); }
        if (!d) {
          // Not inherited either: the main window owns it directly. Event
          // handler attributes get a frame-local accessor pair (handler kept
          // per window, native-shaped names); anything else shares the main
          // descriptor.
          const md = Object.getOwnPropertyDescriptor(globalThis, k);
          if (!md) continue;
          if (k.startsWith('on') && !('value' in md)) {
            const gs = Object.getOwnPropertyDescriptor({ get [k]() {
              const m = __frameOnHandlers.get(this); return m && m[k] !== undefined ? m[k] : null;
            } }, k).get;
            const ss = Object.getOwnPropertyDescriptor({ set [k](v) {
              let m = __frameOnHandlers.get(this); if (!m) { m = {}; __frameOnHandlers.set(this, m); }
              m[k] = (typeof v === 'function' || (v !== null && typeof v === 'object')) ? v : null;
            } }, k).set;
            _markNative(gs); _markNative(ss);
            d = { get: gs, set: ss, enumerable: md.enumerable, configurable: md.configurable };
          } else {
            d = md;
          }
        }
        try { Object.defineProperty(this, k, d); } catch (e) {}
      }
    }
    __hideOwn(this);
  }

  postMessage(data, targetOrigin) {
    // HTML spec: delivery happens only when targetOrigin is undefined/'*',
    // '/' (same-origin as the calling document), or matches THIS target
    // window's origin. Upstream obscura discarded the argument entirely
    // (#704): a caller restricting delivery to a trusted origin still had
    // the message delivered to whatever frame happened to be there — a
    // cross-origin data leak. Mismatches drop silently, like browsers.
    let t = targetOrigin;
    if (t === undefined || t === null) t = '*';
    if (typeof t !== 'string' || t === '') return;
    if (t !== '*') {
      const selfOrigin = this.location.origin || '';
      if (t === '/') {
        const pageOrigin = (function() { try { return new URL(_domParse("document_url") || "about:blank").origin; } catch(e) { return ''; } })();
        if (pageOrigin === '' || pageOrigin !== selfOrigin) return;
      } else {
        let tOrigin = '';
        try { tOrigin = new URL(t).origin; } catch(e) {}
        if (tOrigin === '' || tOrigin !== selfOrigin) return;
      }
    }
    const event = new MessageEvent('message', {
      data: data,
      origin: this.location.origin,
      source: this,
    });
    Promise.resolve().then(() => {
      globalThis.dispatchEvent?.(event);
    });
  }

  setTimeout(fn, ms) { return globalThis.setTimeout(fn, ms); }
  clearTimeout(id) { globalThis.clearTimeout(id); }
  setInterval(fn, ms) { return globalThis.setInterval(fn, ms); }
  clearInterval(id) { globalThis.clearInterval(id); }
  requestAnimationFrame(fn) { return globalThis.requestAnimationFrame(fn); }

  // (M3 B2c) The dispatch trio is GONE — see _IframeDocument. The frame
  // window's listeners live in the native core's per-object store; on*
  // handlers stay frame-local through the census accessors (__frameOnHandlers),
  // which the native handler hook reads through the chain.

  getComputedStyle(el) { return globalThis.getComputedStyle(el); }
  matchMedia(q) { return globalThis.matchMedia(q); }
  getSelection() { return globalThis.getSelection(); }
  fetch(input, init) { return globalThis.fetch(input, init); }
  close() { this.closed = true; }
  focus() {}
  blur() {}
}

globalThis.__ariaQuerySelector = function(root, selector) { return null; };
globalThis.__ariaQuerySelectorAll = async function*(root, selector) { /* yields nothing */ };

// (M3 B2c) The frame chain, Chrome order: the frame document IS a Document,
// the frame window IS a Window — both resolve the dispatch trio through the
// chain into the NATIVE EventTarget core (receiver() accepts: the chain now
// contains EventTarget.prototype). The old bootstrap-side link ran at
// bootstrap LOAD time, hit this file's TDZ and died in the catch — the frame
// window's prototype was Object.prototype all along. The links live here,
// after the classes, and Window.prototype gets its Chrome parent: the MAIN
// window's chain (globalThis → its own layers) never includes
// Window.prototype, so nothing existing moves.
Object.setPrototypeOf(_IframeDocument.prototype, Document.prototype);
Object.setPrototypeOf(globalThis.Window.prototype, EventTarget.prototype);
Object.setPrototypeOf(_IframeWindow.prototype, globalThis.Window.prototype);

// An iframe with nothing to navigate to (no src, src="about:blank", no
// srcdoc) is created on its initial about:blank document, and Chrome fires its
// load event synchronously inside every insertion — listeners attached before
// the append hear it, ones attached after do not, and a re-insertion fires
// again (a fresh browsing context). One insertion can reach this twice (a
// fragment append registers per child and again per fragment), so a repeat
// for the same parent within the same synchronous turn is swallowed.
function __iframeBlankLoad(f) {
  if (f._blankLoadedIn === f.parentNode) return;
  __def(f, '_blankLoadedIn', f.parentNode);
  queueMicrotask(() => { f._blankLoadedIn = null; });
  try { f.dispatchEvent(new Event('load')); } catch (e) { globalThis.__diting_reportUncaughtError?.(e); }
}
// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('_IframeDocument', _IframeDocument);
  d('_IframeWindow', _IframeWindow);
  d('__iframeBlankLoad', __iframeBlankLoad);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
