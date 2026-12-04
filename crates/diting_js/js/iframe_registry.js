(function () { // @@SCOPE
// god-file split (刀36, iframe registration): the browsing-context
// registry — iframes register when INSERTED into the document (numeric
// window indexing follows tree order), srcdoc documents run their
// scripts as a document load (inline sync, external parser-blocking,
// load event after the last script — obscura #1265), and insertion
// starts src/srcdoc navigation. Consumers all RUNTIME: domcore.js's
// insertion hooks and iframe_realm.js (which owns __iframeBlankLoad,
// published) call the walkers through the publish table;
// f._loadIframeSrc is an instance member. _iframeRegistry is
// file-private; window.length mirrors it at runtime.
const _iframeRegistry = [];
// Every frame-window registry alive (top's plus each frame window's own
// child list): removal prunes across all of them, since a removed subtree
// can hold iframes registered on any level.
const _frameRegs = new Set([_iframeRegistry]);
const _framesById = new Map();
function _frameIdOf(el) {
  return el && el._nid != null ? ('iframe-' + el._nid) : '';
}
function _parentFrameIdOf(el) {
  const pw = el && el._parentWin;
  if (pw && pw !== globalThis && pw.frameElement) return _frameIdOf(pw.frameElement);
  return '';
}
function _emitFrameEvent(kind, el) {
  const fid = _frameIdOf(el);
  if (!fid) return;
  const url = (el._iframeDoc && el._iframeDoc._url) || el._iframeLoadUrl || el.src || 'about:blank';
  const name = (el.getAttribute && el.getAttribute('name')) || '';
  const payload = {
    kind: kind,
    frameId: fid,
    parentFrameId: _parentFrameIdOf(el),
    url: url,
    name: name,
  };
  try { console.debug('\x00__diting_frame__:' + JSON.stringify(payload)); } catch (e) {}
}
Object.defineProperty(globalThis, '__diting_frameEvent', {
  value: _emitFrameEvent, writable: true, enumerable: false, configurable: true,
});
Object.defineProperty(globalThis, '__diting_findIframeById', {
  value: (fid) => _framesById.get(String(fid || '')) || null,
  writable: true, enumerable: false, configurable: true,
});
Object.defineProperty(globalThis, '__diting_listFrames', {
  value: () => {
    const out = [];
    for (const [fid, el] of _framesById) {
      out.push({
        frameId: fid,
        parentFrameId: _parentFrameIdOf(el),
        url: (el._iframeDoc && el._iframeDoc._url) || el._iframeLoadUrl || el.src || 'about:blank',
        name: (el.getAttribute && el.getAttribute('name')) || '',
      });
    }
    return out;
  },
  writable: true, enumerable: false, configurable: true,
});
(globalThis.__diting_hide_list || (globalThis.__diting_hide_list = [])).push(
  '__diting_frameEvent', '__diting_findIframeById', '__diting_listFrames'
);
// Frame-document script runner — a document load, not innerHTML (#268).
// srcdoc AND fetched `src` documents run their scripts: inline scripts
// synchronously in tree order, external ones fetched (srcdoc resolves
// against the PARENT base — about:srcdoc has no path of its own; a
// fetched document against its own URL) and run parser-blocking style,
// each delaying the ones after it. Static nested iframes in the frame's
// markup register on the frame's own window (its `frames`/`length`) and
// start loading before the scripts run, like a parser would. The
// element's load event fires only after the last script finishes
// (obscura #1265: finish document work before iframe load). `seq` drops
// the work of a load a newer navigation superseded.
function _runSrcdocScripts(el, seq) {
  const doc = el._iframeDoc, win = el._iframeWin;
  const live = () => seq === undefined || el._iframeLoadSeq === seq;
  const finish = () => {
    if (!live()) return;
    try { globalThis.__diting_frameEvent?.('navigated', el); } catch (e) {}
    el.dispatchEvent(new Event('load'));
  };
  if (!doc || !win) { Promise.resolve().then(finish); return; }
  const docUrl = String(doc._url || '');
  const base = (docUrl === 'about:srcdoc' || docUrl === 'about:blank' || !docUrl.includes('://')) ? _docBase() : docUrl;
  // Static nested frames first (tree order), on this frame's own window.
  try {
    const nested = doc._root ? doc._root.querySelectorAll('iframe') : [];
    for (let i = 0; i < nested.length; i++) _attachFrameTo(nested[i], win);
  } catch (e) {}
  const scripts = doc._root ? doc._root.querySelectorAll('script') : [];
  const evalInFrame = (code, label) => {
    if (!live()) return;
    try {
      // A frame document is its own global in a real browser; in the
      // single-realm shim the frame's window/document/location stand in
      // as the script's bindings (parent is the embedding window, top the
      // host page, frameElement the iframe). module scripts run as classic
      // — best effort. Free calls (`addEventListener(...)`) close over the
      // parent realm, so the frame's own event target is bound in.
      // `__diting_incumbentWindow` tells localStorage which window wrote,
      // so the storage event goes to the others.
      const fn = new Function('window', 'document', 'self', 'parent', 'top',
        'frameElement', 'globalThis', 'location', 'frames', 'history',
        'var addEventListener = window.addEventListener.bind(window);\n' +
        'var removeEventListener = window.removeEventListener.bind(window);\n' +
        'var dispatchEvent = window.dispatchEvent.bind(window);\n' +
        code);
      const prev = globalThis.__diting_incumbentWindow;
      globalThis.__diting_incumbentWindow = win;
      try { fn.call(win, win, doc, win, win.parent || globalThis, globalThis, el, win, win.location, win, win.history || globalThis.history); }
      finally { globalThis.__diting_incumbentWindow = prev; }
    } catch (e) {
      globalThis.__diting_reportUncaughtError?.(e);
    }
  };
  let idx = 0;
  const step = () => {
    if (!live()) return;
    while (idx < scripts.length) {
      const s = scripts[idx++];
      const type = (s.getAttribute('type') || 'text/javascript').toLowerCase();
      if (type !== 'text/javascript' && type !== 'module' &&
          type !== 'application/javascript' && type !== 'application/ecmascript') continue;
      if (type !== 'module' && s.hasAttribute('nomodule')) continue;
      const srcAttr = s.getAttribute('src');
      if (!srcAttr) { evalInFrame(s.textContent || '', 'frame-inline'); continue; }
      const abs = (function() { try { return new URL(srcAttr, base).href; } catch (e) { return null; } })();
      if (!abs) continue;
      const pOrigin = (function() { try { return new URL(base).origin; } catch (e) { return ''; } })();
      Promise.resolve().then(() => _OPS.op_fetch_url(abs, "GET", "{}", "", pOrigin, "no-cors", "include", "\u0000about:client"))
        .then(raw => {
          try {
            const p = JSON.parse(raw);
            if (p.status >= 200 && p.status <= 299 && typeof p.body === 'string') evalInFrame(p.body, abs);
          } catch (e) {}
        }, () => {})
        .then(step);
      return; // wait for the external script before continuing
    }
    finish();
  };
  Promise.resolve().then(step); // async start: document work first, then scripts
}
// Install `win[idx]` for one registry slot. Cross-origin frames answer
// their WindowProxy face (SOP), same-origin ones the frame window itself.
function _defineFrameIndex(host, idx, iframeEl) {
  Object.defineProperty(host, idx, {
    get() {
      // Eagerly create the browsing context: detector code reads `self[i]`
      // right after inserting fixture markup, before ever touching
      // contentWindow — a null there reads as a missing iframe.
      if (!iframeEl._iframeWin && typeof iframeEl.contentWindow !== 'undefined') {
        void iframeEl.contentWindow;
      }
      return globalThis.__diting_frameWindowFace ? globalThis.__diting_frameWindowFace(iframeEl) : (iframeEl._iframeWin || null);
    },
    configurable: true,
    enumerable: false,
  });
}
function _reindexFrames(host, reg) {
  let i = reg.length;
  while (Object.prototype.hasOwnProperty.call(host, i)) { try { delete host[i]; } catch (e) {} i++; }
  for (let j = 0; j < reg.length; j++) _defineFrameIndex(host, j, reg[j]);
  host.length = reg.length;
}
function _registerIframe(iframeEl, hostWin) {
  // Idempotent: attachment points (appendChild/innerHTML) and src loading can
  // both reach the same element.
  if (iframeEl._iframeRegistered) return;
  iframeEl._iframeRegistered = true;
  const host = hostWin || globalThis;
  let reg = _iframeRegistry;
  if (host !== globalThis) {
    reg = host.__ditingFrames;
    if (!reg) {
      reg = [];
      Object.defineProperty(host, '__ditingFrames', { value: reg, writable: true, enumerable: false, configurable: true });
      _frameRegs.add(reg);
    }
  }
  iframeEl._parentWin = host;
  const idx = reg.length;
  reg.push(iframeEl);
  const fid = _frameIdOf(iframeEl);
  if (fid) _framesById.set(fid, iframeEl);
  host.length = reg.length;
  _defineFrameIndex(host, idx, iframeEl);
  try { globalThis.__diting_frameEvent?.('attached', iframeEl); } catch (e) {}
}
// Recursion guard (Chrome's frame-tree limits): a frame may not load a URL
// any ancestor already shows, and nesting stops at a fixed depth.
function _frameLoadAllowed(f, url) {
  let depth = 0, w = f._parentWin;
  let abs = url;
  try { abs = new URL(url, _docBase()).href; } catch (e) {}
  const strip = (u) => String(u || '').split('#')[0];
  while (w && w !== globalThis) {
    depth++;
    if (depth > 8) return false;
    if (w.location && strip(w.location.href) === strip(abs)) return false;
    w = w.parent;
  }
  return true;
}
function _attachFrameTo(f, hostWin) {
  _registerIframe(f, hostWin);
  if (f.hasAttribute('srcdoc')) { globalThis.__diting_loadIframeSrc(f, 'about:srcdoc'); return; }
  const s = f.getAttribute('src');
  if (s && s !== 'about:blank') {
    if (_frameLoadAllowed(f, s)) globalThis.__diting_loadIframeSrc(f, s);
  } else __iframeBlankLoad(f);
}
// Browsers create an iframe's browsing context when it is INSERTED INTO the
// document (not on src load, not on contentWindow access). Detector code
// captures `e = self.length`, appends fixture markup containing an iframe,
// then reads `self[e]` to get that iframe's window. Register iframes found in
// an inserted subtree, in tree order, so numeric window indexing matches.
// An insertion into a FRAME document (its subtree lives outside the main
// document) registers on that frame's window instead.
function _registerIframesIn(node, scan) {
  if (!node || typeof node.querySelectorAll !== 'function') return;
  // Scan-only: the Rust insertion scan covers root-and-descendants in
  // preorder — no self-check, no querySelectorAll, just wrap the nids.
  if (!scan || !Array.isArray(scan.f) || !scan.f.length) return;
  let host = globalThis;
  if (!scan.c && !_nodeInDocument(node)) {
    host = null;
    for (let n = node; n; n = n.parentNode) {
      if (n._isIframeDocRoot) { host = n._ownerDoc && n._ownerDoc._iframeEl ? n._ownerDoc._iframeEl._iframeWin : null; break; }
    }
    if (!host) return;
  }
  const frames = [];
  for (const nid of scan.f) { const f = _wrapEl(+nid); if (f) frames.push(f); }
  // Insertion doesn't just create the browsing context — an iframe that
  // already carries a src attribute starts navigating too. The src
  // property setter only sees JS assignment; framework writers attach
  // the attribute before insertion, so the load has to start here
  // (#121's sucai-selector iframe). _loadIframeSrc dedupes the repeat
  // against the post-navigation scan and the write-path scan by URL.
  // srcdoc iframes navigate on insertion the same way (and win over src).
  for (const f of frames) _attachFrameTo(f, host);
}
// Removal side: an iframe leaving the tree loses its browsing context —
// its slot in every window's `frames`/`length` compacts away, an in-flight
// load is dropped, and a later re-insertion loads afresh.
function _pruneRemovedFrames(scan) {
  if (!scan || !Array.isArray(scan.e)) return;
  let any = false;
  for (const reg of _frameRegs) { if (reg.length) { any = true; break; } }
  if (!any) return;
  const gone = new Set(scan.e);
  for (const reg of _frameRegs) {
    if (!reg.length) continue;
    let changed = false, host = null;
    for (let i = reg.length - 1; i >= 0; i--) {
      const f = reg[i];
      if (!gone.has(f._nid)) continue;
      host = f._parentWin || globalThis;
      reg.splice(i, 1);
      const fid = _frameIdOf(f);
      if (fid) _framesById.delete(fid);
      f._iframeRegistered = false;
      f._iframeLoadSeq = (f._iframeLoadSeq || 0) + 1;
      f._iframeLoadUrl = null;
      changed = true;
      try { globalThis.__diting_frameEvent?.('detached', f); } catch (e) {}
    }
    if (changed && host) _reindexFrames(host, reg);
  }
}
Object.defineProperty(globalThis, '__diting_pruneRemovedFrames', {
  value: _pruneRemovedFrames, writable: true, enumerable: false, configurable: true,
});
(globalThis.__diting_hide_list || (globalThis.__diting_hide_list = [])).push('__diting_pruneRemovedFrames');

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('_registerIframe', _registerIframe);
  d('_registerIframesIn', _registerIframesIn);
  d('_runSrcdocScripts', _runSrcdocScripts);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
