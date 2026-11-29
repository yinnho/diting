//! module: ce_attr
//! layer: L2
//! exposes: __diting_ceCapture, __diting_ceAttrInvoke, __diting_ceUpgradeReactions
//! requires-load: -
//! requires-call: legacy:_ceUpgraded

// Custom-element attribute reactions (2026-11-03). The registry in bootstrap.js
// never called attributeChangedCallback: not on upgrade, not for parser-created
// elements, not on setAttribute. micro-app reads its app name and url through
// it, so <micro-app name url> never started and the WeChat store goods pages
// stayed blank. The machinery lives here; bootstrap keeps thin call-ins in the
// same shape as __diting_cloneAttrNs (attributes): define() captures callback +
// observedAttributes ONCE via __diting_ceCapture (HTML "define" steps - a
// callback patched onto the prototype later is never called, a getter or plain
// static field both count, errors reading them abort the define), _upgradeElement
// fires one reaction per observed attribute already present via
// __diting_ceUpgradeReactions (before connectedCallback). Attribute writes now
// produce their reaction records in the Rust attribute ops; this module's
// remaining write-side face is only the trusted callback invocation. Chrome
// fires on every set, same value included, and not for removing an absent
// attribute — Rust owns both rules. Classes land in the map only when they
// observe at least one name.

const defs = new Map();  // class -> { acc, observed:Set }

P.expose('__diting_ceCapture', function (cls) {
  const acc = cls.prototype.attributeChangedCallback;
  if (acc !== undefined && typeof acc !== 'function') throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The \"attributeChangedCallback\" property of the provided constructor's prototype is not a function.");
  let observed = null;
  if (acc !== undefined) {
    const oa = cls.observedAttributes;
    if (oa !== undefined) observed = new Set(Array.from(oa, String));
  }
  if (observed && observed.size) defs.set(cls, { acc, observed });
  return observed ? Array.from(observed) : [];
});

// Trusted drain face for Rust-produced attribute reactions. The hit test
// already happened in the engine against the upgrading registry's captured
// observed list; here we only recover the author callback from the exact
// prototype the upgrade installed and invoke it.
P.expose('__diting_ceAttrInvoke', function (el, name, oldValue, newValue, ns) {
  if (!defs.size || !_ceUpgraded(el)) return;
  const proto = Object.getPrototypeOf(el);
  for (const [cls, def] of defs) {
    if (cls.prototype !== proto || !def.observed.has(name)) continue;
    try { def.acc.call(el, name, oldValue, newValue, ns == null || ns === '' ? null : String(ns)); } catch (e) {}
    return;
  }
});

P.expose('__diting_ceUpgradeReactions', function (el, cls) {
  const def = defs.get(cls);
  if (!def) return;
  for (const at of Array.from(el.attributes)) {
    const n = at.localName || at.name;
    if (def.observed.has(n)) { try { def.acc.call(el, n, null, at.value, at.namespaceURI || null); } catch (e) {} }
  }
});

if (globalThis.__diting_hide_list && typeof globalThis.__diting_hide_list.push === 'function') {
  globalThis.__diting_hide_list.push('__diting_ceCapture', '__diting_ceAttrInvoke', '__diting_ceUpgradeReactions');
}
