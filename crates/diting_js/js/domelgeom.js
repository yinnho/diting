(function () { // @@SCOPE
"use strict";
// god-file split (Phase 7 E3): Element layout/scroll/geometry implementation
// bodies. These are strict because class-method bodies are strict; domcore keeps
// one ordered shell per original Element member and forwards `this` exactly.
// This file patches no prototype and reads DOM/platform names only at call time.

function __ditingElScrollExtent(axis) {
    try {
      if (this._nid == null) return null;
      const raw = _domRaw("scroll_extent", String(this._nid | 0), "");
      const arr = typeof raw === "string" ? JSON.parse(raw) : raw;
      if (Array.isArray(arr) && arr.length === 2 && Number.isFinite(arr[0])) {
        return Math.max(0, Math.round(axis === "w" ? arr[0] : arr[1]));
      }
    } catch { /* no layout data */ }
    return null;
  }

function __ditingElExtent(axis, fallback) {
    if (this._isViewportRoot()) {
      // A fabricated iframe document's html/body span the IFRAME's viewport
      // (obscura #976), never the host page's — the element's laid-out box,
      // not the 300x150 stub, once host layout exists.
      if (_ditingIframeDoc(this)) {
        const ivp = _ditingIframeViewport(this);
        return axis === "w" ? ivp.w : ivp.h;
      }
      return axis === "w" ? (globalThis.innerWidth || 1280) : (globalThis.innerHeight || 720);
    }
    if (_ditingDisplayNone(this)) return 0;
    // Prefer font-box for inline-styled leaf text. Layout wins for everything
    // else, but taffy ignores named font-family — FingerprintJS/Castle probes
    // set style.fontFamily = "'Menlo',monospace" and compare offsetWidth to the
    // bare generic; if layout always wins, every named face matches baseline
    // and x29/fonts stays []. _ditingFontBox only fires when style._props has
    // font + leaf textContent (the probe shape), so page layout is untouched.
    const m = _ditingFontBox(this);
    if (m) return m[axis];
    const box = _ditingLayoutBox(this);
    if (box) return Math.round(box[axis]);
    return fallback;
  }

function __ditingElRootScrollMax(axis) {
    if (!this._isViewportRoot()) return null;
    const scroller = this._rootScroller();
    const ext = scroller._ditingScrollExtent(axis);
    if (ext == null) return null;
    const win = axis === 'w' ? (globalThis.innerWidth || 1280) : (globalThis.innerHeight || 720);
    return Math.max(0, ext - win);
  }

function __ditingElIsNativeScrollContainer() {
    try {
      if (this._nid == null) return false;
      return _domRaw('is_scroll_container', String(this._nid | 0), '') === '1';
    } catch (e) { return false; }
  }

function __ditingElElemScrollMax(axis) {
    const ext = this._ditingScrollExtent(axis);
    if (ext == null) return null;
    const client = this._ditingExtent(axis, 0);
    return Math.max(0, ext - client);
  }

function __ditingElElemScrollMirror(left, top) {
    try {
      if (this._nid == null) return;
      if (_domRaw('is_scroll_container', String(this._nid | 0), '') !== '1') return;
      _domRaw('set_node_scroll', String(this._nid | 0), left + '\0' + top);
    } catch (e) { /* not a container here */ }
  }

function __ditingElSetScrollTop(v) {
    v = +v;
    let nv = Number.isFinite(v) && v > 0 ? v : 0;
    const target = this._rootScroller();
    if (target !== this) { target.scrollTop = nv; return; }
    const max = this._rootScrollMax('h');
    if (max != null) nv = Math.min(nv, max);
    else if (this._isNativeScrollContainer()) {
      // Clamp only REAL element scrollers (the same native predicate the
      // shift walks filter with). A plain div's extent reads 0, so an
      // ungated clamp would pin every legacy wrapper-local write to 0
      // and kill the scroll events lazy loaders key on.
      const emax = this._elemScrollMax('h');
      if (emax != null) nv = Math.min(nv, emax);
    }
    const changed = nv !== (this._scrollTop || 0);
    __def(this, '_scrollTop', nv);
    // Viewport-root mirror: publish the root scroller offset to the native
    // layout state so the CDP frame pump paints the right viewport band.
    // The engine has ONE root scroll box (html/body share the viewport
    // scroll), so both roots write the same offset. Element scrollers
    // (sticky v2) mirror through _elemScrollMirror instead — gated on the
    // same native predicate the shift walks filter with, so a wrapper can
    // never write an offset paint would ignore.
    if (changed && this._isViewportRoot()) {
      try { _domRaw('set_scroll_offset', String(this._scrollLeft || 0), String(nv)); } catch (e) {}
    }
    if (changed && !this._isViewportRoot()) {
      this._elemScrollMirror(String(this._scrollLeft || 0), String(nv));
    }
    if (changed && !this._scrollSuppress) this._fireScroll();
  }

function __ditingElSetScrollLeft(v) {
    v = +v;
    let nv = Number.isFinite(v) && v > 0 ? v : 0;
    const target = this._rootScroller();
    if (target !== this) { target.scrollLeft = nv; return; }
    const max = this._rootScrollMax('w');
    if (max != null) nv = Math.min(nv, max);
    else if (this._isNativeScrollContainer()) {
      const emax = this._elemScrollMax('w');
      if (emax != null) nv = Math.min(nv, emax);
    }
    const changed = nv !== (this._scrollLeft || 0);
    __def(this, '_scrollLeft', nv);
    if (changed && this._isViewportRoot()) {
      try { _domRaw('set_scroll_offset', String(nv), String(this._scrollTop || 0)); } catch (e) {}
    }
    if (changed && !this._isViewportRoot()) {
      this._elemScrollMirror(String(nv), String(this._scrollTop || 0));
    }
    if (changed && !this._scrollSuppress) this._fireScroll();
  }

function __ditingElBoundingRectLiteral() {
    globalThis.__diting_click_target = this;
    // Fabricated iframe documents (obscura #976): elements of a sync-created
    // contentDocument are an orphan subtree — measured by a dedicated
    // sub-run in the IFRAME'S OWN viewport (Chrome semantics, no coordinate
    // stitching into the host page). Must precede the viewport-root check:
    // the iframe doc's own html/body span the iframe's 300x150, not the
    // host page's viewport.
    if (this._nid != null && _ditingIframeDoc(this)) {
      // The iframe doc's own html/body span the IFRAME's viewport — the
      // iframe element's laid-out box on the host page (the 300x150 default
      // stands until the host has laid it out) — the same contract the host
      // page's viewport roots serve, one world down.
      const ivp = _ditingIframeViewport(this);
      if (this._isViewportRoot()) {
        return {
          x: 0, y: 0, width: ivp.w, height: ivp.h,
          top: 0, right: ivp.w, bottom: ivp.h, left: 0,
          toJSON() { return this; },
        };
      }
      try {
        const raw = _domRaw("iframe_layout_rect", String(this._nid | 0), ivp.arg);
        const arr = typeof raw === "string" ? JSON.parse(raw) : raw;
        if (Array.isArray(arr) && arr.length === 4 && Number.isFinite(arr[0])) {
          const [x, y, w, h] = arr;
          return {
            x, y, width: w, height: h,
            top: y, right: x + w, bottom: y + h, left: x,
            toJSON() { return this; },
          };
        }
      } catch (e) { /* fall through */ }
    }
    // documentElement and body span the full viewport. Without this every
    // hit test against them clips down to a 100x20 synthetic cell and
    // Document.elementFromPoint can never recurse into their children.
    if (this._isViewportRoot()) {
      const vw = globalThis.innerWidth || 1280;
      const vh = globalThis.innerHeight || 720;
      return {
        x: 0, y: 0, width: vw, height: vh,
        top: 0, right: vw, bottom: vh, left: 0,
        toJSON() { return this; },
      };
    }
    // Real layout first: the diting_css + diting_layout pipeline computes
    // actual geometry for this tree (memoized per tree epoch in the op
    // layer). Falls back to the synthetic grid when the layout feature is
    // compiled out or the element has no box (display:none subtree, etc.).
    if (this._nid != null) {
      try {
        const raw = _domRaw("layout_rect", String(this._nid | 0), "");
        const arr = typeof raw === "string" ? JSON.parse(raw) : raw;
        if (Array.isArray(arr) && arr.length === 4 && Number.isFinite(arr[0])) {
          // layout_rect is document-space; CSSOM View getBoundingClientRect
          // is viewport-relative. Subtract the root scroll so gBCR and
          // elementFromPoint (client coords) share one world after any
          // scroll — the click recheck feeds gBCR straight into
          // elementFromPoint and mis-verdicts "outside the viewport" the
          // moment scrollY != 0 (tmall publish: SKU button below the fold).
          // Viewport roots above already answer client-space; iframe
          // sub-worlds return before this shift.
          let [x, y, w, h] = arr;
          const root = globalThis.document && globalThis.document.documentElement;
          x -= (root && root._scrollLeft) || 0;
          y -= (root && root._scrollTop) || 0;
          return {
            x, y, width: w, height: h,
            top: y, right: x + w, bottom: y + h, left: x,
            toJSON() { return this; },
          };
        }
      } catch (e) { /* fall through to synthetic */ }
    }
    // No layout engine, but Playwright's actionability polling needs each
    // element to occupy a stable, distinct rect so hit-testing can pick the
    // right one (issue #45). Synthesize a deterministic position from the
    // node id: every nid maps to a unique cell in a 12-column grid, sized
    // to fit a 1280x720 viewport. Stable across reads, different per node.
    const VW = 1280, VH = 720, COLS = 12, CW = 100, CH = 20, GX = 110, GY = 30;
    const rowsPerScreen = Math.max(1, Math.floor((VH - 10) / GY));
    const cell = this._nid | 0;
    const col = ((cell * 7) | 0) % COLS;
    const row = (((cell * 13) | 0) >> 0) % rowsPerScreen;
    const x = 10 + col * GX;
    const y = 10 + row * GY;
    return {
      x, y, width: CW, height: CH,
      top: y, right: x + CW, bottom: y + CH, left: x,
      toJSON() { return this; },
    };
  }

function __ditingElCheckVisibility(opts) {
    opts = opts || {};
    // The spec names are checkVisibilityCSS/checkOpacity; the IDL shipped
    // visibilityProperty/opacityProperty first and Chrome answers to both
    // (obscura#1067 / #160 — Playwright's expect(visible) passes the
    // deprecated spellings).
    var visOn = !!(opts.checkVisibilityCSS || opts.visibilityProperty);
    var opOn = !!(opts.checkOpacity || opts.opacityProperty);
    if (!this.isConnected) return false;
    var opacity = 1;
    for (var node = this; node && node.nodeType === 1; node = node.parentElement) {
      var cs;
      try { cs = getComputedStyle(node); } catch (e) { return false; }
      if (!cs) return false;
      var display = String(cs.getPropertyValue('display'));
      if (display === 'none') return false;
      if (visOn) {
        var vis = String(cs.getPropertyValue('visibility'));
        if (vis !== 'visible') return false;
      }
      // contentVisibilityAuto: the closest analog our cascade supports is
      // content-visibility: hidden (contents skipped outright). 'auto'
      // skip-tracking is a layout-feature we don't have; it reads as visible.
      if (opts.contentVisibilityAuto &&
          String(cs.getPropertyValue('content-visibility')) === 'hidden') return false;
      var op = parseFloat(String(cs.getPropertyValue('opacity')));
      if (Number.isFinite(op)) opacity *= op;
    }
    if (opOn && opacity === 0) return false;
    return true;
  }

function __ditingElScrollIntoView(arg) {
    globalThis.__diting_click_target = this;
    var opts = (arg && typeof arg === 'object') ? arg : {};
    // scrollIntoView(false) is {block: 'end', inline: 'nearest'} per CSSOM
    // View; anything else non-object behaves like () = start/nearest.
    var block = opts.block || (arg === false ? 'end' : 'start');
    var inline = opts.inline || 'nearest';
    var doc = globalThis.document;
    var root = doc && doc.documentElement;
    if (!root) return;
    // Alignment delta for one axis: where the element's edge should sit
    // inside the container's client box. 'nearest' scrolls the smaller
    // amount that reveals it (0 when already visible).
    var delta = function (eStart, eSize, cStart, cSize, align) {
      var eEnd = eStart + eSize, cEnd = cStart + cSize;
      if (align === 'center') return eStart + eSize / 2 - (cStart + cSize / 2);
      if (align === 'end') return eEnd - cEnd;
      if (align === 'nearest') {
        if (eStart < cStart) return eStart - cStart;
        if (eEnd > cEnd) return eEnd - cEnd;
        return 0;
      }
      return eStart - cStart; // 'start'
    };
    // Element scrollers, innermost first. Both rects are client-space, so a
    // container's client box is its own gBCR (its border box is fixed in
    // the viewport; scrolling moves the content inside it, not the box).
    var node = this.parentElement;
    while (node && node !== root) {
      if (node._isNativeScrollContainer && node._isNativeScrollContainer()) {
        var cr = node.getBoundingClientRect();
        if (cr.width > 0 || cr.height > 0) {
          var er = this.getBoundingClientRect();
          var dt = delta(er.top, er.height, cr.top, cr.height, block);
          if (dt) node.scrollTop = (node.scrollTop || 0) + dt;
          var dl = delta(er.left, er.width, cr.left, cr.width, inline);
          if (dl) node.scrollLeft = (node.scrollLeft || 0) + dl;
        }
      }
      node = node.parentElement;
    }
    // Viewport root: the container box is [0, 0, innerWidth, innerHeight].
    var er2 = this.getBoundingClientRect();
    if (er2.width <= 0 && er2.height <= 0) return;
    var vw = globalThis.innerWidth || 0, vh = globalThis.innerHeight || 0;
    var dt2 = delta(er2.top, er2.height, 0, vh, block);
    if (dt2) root.scrollTop = (root.scrollTop || 0) + dt2;
    var dl2 = delta(er2.left, er2.width, 0, vw, inline);
    if (dl2) root.scrollLeft = (root.scrollLeft || 0) + dl2;
  }

function __ditingElScrollTo(x, y) {
    let left, top;
    if (x !== null && typeof x === 'object') { left = x.left; top = x.top; }
    else { left = x; top = y; }
    const root = this._rootScroller();
    const beforeLeft = root.scrollLeft || 0;
    const beforeTop = root.scrollTop || 0;
    __def(this, '_scrollSuppress', true);
    if (left !== undefined) this.scrollLeft = +left || 0;
    if (top !== undefined) this.scrollTop = +top || 0;
    this._scrollSuppress = false;
    // A scroll op that translated nothing fires neither scroll nor
    // scrollend (blitz#354's negative clause).
    if ((root.scrollLeft || 0) !== beforeLeft || (root.scrollTop || 0) !== beforeTop) this._fireScroll();
  }

function __ditingElScrollBy(x, y) {
    let dl, dt;
    if (x !== null && typeof x === 'object') { dl = x.left; dt = x.top; }
    else { dl = x; dt = y; }
    const root = this._rootScroller();
    const beforeLeft = root.scrollLeft || 0;
    const beforeTop = root.scrollTop || 0;
    __def(this, '_scrollSuppress', true);
    this.scrollLeft = (this.scrollLeft || 0) + (+dl || 0);
    this.scrollTop = (this.scrollTop || 0) + (+dt || 0);
    this._scrollSuppress = false;
    if ((root.scrollLeft || 0) !== beforeLeft || (root.scrollTop || 0) !== beforeTop) this._fireScroll();
  }

function __ditingElFireScroll() {
    const self = this;
    // scrollend (blitz#354) trails the scroll in the same tick: our scrolls
    // are instant, so "scrolling finished" is the moment after the scroll
    // event. Fires with bubbles: true, as the spec has it (unlike scroll,
    // scrollend bubbles) — since the M3 native core the propagation is real,
    // so this reaches document and window listeners up the chain.
    setTimeout(() => {
      try { self.dispatchEvent(new Event('scroll', { bubbles: false })); } catch (e) {}
      try { self.dispatchEvent(new Event('scrollend', { bubbles: true })); } catch (e) {}
    }, 0);
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingElBoundingRectLiteral', __ditingElBoundingRectLiteral);
  d('__ditingElCheckVisibility', __ditingElCheckVisibility);
  d('__ditingElElemScrollMax', __ditingElElemScrollMax);
  d('__ditingElElemScrollMirror', __ditingElElemScrollMirror);
  d('__ditingElExtent', __ditingElExtent);
  d('__ditingElFireScroll', __ditingElFireScroll);
  d('__ditingElIsNativeScrollContainer', __ditingElIsNativeScrollContainer);
  d('__ditingElRootScrollMax', __ditingElRootScrollMax);
  d('__ditingElScrollBy', __ditingElScrollBy);
  d('__ditingElScrollExtent', __ditingElScrollExtent);
  d('__ditingElScrollIntoView', __ditingElScrollIntoView);
  d('__ditingElScrollTo', __ditingElScrollTo);
  d('__ditingElSetScrollLeft', __ditingElSetScrollLeft);
  d('__ditingElSetScrollTop', __ditingElSetScrollTop);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
