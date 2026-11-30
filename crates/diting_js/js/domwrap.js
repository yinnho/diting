(function () { // @@SCOPE
// god-file split (Phase 7 batch 7): wrapper birth/identity machinery — the
// wrapper cache, per-tag interface routing tables, node-type dispatch, and
// the lazy document singleton. No prototype is patched here; every DOM class
// name is read inside a function body at call time, so this extraction is
// dependency-ratchet flat. The cache is published for wrap_lifetime.js, the
// tag maps for htmlelem.js, and the wrappers for the DOM/serializer callers.
const _cache = new Map();
// Published once for wrap_lifetime.js (the GC machinery reads it at call
// time); the hot paths here keep closure access.
try { Object.defineProperty(globalThis, '_cacheRef', { value: _cache, writable: false, enumerable: false, configurable: true }); } catch (e) {}
// (#27) per-tag interface routing: a div wraps as HTMLDivElement (its OWN
// prototype, not Element's), an unknown tag as HTMLElement — so
// constructor.name and instanceof read like Chrome, and a patch on
// HTMLDivElement.prototype reaches divs but never spans. The registry is
// filled by htmlelem.js's _htmlInterface; until bootstrap reaches that block
// the callers fall back to Element exactly like before.
const _tagInterfaces = new Map();
Object.defineProperty(globalThis, '__diting_htmlTagMap', { value: _tagInterfaces, writable: true, enumerable: false, configurable: true });
// (#28) SVG local names → interface, keyed by the EXACT local name (Rust
// keeps XML-namespace tags in source case), so SVG <a> and HTML <A> never
// collide — the HTML table above is only consulted for uppercase tags.
const _svgTagInterfaces = new Map();
Object.defineProperty(globalThis, '__diting_svgTagMap', { value: _svgTagInterfaces, writable: true, enumerable: false, configurable: true });
function _elementClassFor(nid) {
  const tag = _OPS.op_tag_name(nid);
  if (tag === "FORM" && globalThis.__diting_domNative && globalThis.__diting_domNative.HTMLFormElement) return globalThis.__diting_domNative.HTMLFormElement;
  // Lowercase tag_name means a non-HTML namespace.
  if (typeof tag === "string" && tag && tag[0] === tag[0].toLowerCase()) {
    const ns = _domParse("namespace_uri", nid);
    if (ns === "http://www.w3.org/2000/svg") {
      return _svgTagInterfaces.get(tag) || (globalThis.__diting_domNative && globalThis.__diting_domNative.SVGElement) || Element;
    }
    if (ns === "http://www.w3.org/1998/Math/MathML" && globalThis.__diting_mathElementClass) return globalThis.__diting_mathElementClass();
    return (globalThis.__diting_domNative && globalThis.__diting_domNative.HTMLElement) || Element;
  }
  const C = typeof tag === "string" ? _tagInterfaces.get(tag.toLowerCase()) : null;
  if (C) return C;
  // #184: the bootstrap-time class, never the page-mutable global — a
  // polyfill's HTMLElement shim would otherwise swallow the nid.
  return (globalThis.__diting_domNative && globalThis.__diting_domNative.HTMLElement) || Element;
}
function _wrap(nid) {
  if (nid < 0 || nid === null || nid === undefined || isNaN(nid)) return null;
  { const hit = _cacheLive(nid); if (hit) return hit; }
  const t = _OPS.op_node_type(nid);
  let n;
  if (t === 1) { const C = _elementClassFor(nid); n = new C(nid); if (globalThis.__diting_domNative && C === globalThis.__diting_domNative.HTMLFormElement) n = new Proxy(n, _formNamedProxy); }
  else if (t === 3) n = new Text(nid);
  else if (t === 8) n = new Comment(nid);
  else if (t === 9) n = new HTMLDocument(nid);
  else n = t === 7 ? new ProcessingInstruction(nid, _OPS.op_node_name(nid) || "") : new Node(nid);
  return _wrapBirth(nid, n);
}
function _wrapEl(nid) {
  if (nid < 0 || nid === null || nid === undefined || isNaN(nid)) return null;
  { const hit = _cacheLive(nid); if (hit) return hit; }
  const C = _elementClassFor(nid);
  const el = new C(nid);
  // The cache holds the form's Proxy (not the raw wrapper) so identity is
  // stable across every lookup path.
  const n = (globalThis.__diting_domNative && C === globalThis.__diting_domNative.HTMLFormElement) ? new Proxy(el, _formNamedProxy) : el;
  return _wrapBirth(nid, n);
}

globalThis._wrap = _wrap;
// `document` is a lazy accessor: at snapshot/bootstrap time there is no DOM
// yet (ObscuraState.dom is None until Page::init_js calls set_dom after the
// runtime constructor ran __diting_init), so the document node id cannot be
// resolved eagerly. Resolving on first access also guarantees identity: the
// global document IS `_wrap(documentNid)` — the same cached instance that
// parentNode bubbling reaches. A separate `new Document(...)` here meant
// React's delegated listeners (attached to the global `document`) lived on a
// different object than the bubble target, so submit/click handlers never ran.
let _documentInstance = null;
Object.defineProperty(globalThis, 'document', {
  configurable: true,
  enumerable: true,
  get() {
    if (_documentInstance) return _documentInstance;
    try {
      const nid = +_dom("document_node_id"); // NaN while no DOM is attached
      if (isNaN(nid) || nid < 0) return null;
      _documentInstance = _wrap(nid);
      // Chrome: Document.location is [LegacyUnforgeable] - an OWN, non-configurable accessor of the document instance
      // (not a prototype member). The class accessor stays as the fallback for other Document wrappers.
      try {
        const ld = globalThis.__diting_docLocDesc || Object.getOwnPropertyDescriptor(Document.prototype, 'location');
        if (ld && !Object.prototype.hasOwnProperty.call(_documentInstance, 'location')) Object.defineProperty(_documentInstance, 'location', { get: ld.get, set: ld.set, enumerable: true, configurable: false });
      } catch (e) {}
      // First touch of `document` is also the moment the parser-built tree
      // becomes reachable (#48): prime the named-getter layer from the Rust
      // registry. Later changes all flow through mutation deltas.
      try { _namedBoot(); } catch (e) {}
    } catch (e) {
      return null; // ops unavailable during snapshot construction
    }
    return _documentInstance;
  },
  set(v) { _documentInstance = v; },
});


// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('_cache', _cache);
  d('_elementClassFor', _elementClassFor);
  d('_tagInterfaces', _tagInterfaces);
  d('_wrap', _wrap);
  d('_wrapEl', _wrapEl);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
