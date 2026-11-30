(function () { // @@SCOPE
// god-file split (Phase 7 batch 8): hit-test helper machinery behind
// Document/ShadowRoot elementFromPoint. These helpers patch no prototype and
// read every DOM class/cache/op inside function bodies, so the extraction is
// dependency-ratchet flat; the public Document/ShadowRoot methods remain in
// domcore.js with the prototypes they own.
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

// Cached fallback hit table for builds without native layout (non-screenshot)
// or fabricated _IframeDocument subtrees: avoids re-querying the entire DOM and
// re-computing N rects on every point of a multi-point grid scan (e.g. arms /
// aplus white-screen probes calling elementsFromPoint 100+ times back-to-back).
var _hitCache = null;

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
  var mainDoc = (typeof document !== 'undefined' && this === document);
  // Native Rust fast path: scans cached layout rects + sticky shifts +
  // transform inverse checks + paint order in one crossing (zero JS wrapper
  // materialization for non-matching nodes).
  if (mainDoc) {
    var nativeIds = _OPS.op_hit_test_point(x, y);
    if (nativeIds !== null) {
      var out = [];
      for (var ni = 0; ni < nativeIds.length; ni++) {
        var el = _wrapEl(nativeIds[ni]);
        if (el) out.push(el);
      }
      return out;
    }
  }
  var qx = x;
  var qy = y;
  var sx = mainDoc ? (globalThis.scrollX || 0) : 0;
  var sy = mainDoc ? (globalThis.scrollY || 0) : 0;
  var gx = x + sx;
  var gy = y + sy;
  var epoch = _ditingEpochNow();
  var cache = _hitCache;
  if (!cache || cache.doc !== this || cache.epoch !== epoch || cache.sx !== sx || cache.sy !== sy || cache.w !== w || cache.h !== h) {
    var all = __ditingHitUniverse(this.querySelectorAll('*'));
    var docEl = this.documentElement;
    var docBody = this.body;
    var rank = __ditingPaintRanks();
    var entries = [];
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      if (!el || !el.getBoundingClientRect) continue;
      if (el === docEl || el === docBody) continue;
      var r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) continue;
      entries.push(r.left, r.top, r.right, r.bottom, el);
    }
    cache = _hitCache = { doc: this, epoch: epoch, sx: sx, sy: sy, w: w, h: h, rank: rank, entries: entries };
  }
  var entries = cache.entries;
  var rank = cache.rank;
  var cands = [];
  for (var ei = 0; ei < entries.length; ei += 5) {
    if (qx >= entries[ei] && qx < entries[ei + 2] && qy >= entries[ei + 1] && qy < entries[ei + 3]) {
      var el = entries[ei + 4];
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
    if (!rank) return (b._nid | 0) - (a._nid | 0);
    return __ditingPaintRankOf(b, rank) - __ditingPaintRankOf(a, rank)
      || (b._nid | 0) - (a._nid | 0);
  });
  return cands;
}

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingHitCandidates', __ditingHitCandidates);
  d('__ditingPointArgs', __ditingPointArgs);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
