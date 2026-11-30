(function () { // @@SCOPE
"use strict";
// god-file split (Phase 7 E2): Element href/src/iframe navigation implementation
// bodies. These are strict because class-method bodies are strict; domcore keeps
// one ordered shell per original Element member and forwards `this` exactly.
// This file patches no prototype and reads DOM/platform names only at call time.

function __ditingElGetHref() {
    const ln = this.localName;
    if (ln === 'a' || ln === 'area' || ln === 'link' || ln === 'base') {
      const raw = this.getAttribute('href');
      if (raw === null) return '';
      // Legacy-charset document: href must reflect the encoding-override query.
      if (!_docIsUtf8()) { const u = _elemHrefURL(this); return u ? u.href : raw; }
      const r = _urlResolveOp(raw, _anchorBase());
      return r !== null ? r : raw;
    }
    return this.getAttribute("href") || "";
  }

function __ditingElGetSrc() {
    const raw = this.getAttribute("src");
    // Spec: missing attribute reflects as "". An empty attribute resolves
    // against the document base (so `<img src="">.src` returns the document
    // URL) — don't special-case '' away before resolution.
    if (raw === null) return '';
    // URL-reflection attribute (HTML spec): return the resolved absolute URL,
    // not the raw attribute string. Real browsers resolve `img.src`,
    // `script.src`, `iframe.src` etc. against the document base. Next.js /
    // Turbopack's webpack runtime derives its chunk base from
    // `document.currentScript.src` via `new URL(x, base)`; a relative base
    // throws "TypeError: Invalid scheme" and React never hydrates (all
    // delegated event listeners are dead). Resolve like real browsers.
    const r = _urlResolveOp(raw, _anchorBase());
    return r !== null ? r : raw;
  }

function __ditingElSetSrc(v) {
    this.setAttribute("src", v);
    if (this.localName === 'script') {
      // A connected script gaining its src NOW becomes ready — preparation
      // runs at that moment (the empty-insert path above left the start
      // slot untouched for exactly this arrival).
      if (v && this.isConnected) {
        try { __prepareInsertedScript(this); } catch (e) {}
      }
      return;
    }
    if (this.localName === 'iframe' && v && v !== 'about:blank') {
      this._loadIframeSrc(v);
    }
    // MSE attach: setting a media element's src to a MediaSource blob URL
    // flips the source 'open' and fires 'sourceopen' asynchronously (see
    // the MediaSource stub near canPlayType).
    if ((this.localName === 'video' || this.localName === 'audio')
        && typeof v === 'string' && v.startsWith('blob:')
        && globalThis.__mediaSources && globalThis.__mediaSources[v]) {
      globalThis.__mediaSources[v]._attachToElement(this);
    }
  }

function __ditingElGetSrcdoc() {
    // Reflected attribute: absent reflects as "" (HTML spec).
    return this.getAttribute("srcdoc") ?? '';
  }

function __ditingElSetSrcdoc(v) {
    // Null/undefined removes the attribute (nullable reflected string) —
    // the frame then falls back to src navigation like browsers.
    if (v === null || v === undefined) { this.removeAttribute("srcdoc"); return; }
    this.setAttribute("srcdoc", v);
  }

function __ditingElLoadIframeSrc(url) {
    // Loads can be kicked off from three places — the src property setter,
    // the post-navigation scan, and the document.write insertion scan — and
    // more than one can see the same element. The flag collapses them to
    // one fetch.
    if (this._iframeLoading) return;
    this._iframeLoading = true;
    // srcdoc wins over src (HTML §the-iframe-element): the child document
    // comes from the attribute, the browsing context URL is about:srcdoc,
    // and the document inherits the parent's origin (same-origin).
    const srcdoc = this.getAttribute('srcdoc');
    if (srcdoc !== null) {
      const el = this;
      try {
        el._iframeDoc = new _IframeDocument(srcdoc, 'about:srcdoc', el);
        el._iframeWin = new _IframeWindow(el._iframeDoc, 'about:srcdoc');
        _registerIframe(el);
        _runSrcdocScripts(el);
      } catch (e) {
        globalThis.__diting_reportUncaughtError?.(e);
      }
      return;
    }
    let fullUrl = url;
    if (!url.includes('://')) {
      try { fullUrl = new URL(url, _docBase()).href; } catch(e) {}
    }
    const el = this;
    // credentials:'include' — an iframe load is a NAVIGATION of the child
    // frame, not a subresource fetch: the frame's own origin's cookies ride
    // (same-site frames like taobao's detailDescPreview get the login jar).
    // The fetch() default 'same-origin' sends nothing cross-origin, so the
    // server answers as a guest and its Set-Cookie mint lands on the shared
    // domain over the login state (#203: editor page's preview iframe was
    // silently logging the session out; forcing include — what a real
    // browser does by navigation — held the login for hours).
    fetch(fullUrl, {mode: 'no-cors', credentials: 'include'}).then(async resp => {
      if (resp.ok || resp.type === 'opaque') {
        // A binary-document frame (PDF/DOCX) must not parse as HTML: the
        // HTML parser accepts the bytes and the frame's text face then
        // carries binary soup into body.innerText (pdfobject.com's demo
        // frames pushed 14k U+FFFD, tripping the benchmark's encoding-
        // corruption gate). Browsers hand such frames to a plugin/viewer,
        // never the HTML parser — leave the child an empty document; the
        // /fetch embedded-document rescue owns extracting the bytes.
        // Same-origin frames can read the header; opaque (cross-origin)
        // responses hide it, and those stay on the old path.
        let __ct = '';
        try { __ct = (resp.headers.get('content-type') || '').toLowerCase(); } catch(e) {}
        if (__ct.includes('pdf') || __ct.includes('wordprocessingml') || __ct === 'application/octet-stream') {
          el._iframeDoc = new _IframeDocument('<!DOCTYPE html><html><head></head><body></body></html>', fullUrl, el);
          el._iframeWin = new _IframeWindow(el._iframeDoc, fullUrl);
          _registerIframe(el);
          el.dispatchEvent(new Event('load'));
          return;
        }
        const html = await resp.text();
        el._iframeDoc = new _IframeDocument(html, fullUrl, el);
        el._iframeWin = new _IframeWindow(el._iframeDoc, fullUrl);
      } else {
        el._iframeDoc = new _IframeDocument('<!DOCTYPE html><html><head></head><body></body></html>', fullUrl, el);
        el._iframeWin = new _IframeWindow(el._iframeDoc, fullUrl);
      }
      _registerIframe(el);
      // Dispatch through the element so the onload property/attribute and any
      // addEventListener('load', ...) listeners all run. Calling el.onload()
      // directly bypasses listeners registered via addEventListener (#478).
      el.dispatchEvent(new Event('load'));
    }).catch(() => {
      el._iframeDoc = new _IframeDocument('<!DOCTYPE html><html><head></head><body></body></html>', fullUrl, el);
      el._iframeWin = new _IframeWindow(el._iframeDoc, fullUrl);
      _registerIframe(el);
      el.dispatchEvent(new Event('load'));
    });
  }

function __ditingElGetContentDocument() {
    if (this.localName !== 'iframe') return undefined;
    // A browsing context only exists while the iframe is connected —
    // never-connected and removed elements both read null (Chrome truth
    // 10-18; moli ba5cd6f deleted the same synthetic surfaces).
    if (!this.isConnected) return null;
    if (this._iframeDoc) {
      // A srcdoc document inherits the parent's origin: always same-origin.
      const pageOrigin = (function(){ try { return new URL(_domParse("document_url")).origin; } catch(e) { return ''; } })();
      const iframeOrigin = (function(url){ try { return new URL(url).origin; } catch(e) { return ''; } })(this.src);
      if (this.hasAttribute('srcdoc') || pageOrigin === iframeOrigin || this.src === '' || this.src === 'about:blank' || !this.src.includes('://')) {
        return this._iframeDoc;
      }
      return null; // Cross-origin: blocked
    }
    if (!this._iframeDoc) {
      // Lazy creation before any load: derive the browsing context's URL
      // from the src attribute when present (browsers do this at context
      // creation), so contentWindow.location.origin and postMessage
      // targetOrigin checks see the authored origin, not about:blank.
      const lazyUrl = this.hasAttribute('srcdoc') ? 'about:srcdoc'
        : ((this.src && this.src.includes('://')) ? this.src : 'about:blank');
      __def(this, '_iframeDoc', new _IframeDocument('<!DOCTYPE html><html><head></head><body></body></html>', lazyUrl, this));
      __def(this, '_iframeWin', new _IframeWindow(this._iframeDoc, lazyUrl));
    }
    return this._iframeDoc;
  }

function __ditingElGetContentWindow() {
    if (this.localName !== 'iframe') return undefined;
    if (!this.isConnected) return null; // same gate as contentDocument
    if (!this._iframeWin) {
      this.contentDocument; // side effect: creates _iframeDoc + _iframeWin
    }
    return this._iframeWin;
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingElGetContentDocument', __ditingElGetContentDocument);
  d('__ditingElGetContentWindow', __ditingElGetContentWindow);
  d('__ditingElGetHref', __ditingElGetHref);
  d('__ditingElGetSrc', __ditingElGetSrc);
  d('__ditingElGetSrcdoc', __ditingElGetSrcdoc);
  d('__ditingElLoadIframeSrc', __ditingElLoadIframeSrc);
  d('__ditingElSetSrc', __ditingElSetSrc);
  d('__ditingElSetSrcdoc', __ditingElSetSrcdoc);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
