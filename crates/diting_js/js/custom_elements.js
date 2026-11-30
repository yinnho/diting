(function () { // @@SCOPE
// god-file split (刀30, custom elements): the CustomElementRegistry class
// (define/get/getName/upgrade/whenDefined, prototype-swap _upgradeElement)
// plus the dynamic upgrade walks — elements appearing AFTER define()
// (createElement+append, innerHTML markup, detached-then-attached subtrees)
// get their constructor + connectedCallback via the insertion hook, and
// removal mirrors it with disconnectedCallback. The singleton install runs
// at load (constructor calls __hideOwn, published by bootstrap which loads
// earlier). Cross-file, all RUNTIME: htmlelem.js's Element constructor reads
// the live __ceUpgradeTarget (mutable let -> a() accessor), domcore.js's
// insertion/removal paths and bootstrap's __prepareInsertedSubtree call the
// walks, the ce_attr plugin module is reached via optional __diting_ce*
// members. Order-free; auto-published.
// --- dynamic custom element upgrades (obscura #993 lineage) ------------
// define() only sweeps elements already in the document at definition time.
// Elements that appear LATER — document.createElement + append, markup set
// through innerHTML, subtrees built detached then attached — were never
// upgraded: the constructor never ran and connectedCallback never fired.
// That is exactly how craigslist's search shell hydrates (it defines
// <cl-search-result> at boot, then createElement's one per result inside
// the fetch callback), and any data-driven web-component render path hits
// the same hole. The walk rides the insertion hook that dynamic scripts
// already use, and is gated on a non-empty registry so pages defining no
// custom elements pay one boolean check.
function __customRegistry() {
  return (typeof customElements !== 'undefined' && customElements._registry) ? customElements._registry : null;
}
// The element a registry upgrade is currently running a constructor against.
// HTMLElement's constructor reads it (bootstrap tail): returning that element
// from the base constructor makes it the `this` of every derived constructor
// up the chain — native classes and Babel's _callSuper both honor a base
// constructor returning an object — so author field initializers land on the
// live element instead of dying on the old `cls.call(el)` (which throws for
// any real class: ES classes refuse .call, Babel's _classCallCheck refuses a
// foreign this). Save/restore, not clear: a constructor that appends another
// custom element triggers a nested upgrade that must restore ours.
let __ceUpgradeTarget = null;
// attributeChangedCallback capture/dispatch lives in the ce_attr platform
// module (define/_upgradeElement/writers call in via the __diting_ce* faces).
function __upgradeCustomElementsIn(root, includeRoot, scan) {
  const reg = __customRegistry();
  if (!reg || !reg.size || !root) return;
  // Scan path: the insertion op already walked the subtree preorder — the
  // element list rides the same crossing, so the per-level childNodes
  // reads the queue walk below pays are unnecessary. Children a constructor
  // appends mid-upgrade arrive through their own insertion hook.
  const scanReactions = scan && scan.ce;
  if (scan && Array.isArray(scanReactions)) {
    // Rust emits reaction records preorder as [nid, kind]: u=upgrade,
    // c=connect for an already-upgraded element. JS remains only the v8
    // face that resolves the author constructor and invokes callbacks.
    for (const reaction of scanReactions) {
      const nid = Array.isArray(reaction) ? reaction[0] : reaction;
      const kind = Array.isArray(reaction) ? reaction[1] : null;
      if (!includeRoot && +nid === root._nid) continue;
      const el = _wrapEl(+nid);
      if (!el) continue;
      const cls = reg.get(el.localName);
      if (!cls) continue;
      const st = _ceGet(el._nid);
      if (!st[0] && kind !== 'c') {
        customElements._upgradeElement(el, cls);
      } else if (st[0] && !st[1] && el.isConnected) {
        // Connected STATE is tracked whether or not the class defines
        // connectedCallback — the disconnect half keys off this flag.
        _ceSet(el._nid, true, true);
        if (typeof el.connectedCallback === 'function') {
          try { el.connectedCallback(); } catch (e) {}
        }
      }
    }
    return;
  }
  const queue = [];
  if (includeRoot) {
    queue.push(root);
  } else if (root.nodeType === 1 || root.nodeType === 11) {
    const kids = root.childNodes;
    for (let i = 0; i < kids.length; i++) queue.push(kids[i]);
  }
  // Cursor walk instead of recursion: hydration bursts insert deep markup
  // and the JS stack must not be the depth limit (cloneNode uses the same
  // posture). Children enqueue before an element's own callbacks run, so
  // upgrades land in tree order; children an upgrade itself appends arrive
  // through their own appendChild hook and re-visit idempotently here.
  for (let i = 0; i < queue.length; i++) {
    const el = queue[i];
    const kids = el.childNodes;
    for (let j = 0; j < kids.length; j++) queue.push(kids[j]);
    if (el.nodeType !== 1) continue;
    const cls = reg.get(el.localName);
    if (!cls) continue;
    const st = _ceGet(el._nid);
    if (!st[0]) {
      // In-document: _upgradeElement fires connectedCallback itself.
      customElements._upgradeElement(el, cls);
    } else if (!st[1] && el.isConnected) {
      _ceSet(el._nid, true, true);
      if (typeof el.connectedCallback === 'function') {
        try { el.connectedCallback(); } catch (e) {}
      }
    }
  }
}
// A move within or out of the document is a spec remove+insert pair: the
// subtree's connected elements disconnect BEFORE the insertion side
// reconnects them. The scan's mc flag is the pre-move connectivity verdict
// the Rust op captured before mutating — without it the move was atomic
// and the removal reactions never ran at all.
function __disconnectMovedElements(scan) {
  const reactions = scan && Array.isArray(scan.dce) ? scan.dce : scan && scan.e;
  if (!scan || !scan.mc || !Array.isArray(reactions)) return;
  const reg = __customRegistry();
  if (!reg || !reg.size) return;
  for (const reaction of reactions) {
    const nid = Array.isArray(reaction) ? reaction[0] : reaction;
    const el = _wrapEl(+nid);
    if (!el || !_ceNameRegistered(el) || !_ceConnected(el)) continue;
    _ceSetConnected(el, false);
    if (typeof el.disconnectedCallback === 'function') {
      try { el.disconnectedCallback(); } catch (e) {}
    }
  }
}
// Removal is the mirror: upgraded elements leaving the document get
// disconnectedCallback and drop their connection flag, so a later
// re-insertion fires connectedCallback again (Chrome's connect/disconnect
// cycle — move/reshuffle logic in lit-style frameworks depends on it).
function __disconnectCustomElementsIn(root, scanOk) {
  const reg = __customRegistry();
  if (!reg || !reg.size || !root) return;
  // Scan path: the removal op already listed every element nid preorder —
  // iterate it instead of paying a childNodes crossing per tree level.
  const scanReactions = scanOk && scanOk.ce;
  if (scanOk && Array.isArray(scanReactions)) {
    for (const reaction of scanReactions) {
      const nid = Array.isArray(reaction) ? reaction[0] : reaction;
      const el = _wrapEl(+nid);
      if (!el || el.nodeType !== 1 || !_ceNameRegistered(el) || !_ceConnected(el)) continue;
      _ceSetConnected(el, false);
      if (typeof el.disconnectedCallback === 'function') {
        try { el.disconnectedCallback(); } catch (e) {}
      }
    }
    return;
  }
  const queue = [root];
  for (let i = 0; i < queue.length; i++) {
    const el = queue[i];
    const kids = el.childNodes;
    for (let j = 0; j < kids.length; j++) queue.push(kids[j]);
    if (el.nodeType !== 1 || !_ceNameRegistered(el) || !_ceConnected(el)) continue;
    _ceSetConnected(el, false);
    if (typeof el.disconnectedCallback === 'function') {
      try { el.disconnectedCallback(); } catch (e) {}
    }
  }
}

// --- CE state channel (Phase 2 刀1) ---
// Upgrade/connection state lives in Rust keyed by nid — never on the
// wrapper. Expandos were the dual-object-model sync debt: a stale cached
// wrapper could resurrect dead state onto a recycled nid. The op pair is
// cheap because only elements whose localName matches a registered CE
// ever query — ordinary elements never cross.
function _ceGet(nid) {
  const r = _domParse("ce_query", String(nid));
  return (r && r[0]) || [false, false];
}
function _ceSet(nid, up, conn, rid) {
  _dom("ce_mark", nid, (up ? "1" : "0") + "\0" + (conn ? "1" : "0") + (rid ? "\0" + rid : ""));
}
function _ceNameRegistered(el) {
  const reg = __customRegistry();
  return !!(reg && reg.size && reg.has(el.localName));
}
function _ceUpgraded(el) { return _ceGet(el._nid)[0]; }
function _ceConnected(el) { return _ceGet(el._nid)[1]; }
function _ceSetConnected(el, conn) {
  const s = _ceGet(el._nid);
  _ceSet(el._nid, s[0], conn);
}
// rid -> registry object bridge. The association a node carries lives in
// Rust as pure data (the rid); the objects never leave JS, so resolving a
// rid back to its registry happens here. Every rid in the tree was minted
// through this function, which is what keeps the map complete.
const _ceRegObjects = new Map();
function _ceRegistryId(reg) {
  if (reg && !reg._ceRid) {
    const rid = +_dom("ce_registry_alloc");
    __def(reg, '_ceRid', rid);
    _ceRegObjects.set(rid, reg);
  }
  return reg && reg._ceRid;
}
function _ceSetUpgraded(el, reg) {
  const s = _ceGet(el._nid);
  _ceSet(el._nid, true, s[1], reg && _ceRegistryId(reg));
}

// --- registry class ---
function _isConstructorCE(v) {
  if (typeof v !== 'function') return false;
  try { Reflect.construct(function () {}, [], v); return true; } catch (e) { return false; }
}
const _CE_RESERVED = new Set(['annotation-xml', 'color-profile', 'font-face', 'font-face-src', 'font-face-uri', 'font-face-format', 'font-face-name', 'missing-glyph']);
function _isValidCustomElementName(name) {
  if (typeof name !== 'string' || _CE_RESERVED.has(name)) return false;
  // PotentialCustomElementName (approx): lowercase start, a hyphen, no uppercase.
  return /^[a-z][a-z0-9._\u00b7\u00c0-\uffff-]*-[a-z0-9._\u00b7\u00c0-\uffff-]*$/.test(name);
}
class CustomElementRegistry {
  constructor() { this._registry = new Map(); this._byCtor = new Map(); this._whenDefinedResolvers = new Map(); this._defining = false;  __hideOwn(this);}
  define(name, cls, opts) {
    if (!_isConstructorCE(cls)) throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': parameter 2 is not a constructor.");
    if (!_isValidCustomElementName(name)) throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': \"" + name + "\" is not a valid custom element name", "SyntaxError");
    if (this._defining) throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': operation is not supported while a definition is in progress", "NotSupportedError");
    if (this._registry.has(name)) throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': the name \"" + name + "\" has already been used with this registry", "NotSupportedError");
    if (this._byCtor.has(cls)) throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': the constructor has already been used with this registry", "NotSupportedError");
    this._defining = true;
    try {
      // attributeChangedCallback + observedAttributes are read once, here, by
      // the ce_attr platform module (a later prototype patch is never called;
      // errors reading them abort the define, as in Chrome).
      const observed = globalThis.__diting_ceCapture?.(cls) || [];
      _dom("ce_define_observed", _ceRegistryId(this), name + "\0" + observed.join("\0"));
      this._byCtor.set(cls, name); this._defineInner(name, cls, opts);
    } finally { this._defining = false; }
  }
  _defineInner(name, cls, opts) {
    this._registry.set(name, cls);
    // Upgrade existing matching elements: instantiate the class on each,
    // fire connectedCallback if the element is in the document. Without
    // this, lit / MusicKit / Polymer components never wire up their
    // shadow DOM or render, leaving heavy chunks of YouTube,
    // music.apple.com, and any web-component site as empty shells.
    try {
      const matches = globalThis.document?.querySelectorAll(name) || [];
      for (const el of matches) this._upgradeElement(el, cls);
    } catch (e) {}
    const resolvers = this._whenDefinedResolvers.get(name);
    if (resolvers) {
      for (const r of resolvers) r(cls);
      this._whenDefinedResolvers.delete(name);
    }
  }
  _upgradeElement(el, cls) {
    if (_ceUpgraded(el)) return;
    _ceSetUpgraded(el, this);
    try {
      // Swap the prototype instead of copying prototype methods onto the
      // instance: the wrapper is per-nid cached (same node, same instance
      // forever), so one swap upgrades every later lookup too, and methods
      // stay on the prototype where author code (and instanceof) expects
      // them. cls.prototype chains to HTMLElement.prototype, so the engine
      // levels below stay reachable.
      Object.setPrototypeOf(el, cls.prototype);
      // Run the author's constructor against the live element. Reflect
      // construct drives the real [[Construct]] path (cls.call is dead for
      // classes), and the base HTMLElement constructor sees
      // __ceUpgradeTarget and returns this element, which rebinds `this`
      // for the rest of the chain — constructor field initializers
      // (attachShadow, reactive stores, event wiring) land on the element.
      const prev = __ceUpgradeTarget;
      __ceUpgradeTarget = el;
      try { Reflect.construct(cls, []); } catch (e) {}
      finally { __ceUpgradeTarget = prev; }
      // Upgrade reactions: one attributeChangedCallback(name, null, value)
      // per observed attribute already present, before connectedCallback
      // (Chrome probe: ctor, acc name, acc url, conn). Rust enumerates the
      // attribute list lazily — after the constructor, since constructor
      // code can add or remove attributes — and hit-tests the upgrading
      // registry's captured observed list; JS only invokes the author
      // callbacks in order through the trusted drain face.
      const upAttrs = _domParse("ce_upgrade_attrs", String(el._nid));
      if (Array.isArray(upAttrs)) {
        for (const ua of upAttrs) {
          globalThis.__diting_ceAttrInvoke?.(el, ua[0], ua[1], ua[2], ua[3]);
        }
      }
      if (el.isConnected) {
        // Mark the connection so the insertion/removal walks can cycle it —
        // the state bit is independent of the callback existing (Chrome
        // fires disconnectedCallback for connect-callback-less classes too).
        _ceSet(el._nid, true, true);
        if (typeof el.connectedCallback === 'function') {
          try { el.connectedCallback(); } catch (e) {}
        }
      } else {
        _ceSetUpgraded(el, this);
      }
    } catch (e) {}
  }
  get(name) { return this._registry.get(name); }
  getName(cls) {
    if (!_isConstructorCE(cls)) throw new TypeError("Failed to execute 'getName' on 'CustomElementRegistry': parameter 1 is not a constructor.");
    return this._byCtor.has(cls) ? this._byCtor.get(cls) : null;
  }
  whenDefined(name) {
    if (!_isValidCustomElementName(name)) return Promise.reject(new DOMException("Failed to execute 'whenDefined' on 'CustomElementRegistry': \"" + name + "\" is not a valid custom element name", "SyntaxError"));
    const cls = this._registry.get(name);
    if (cls) return Promise.resolve(cls);
    return new Promise((resolve) => {
      const list = this._whenDefinedResolvers.get(name) || [];
      list.push(resolve);
      this._whenDefinedResolvers.set(name, list);
    });
  }
  upgrade(root) {
    if (!root || !root.querySelectorAll) return;
    for (const [name, cls] of this._registry.entries()) {
      const matches = root.querySelectorAll(name);
      for (const el of matches) this._upgradeElement(el, cls);
    }
  }
}
// Node -> registry association is Rust state keyed by nid (Phase 2 刀4):
// absent means "the window registry", an explicit null is stored (as rid 0)
// so initialize() can tell "not yet set" from customElements (Chrome 157).
// The wrapper-keyed WeakMap was the same dual-object-model debt as the
// upgrade expandos — a stale wrapper could carry a dead binding.
// Zero-bind fast path: the Rust table is written exclusively through the
// ce_bind op below, so until the first bind ever happens every possible
// query answer is "absent — the window registry" and the crossing can be
// skipped outright. createElement pays this query per mint, which made the
// common no-custom-elements page carry a string round trip per node. Once
// any bind lands the flag flips and every query crosses conservatively —
// correctness never depends on the flag, only the fast path's precondition.
let __ceBindsEver = false;
function __diting_ceGet(node) {
  const nid = node && node._nid;
  if (nid == null) return globalThis.customElements;
  if (!__ceBindsEver) return globalThis.customElements;
  const r = +_dom("ce_bind_query", nid);
  if (r < 0) return globalThis.customElements;
  if (r === 0) return null;
  return _ceRegObjects.get(r) || null;
}
function __diting_ceBind(node, reg) {
  const nid = node && node._nid;
  if (nid == null) return;
  __ceBindsEver = true;
  _dom("ce_bind", nid, reg == null ? "0" : String(_ceRegistryId(reg)));
}
function __ceOption(options, fn, iface, dict) {
  if (options == null) return undefined;
  if (typeof options !== 'object') {
    throw new TypeError("Failed to execute '" + fn + "' on '" + iface + "': The provided value is not of type '" + dict + "'.");
  }
  if (!Object.prototype.hasOwnProperty.call(options, 'customElementRegistry')) return undefined;
  const v = options.customElementRegistry;
  if (v === null || v instanceof CustomElementRegistry) return v;
  throw new TypeError("Failed to execute '" + fn + "' on '" + iface + "': Failed to read the 'customElementRegistry' property from '" + dict + "': Failed to convert value to 'CustomElementRegistry'.");
}
function __ceUpgradeFrom(el, reg, name) {
  if (!el || !reg || !reg._registry) return;
  const cls = reg._registry.get(String(name).toLowerCase());
  if (cls && !_ceUpgraded(el)) reg._upgradeElement(el, cls);
}
// Chrome 157 initialize: fill registries that are still null, then upgrade
// those elements against this registry. A registry that is already set
// (including the window one) is left alone.
function __ceInitialize(reg, root) {
  if (root === null || root === undefined || typeof root !== 'object' || typeof root.nodeType !== 'number') {
    throw new TypeError("Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.");
  }
  const fill = (node) => {
    if (!node) return;
    const isDoc = node.nodeType === 9;
    const isShadow = typeof ShadowRoot === 'function' && node instanceof ShadowRoot;
    const isEl = node.nodeType === 1;
    if ((isDoc || isShadow || isEl) && +_dom("ce_bind_query", node._nid) === 0) {
      __diting_ceBind(node, reg);
      if (isEl) __ceUpgradeFrom(node, reg, node.localName);
    }
  };
  fill(root);
  if (typeof root.querySelectorAll === 'function') {
    for (const el of root.querySelectorAll('*')) fill(el);
  }
}
Object.defineProperty(CustomElementRegistry.prototype, 'initialize', {
  value: function initialize(root) { return __ceInitialize(this, root); },
  writable: true, enumerable: true, configurable: true,
});
globalThis.CustomElementRegistry = CustomElementRegistry;
globalThis.customElements = new CustomElementRegistry();
{
  const get = function () {
    if (this == null) throw new TypeError('Illegal invocation');
    return __diting_ceGet(this);
  };
  Object.defineProperty(get, 'name', { value: 'get customElementRegistry', configurable: true });
  if (typeof _markNative === 'function') _markNative(get);
  for (const P of [Document.prototype, Element.prototype, typeof ShadowRoot === 'function' ? ShadowRoot.prototype : null]) {
    if (P && !Object.prototype.hasOwnProperty.call(P, 'customElementRegistry')) {
      Object.defineProperty(P, 'customElementRegistry', { get, enumerable: true, configurable: true });
    }
  }
  const origCreate = Document.prototype.createElement;
  Document.prototype.createElement = function createElement(t, options) {
    const chosen = __ceOption(options, 'createElement', 'Document', 'ElementCreationOptions');
    const el = origCreate.call(this, t);
    // Chrome runs a registered custom element's constructor during
    // createElement — the element is born upgraded, detached, so
    // connectedCallback waits for insertion (obscura #993 lineage). The
    // registry comes from the creation options when present, otherwise from
    // the document doing the creating; detached documents carry null.
    const inherited = chosen !== undefined ? chosen : __diting_ceGet(this);
    if (chosen !== undefined || inherited !== globalThis.customElements) __diting_ceBind(el, inherited);
    if (inherited) __ceUpgradeFrom(el, inherited, t);
    return el;
  };
  Object.defineProperty(Document.prototype.createElement, 'length', { value: 1, configurable: true });
  if (typeof _markNative === 'function') _markNative(Document.prototype.createElement);
  const origNS = Document.prototype.createElementNS;
  Document.prototype.createElementNS = function createElementNS(ns, t, options) {
    const chosen = __ceOption(options, 'createElementNS', 'Document', 'ElementCreationOptions');
    const el = origNS.call(this, ns, t);
    const inherited = chosen !== undefined ? chosen : __diting_ceGet(this);
    if (chosen !== undefined || inherited !== globalThis.customElements) __diting_ceBind(el, inherited);
    if (inherited && String(ns ?? '') === 'http://www.w3.org/1999/xhtml') __ceUpgradeFrom(el, inherited, t);
    return el;
  };
  Object.defineProperty(Document.prototype.createElementNS, 'length', { value: 2, configurable: true });
  if (typeof _markNative === 'function') _markNative(Document.prototype.createElementNS);
  const origShadow = Element.prototype.attachShadow;
  Element.prototype.attachShadow = function attachShadow(opts) {
    const chosen = __ceOption(opts, 'attachShadow', 'Element', 'ShadowRootInit');
    const sr = origShadow.call(this, opts);
    if (chosen !== undefined) __diting_ceBind(sr, chosen);
    return sr;
  };
  if (typeof _markNative === 'function') _markNative(Element.prototype.attachShadow);
}

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  a('__ceUpgradeTarget', () => __ceUpgradeTarget, (v) => { __ceUpgradeTarget = v; });
  d('__disconnectCustomElementsIn', __disconnectCustomElementsIn);
  d('__disconnectMovedElements', __disconnectMovedElements);
  d('__diting_ceBind', __diting_ceBind);
  d('__upgradeCustomElementsIn', __upgradeCustomElementsIn);
  d('_ceSetUpgraded', _ceSetUpgraded);
  d('_ceUpgraded', _ceUpgraded);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
