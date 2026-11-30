(function () { // @@SCOPE
// god-file split (刀31, window named access #48): elements with an id or
// (form/iframe/embed/object/img) a name attribute are reachable as window
// properties. The _namedHolder IIFE runs at LOAD: parks the gate proxy
// under globalThis (setPrototypeOf) + installs the hidden
// __diting_namedHolder member — window_extras.js's EventTarget rewire
// reads that member at its later load and re-points the layer. Load-time
// semantics are order-free here: named getters only appear at RUNTIME
// (registry deltas via mutation hooks), so the gate filters an empty set
// during every platform file's load. Consumers, all RUNTIME: domcore.js
// insertion/removal/attr paths feed scan/op deltas to _namedDelta; Rust
// entry points (eval wrapper, callFunctionOn, page scripts) call
// globalThis._namedBoot — analyzer-blind, pinned in exports-extra so the
// d() publish stays.
// ---- (#48) Window named access: window[id] / bare `id` identifier ----
// Phase 1 of the three-migration roadmap: the registry — which elements
// bear which names, in tree order, with document-order connectivity and
// shadow exclusion — lives in Rust (ops/named_reg.rs) as the single owner.
// Mutation ops maintain it inside the tree-mutating crossing and report
// the touched names; attr writes re-evaluate membership the same way.
// This file is the Chrome-visible adapter only: resolution getters on the
// hidden WindowProperties layer, document data-prop stamping, the
// iframe-by-name WindowProxy unbox, and live multi-match collections.
// Chrome 158 truth (tools/webplatform/chrome/namedaccess-truth-158.json):
// multi-match is a LIVE HTMLCollection; an iframe matched via its NAME
// unboxes to the contentWindow WindowProxy while an id match stays the
// element; shadow-tree bearers never register.
const _namedGetters = new Map(); // name -> installed get fn (identity check)
// Chrome resolves named access through a WindowProperties layer between
// Window.prototype and EventTarget.prototype (final chain after rewire
// below): window.q works, but the name NEVER shows in
// getOwnPropertyNames(window) — the winKeys face only counts real globals.
// Own getters on globalThis leak every element id/name into that face, and
// a getter is never uninstalled, so the face only grows across a page's
// life. Park the getters on a proto layer: get/in/bare-identifier all
// walk the chain, page own props still shadow, and gopn(window) stays
// clean. Early install inserts the gate under globalThis temporarily
// (Window/EventTarget do not exist yet); the EventTarget rewire later
// moves it to Chrome order: window → Window.prototype → gate → ET.
// Chrome's WindowProperties layer is also EMPTY to its own enumeration
// (gopn at the layer = 0 entries — verified 10-17): resolution is pure
// interception, not own descriptors. A raw holder would leak every
// installed name to a proto-walking fingerprint (ark-class VMs walk the
// chain), so the layer is a gate that hides ONLY the named installs —
// ownKeys and gOPD return them as absent, everything else (page
// defineProperty on the layer) passes through untouched. get/has/
// defineProperty forward raw, so resolution, `in`, and foreign
// relocations behave exactly as before.
const _namedHolder = (function () {
  try {
    const P0 = Object.getPrototypeOf(globalThis);
    if (!P0) return globalThis; // defensive: no proto layer to park on
    const h = Object.create(P0);
    const gate = new Proxy(h, {
      ownKeys(t) { return Reflect.ownKeys(t).filter((k) => !_namedGetters.has(k)); },
      getOwnPropertyDescriptor(t, k) {
        if (_namedGetters.has(k)) return undefined;
        return Reflect.getOwnPropertyDescriptor(t, k);
      },
    });
    Object.setPrototypeOf(globalThis, gate);
    Object.defineProperty(globalThis, '__diting_namedHolder', { value: h, writable: true, enumerable: false, configurable: true });
    return h; // installs/uninstalls address the raw target
  } catch (e) { return globalThis; }
})();

// ---- registry queries ----
// named_lookup returns { m: [tree-ordered nids], via: ["id"|"name", …] }
// for the window registry, or the same shape with arg2 "doc" for the
// document registry. Empty object = the name bears nothing right now.
function _namedQuery(name, doc) {
  try {
    const r = _domParse("named_lookup", name, doc ? "doc" : "");
    if (r && Array.isArray(r.m) && r.m.length) return r;
  } catch (e) {}
  return null;
}
function _namedUnbox(el, via) {
  // HTML spec named property access: an iframe matched via its NAME
  // exposes the nested browsing context — the WindowProxy, never the
  // element. Id matches stay elements (Chrome 158 truth). window.frames
  // === window, so frames['x'] lands here too (#48 face).
  if (via === 'name' && el && el.tagName === 'IFRAME') {
    try {
      const w = el.contentWindow;
      if (w) return w;
    } catch (e) {}
  }
  return el;
}
// Multi-match resolution is a LIVE HTMLCollection (Chrome 158 truth):
// contents re-resolve at every access. The backing proxy refreshes the
// snapshot array on read — duplicate-name sets are small (2-3 elements
// in practice), so refresh-per-read beats invalidation plumbing.
function _namedLookup(name) {
  const r = _namedQuery(name, false);
  if (!r) return undefined;
  if (r.m.length === 1) {
    const el = _wrapEl(+r.m[0]);
    if (!el) return undefined;
    return _namedUnbox(el, r.via && r.via[0]);
  }
  return _namedLiveCollection(name, false);
}
function _namedLiveCollection(name, doc) {
  // Same shape as platform_bundle's live(selector): a stable outer proxy
  // whose every trap re-mints the inner snapshot — contents track the
  // registry at access time (Chrome: named multi-match is a LIVE
  // HTMLCollection), the object identity the page captured stays put.
  const current = () => {
    const r = _namedQuery(name, doc);
    const els = [];
    if (r) {
      for (const nid of r.m) {
        const el = _wrapEl(+nid);
        if (el) els.push(el);
      }
    }
    return els;
  };
  const fresh = () => __diting_mkCollection(current());
  return new Proxy(fresh(), {
    // Methods bind to the fresh inner collection so item()/namedItem() act
    // on current contents — but constructor is a brand face, not a method:
    // binding it would rename the face "bound HTMLCollection" (Chrome truth:
    // collection.constructor.name is exactly "HTMLCollection").
    get(t, k) { const c = fresh(); const v = Reflect.get(c, k); return typeof v === 'function' && k !== 'constructor' ? v.bind(c) : v; },
    has(t, k) { return Reflect.has(fresh(), k); },
    ownKeys() { return Reflect.ownKeys(fresh()); },
    getOwnPropertyDescriptor(t, k) { const d = Reflect.getOwnPropertyDescriptor(fresh(), k); if (d) d.configurable = true; return d; },
  });
}

// ---- getter install/uninstall on the WindowProperties layer ----
function _namedInstall(name) {
  // Idempotence short-circuit: if our getter still owns the slot, the
  // defineProperty (plus fresh get/set closures) is pure waste.
  const cur = _namedGetters.get(name);
  const d = Object.getOwnPropertyDescriptor(_namedHolder, name);
  if (cur && d && d.get === cur) return;
  // A foreign own slot on the holder (the relocated EventTarget trio,
  // constructor, a page defineProperty on the layer, …) keeps the slot —
  // real faces win over named access, Chrome's resolution order.
  if (d && d.get !== cur) return;
  const get = () => _namedLookup(name);
  const set = (v) => {
    // Assignment lands as an own data prop on window (Chrome: named props
    // don't intercept [[Set]]), shadowing the named access from now on.
    try {
      Object.defineProperty(globalThis, name, { value: v, writable: true, configurable: true, enumerable: true });
    } catch (e) {}
  };
  _namedGetters.set(name, get);
  try {
    Object.defineProperty(_namedHolder, name, { get, set, configurable: true, enumerable: true });
  } catch (e) { _namedGetters.delete(name); }
}
function _namedUninstall(name) {
  if (!_namedGetters.has(name)) return;
  _namedGetters.delete(name);
  try { delete _namedHolder[name]; } catch (e) {}
}

// ---- (#16) Document named access: document.<name> ----
// Chrome truth (headless probe 2026-11-05, issue #16): supported names come
// from the name attribute of embed/form/img/object — no iframe, never id
// alone (the Rust registry owns the exact rule set). HTMLDocument is
// [LegacyOverrideBuiltIns]: a bearing element shadows PROTOTYPE members
// while real OWN props (location — [LegacyUnforgeable], page assignments)
// win. The exposed face is a plain own VALUE property, so this half stamps
// data props when the registry reports the name touched — the descriptor
// shape matches Chrome exactly.
const _docInstalled = new Set();  // names this file owns on the document
function _docStampResolved(name, m, via) {
  const doc = globalThis.document;
  if (!doc || doc.nodeType !== 9) return;
  const ours = _docInstalled.has(name);
  if (!m.length) {
    if (ours) { _docInstalled.delete(name); try { delete doc[name]; } catch (e) {} }
    return;
  }
  let value;
  if (m.length === 1) {
    value = _wrapEl(+m[0]);
    if (!value) return;
    // An iframe matched via its NAME unboxes to the contentWindow on the
    // document face too (issue #16 probe: document.ifrName === contentWindow).
    value = _namedUnbox(value, via && via[0]);
  } else {
    value = _namedLiveCollection(name, true);
  }
  // Real own slots win: location, page assignments, engine internals keep
  // theirs and no named prop is installed over them (Chrome's resolution).
  if (!ours && Object.prototype.hasOwnProperty.call(doc, name)) return;
  try {
    Object.defineProperty(doc, name, { value, writable: true, enumerable: true, configurable: true });
    _docInstalled.add(name);
  } catch (e) {}
}

// ---- delta consumption: the registry's touched names drive everything ----
// One sync pass per name: window getter installed when resolution is
// non-empty, uninstalled when the last bearer left; the document prop
// re-stamps either way (count shifts flip collection <-> element).
// Batch resolution (Phase 5 刀12): one typed crossing resolves every
// touched name against BOTH registries — the per-name window+document
// string lookups this replaces cost 2 crossings per name, so a 300-id
// innerHTML burst paid 600 round trips. The Rust registry already owns
// the answers; the payload crosses as parallel arrays [mW, viaW, mD, viaD]
// per name, input order.
function _namedSyncBatch(names) {
  const clean = [];
  const seen = new Set();
  for (const n of names) {
    // Array-index names never resolve (spec).
    if (!n || /^\d+$/.test(n) || seen.has(n)) continue;
    seen.add(n);
    clean.push(n);
  }
  if (!clean.length) return;
  const res = _OPS.op_named_resolve_batch(JSON.stringify(clean));
  if (!Array.isArray(res)) return;
  for (let i = 0; i < clean.length; i++) {
    const r = res[i];
    if (!r) continue;
    if ((r[0] || []).length) _namedInstall(clean[i]);
    else _namedUninstall(clean[i]);
    _docStampResolved(clean[i], r[2] || [], r[3] || []);
  }
}
function _namedSyncName(name) {
  _namedSyncBatch([name]);
}
function _namedDelta(nd) {
  if (!Array.isArray(nd) || !nd.length) return;
  _namedSyncBatch(nd);
}
// #48: Chrome resolves bare identifiers and window[id] to id/name elements
// BEFORE any script runs — there is no "first touch" moment. Every Rust
// entry point that runs foreign code — the eval wrapper (runtime.rs
// INLINE_EVAL_JS, agent evaluate + CDP evaluate), callFunctionOn's wrapper,
// and the page script loop (page/scripts.rs) — calls this first. The Rust
// registry primes itself lazily on first use; this pull materializes the
// getter layer for everything the parser tree already bears.
let _namedPrimed = false;
function _namedBoot() {
  if (_namedPrimed) return;
  const doc = globalThis.document;
  if (!doc || doc.nodeType !== 9) return; // retry once a document exists
  _namedPrimed = true;
  try {
    const r = _domParse("named_prime");
    if (r && Array.isArray(r.w)) {
      const all = new Set(r.w);
      if (Array.isArray(r.d)) for (const n of r.d) all.add(n);
      _namedSyncBatch(Array.from(all));
    }
  } catch (e) {}
}

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('_namedBoot', _namedBoot);
  d('_namedDelta', _namedDelta);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
