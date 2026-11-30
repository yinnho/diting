(function () { // @@SCOPE
// god-file split (Phase 7 batch 4, domcore residual reorg): spec prototype
// patches without a larger family — Document.importNode/adoptNode,
// Element.toggleAttribute, and the cssom-view hit-testing cluster
// (Document/ShadowRoot elementFromPoint/elementsFromPoint with paint-order
// ranking and shadow-piercing). All runtime prototype patches; every cross-
// module name resolves through the global object at call time.

if (typeof Document !== 'undefined' && !Document.prototype.importNode) {
  Document.prototype.importNode = function(node, deep) { return node?.cloneNode(!!deep) || null; };
}
// Document.adoptNode: standard DOM (HTML living spec). Frameworks that move
// nodes between documents (portals, iframe hand-off) call it; the missing
// method throws "adoptNode is not a function". Adoption detaches the node
// from its old parent and re-keys the ownerDocument mirror so reads back
// resolve to this document (sibling of the createElement bookkeeping above).
// Same-file patch — Document lives here, so this costs the cross-file
// ratchet nothing; the range_selection.js wrapper that used to carry these
// semantics is deleted there.
if (typeof Document !== 'undefined' && !Document.prototype.adoptNode) {
  Document.prototype.adoptNode = function(node) {
    if (!node) return null;
    if (node.parentNode) node.parentNode.removeChild(node);
    globalThis.__diting_ownerDocs?.set(node, this);
    return node;
  };
  _markNative(Document.prototype.adoptNode);
}
// Element.toggleAttribute: standard DOM. Lit/Stencil and several ad SDKs call
// it; the missing method throws. Spec semantics: no force arg toggles, force
// true adds, force false removes; returns the new presence.
if (typeof Element !== 'undefined' && !Element.prototype.toggleAttribute) {
  Element.prototype.toggleAttribute = function(name, force) {
    const n = String(name);
    const present = this.hasAttribute(n);
    const want = arguments.length < 2 ? !present : !!force;
    if (want && !present) { this.setAttribute(n, ''); return true; }
    if (!want && present) { this.removeAttribute(n); return false; }
    return want;
  };
  _markNative(Element.prototype.toggleAttribute);
}

// Document.elementFromPoint / elementsFromPoint — hit testing against the
// element rects (real layout geometry under the screenshot build, the
// synthetic grid otherwise; see issue #63 for the original stub rationale).
// Flat iteration over every element, NOT a tree walk: rects don't always
// nest (a synthetic child rect can lie outside its parent's), so a walk
// that only descends into containing ancestors would miss deep elements.
//
// Which overlapping candidate wins is a PAINT question, not a document
// order question (obscura #738): a close button with z-index 1002 that
// precedes a z-index 1001 overlay in the DOM is the element the pixel
// shows. The Rust side exports the layout walk's paint order
// (_domRaw("paint_order")); candidates rank by it, ties (and the
// no-layout fallback) fall back to document order via nid. Boxless inline
// wrappers (span/a/label) never get their own slot — rank them with their
// nearest boxed ancestor, whose subtree painted their hoisted ink anyway.
if (typeof Document !== 'undefined' && !Document.prototype.elementFromPoint) {
  function __ditingPaintRanks() {
    try {
      var raw = _domRaw("paint_order", "", "");
      if (!raw) return null;
      var ids = JSON.parse(raw);
      if (!ids || !ids.length) return null;
      var rank = {};
      for (var i = 0; i < ids.length; i++) rank[ids[i]] = i;
      return rank;
    } catch (e) {
      return null;
    }
  }
  function __ditingPaintRankOf(el, rank) {
    var v = rank[el._nid | 0];
    if (v !== undefined) return v;
    for (var p = el.parentElement; p; p = p.parentElement) {
      var pv = rank[p._nid | 0];
      if (pv !== undefined) return pv;
    }
    return -1;
  }
  // #95: Chrome's hit test pierces shadow trees — closed roots included
  // (elementFromPoint returns shadow-internal elements, which is why a
  // human can press xhs's closed publish button in a real browser). One
  // arena scan (`shadow_hosts`) hands back every host→root pair for BOTH
  // attach paths (the attachShadow op and declarative parse), and each
  // root's subtree joins the flat candidate set below. Shadow ink paints
  // above its host, so paint order ranks the inner element first; without
  // a paint table the nid tiebreak does (a root's subtree is numbered
  // after its host). Root wrappers are minted exactly the way the
  // shadowRoot getter does, so identity never forks.
  function __ditingHitUniverse(all) {
    var table = null;
    try {
      var raw = _domRaw("shadow_hosts", "", "");
      if (raw && raw !== 'null') table = JSON.parse(raw);
    } catch (e) { return all; }
    if (!table || !table.length) return all;
    var byHost = {};
    for (var i = 0; i < table.length; i++) byHost[table[i][0]] = table[i];
    var out = Array.prototype.slice.call(all);
    // Pushing while iterating: a shadow subtree that hosts another root
    // gets expanded when the walk reaches its elements.
    for (var oi = 0; oi < out.length; oi++) {
      var entry = byHost[out[oi]._nid | 0];
      if (!entry) continue;
      var root = _cache.get(entry[1]);
      if (!root) {
        root = new ShadowRoot(entry[1], out[oi], { mode: entry[2] });
        _cache.set(entry[1], root);
        __def(out[oi], '_shadowRoot', root);
      }
      try {
        var sub = root.querySelectorAll('*');
        for (var k = 0; k < sub.length; k++) out.push(sub[k]);
      } catch (e) {}
    }
    return out;
  }
  // WebIDL `double` arguments: Chrome throws on missing or non-finite
  // coordinates instead of answering null (JS-SURFACE-PLAN step 5 probe).
  function __ditingPointArgs(name, n, x, y) {
    if (n < 2) {
      throw new TypeError("Failed to execute '" + name + "' on 'Document': 2 arguments required, but only " + n + " present.");
    }
    x = Number(x); y = Number(y);
    if (!isFinite(x) || !isFinite(y)) {
      throw new TypeError("Failed to execute '" + name + "' on 'Document': The provided double value is non-finite.");
    }
  }
  Document.prototype.elementFromPoint = function(x, y) {
    __ditingPointArgs('elementFromPoint', arguments.length, x, y);
    var cands = __ditingHitCandidates.call(this, x, y);
    if (cands === null) return null;
    return cands.length ? cands[0] : (this.body || this.documentElement || null);
  };
  Document.prototype.elementsFromPoint = function(x, y) {
    __ditingPointArgs('elementsFromPoint', arguments.length, x, y);
    var cands = __ditingHitCandidates.call(this, x, y);
    if (cands === null) return [];
    if (!cands.length) {
      var el = this.elementFromPoint(x, y); // body fallback, as before
      if (el) cands.push(el);
    }
    // Chrome ends the stack with <body> then <html> (obscura PR #848): both
    // span the viewport, so putting them into the ranked candidate set
    // would shadow every real descendant in elementFromPoint — hence
    // appended after the ranked descendants, never ranked among them. The
    // point was already bounds-checked against the viewport, so both
    // contain it.
    var roots = [this.body, this.documentElement];
    for (var ri = 0; ri < roots.length; ri++) {
      if (roots[ri] && cands.indexOf(roots[ri]) === -1) cands.push(roots[ri]);
    }
    return cands;
  };
  // Shared candidate walk: every non-root element whose rect contains
  // (x, y), sorted front-to-back by (paint rank, document order). Invalid
  // coordinates return null so both entry points can distinguish "miss"
  // from "empty list".
  function __ditingHitCandidates(x, y) {
    if (typeof x !== 'number' || typeof y !== 'number' || !isFinite(x) || !isFinite(y)) {
      return null;
    }
    var w = (typeof window !== 'undefined' && window.innerWidth) || 1280;
    var h = (typeof window !== 'undefined' && window.innerHeight) || 720;
    if (x < 0 || y < 0 || x > w || y > h) return null;
    // Containment compares client-to-client: gBCR serves client-space
    // boxes (doc-space layout rects minus the root scroll, sticky shift
    // included), so the raw query point is already in the right space —
    // no scroll ride. The local_geom inverse-map below still needs the
    // DOC-space point (layout geometry is scroll-blind), and only the
    // main document rides the root scroll — frame content scroll is not
    // mirrored yet, so borrowing the MAIN page's scroll would poison
    // every in-frame hit test.
    var mainDoc = (typeof document !== 'undefined' && this === document);
    var qx = x;
    var qy = y;
    var gx = mainDoc ? x + (globalThis.scrollX || 0) : x;
    var gy = mainDoc ? y + (globalThis.scrollY || 0) : y;
    var all = __ditingHitUniverse(this.querySelectorAll('*'));
    var rank = __ditingPaintRanks();
    var cands = [];
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      if (!el || !el.getBoundingClientRect) continue;
      // documentElement / body span the viewport; skip them so we pick a
      // real descendant instead of falling back to <html>/<body>.
      if (el === this.documentElement || el === this.body) continue;
      var r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) continue;
      // Half-open [left,right)×[top,bottom): Chrome / obscura #1164 exclude
      // the right and bottom edges so adjacent boxes don't double-hit.
      if (qx >= r.left && qx < r.right && qy >= r.top && qy < r.bottom) {
        // Transform-tainted boxes (blitz #663 family): a rotated/skewed
        // element's mapped bounding box swallows corners no pixel of the
        // element covers. With local geometry available and a non-diagonal
        // total map, inverse-map the hit point (same space the mapped
        // rects live in) and keep only true-shape containment; diagonal
        // maps keep the AABB path, which is exact for them.
        var outside = false;
        try {
          if (el._nid !== undefined) {
            var lgraw = _domRaw('local_geom', String(el._nid | 0), '');
            if (lgraw && lgraw !== 'null') {
              var g = JSON.parse(lgraw);
              if (g.length === 10 && (g[5] !== 0 || g[6] !== 0)) {
                var det = g[4] * g[7] - g[5] * g[6];
                if (det !== 0) {
                  var lx = (g[7] * (gx - g[8]) - g[6] * (gy - g[9])) / det;
                  var ly = (g[4] * (gy - g[9]) - g[5] * (gx - g[8])) / det;
                  if (lx < g[0] || lx >= g[0] + g[2] || ly < g[1] || ly >= g[1] + g[3]) {
                    outside = true;
                  }
                }
              }
            }
          }
        } catch (e) { /* geometry unavailable — keep the AABB verdict */ }
        if (!outside) cands.push(el);
      }
    }
    if (!cands.length) return cands;
    cands.sort(function(a, b) {
      // No paint table (default build / synthetic grid): document order,
      // deepest (highest nid) wins — the pre-#738 behavior.
      if (!rank) return (b._nid | 0) - (a._nid | 0);
      return __ditingPaintRankOf(b, rank) - __ditingPaintRankOf(a, rank)
        || (b._nid | 0) - (a._nid | 0);
    });
    return cands;
  }
}
if (typeof ShadowRoot !== 'undefined' && !ShadowRoot.prototype.elementFromPoint) {
  ShadowRoot.prototype.elementFromPoint = function(x, y) {
    return Document.prototype.elementFromPoint.call(globalThis.document || this, x, y);
  };
  ShadowRoot.prototype.elementsFromPoint = function(x, y) {
    return Document.prototype.elementsFromPoint.call(globalThis.document || this, x, y);
  };
}

/* ===== WPT conformance shims: batch 2 ===== */

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
