(function () { // @@SCOPE
// god-file split (Phase 7 batch 5, domcore residual reorg): spec member
// patches on Element/CharacterData prototypes — the ChildNode mutation
// conveniences (before/after/replaceWith/remove aliases), the label/control
// two-way association getters, and the sheet/assignedSlots accessors. All
// runtime prototype patches; cross-module names resolve at call time.

if (!Element.prototype.replaceWith) {
  Element.prototype.replaceWith = function(...nodes) {
    const parent = this.parentNode;
    if (!parent) return;
    for (const n of nodes) {
      // WebIDL (Node or string): non-Node values stringify — jQuery 1.12's
      // domManip feeds raw fragments through here and replaceWith(undefined)
      // must land the text "undefined", not silently drop the node.
      parent.insertBefore(n instanceof Node ? n : document.createTextNode(String(n)), this);
    }
    parent.removeChild(this);
  };
  _markNative(Element.prototype.replaceWith);
}
if (!Element.prototype.before) {
  Element.prototype.before = function(...nodes) {
    const parent = this.parentNode;
    if (!parent) return;
    for (const n of nodes) {
      parent.insertBefore(n instanceof Node ? n : document.createTextNode(String(n)), this);
    }
  };
  _markNative(Element.prototype.before);
}
if (!Element.prototype.after) {
  Element.prototype.after = function(...nodes) {
    const parent = this.parentNode;
    if (!parent) return;
    const ref = this.nextSibling;
    for (const n of nodes) {
      parent.insertBefore(n instanceof Node ? n : document.createTextNode(String(n)), ref);
    }
  };
  _markNative(Element.prototype.after);
}

// ChildNode mixin: also mix before/after/replaceWith/remove into
// CharacterData.prototype (covers Text, Comment, ProcessingInstruction).
// These are the same implementations as Element.prototype — frameworks
// (Svelte 5, Vue, Lit) anchor on Comment/Text nodes and call these methods.
if (!CharacterData.prototype.before) CharacterData.prototype.before = Element.prototype.before;
if (!CharacterData.prototype.after) CharacterData.prototype.after = Element.prototype.after;
if (!CharacterData.prototype.replaceWith) CharacterData.prototype.replaceWith = Element.prototype.replaceWith;
if (!CharacterData.prototype.remove) CharacterData.prototype.remove = Element.prototype.remove;

// `labels` / `control` (obscura#835 lineage): label↔control association is a
// two-way street, and Playwright's getByLabel() reads both directions off the
// page. Per the HTML spec, `el.labels` lists every label whose labeled control
// is el — for-matched AND wrapping — which is exactly what _labeledControl
// resolves in the forward direction, so the reverse is a filter over the
// document's labels. Element wrappers share Element.prototype (see
// _htmlInterface), so both getters live there behind tagName/matchability
// guards instead of on per-interface prototypes; `div.control` reads
// undefined like Chrome's, though `in` diverges (true here) — the shared
// prototype is the price of keeping property patches on one object. Must run
// after `class Element` initializes (TDZ), hence the placement down here.
Object.defineProperty(Element.prototype, 'labels', {
  get() {
    if (!this.matches || !this.matches(_LABELABLE)) return _nodeList([]);
    const out = [];
    const doc = this.ownerDocument || globalThis.document;
    if (doc && doc.querySelectorAll) {
      const all = doc.querySelectorAll('label');
      for (let i = 0; i < all.length; i++) {
        if (_labeledControl(all[i]) === this) out.push(all[i]);
      }
    }
    // Detached trees: the document scan can't see ancestor labels there, so
    // walk up (for-association inside a detached tree stays unlisted —
    // getElementById only resolves the document, same approximation as
    // _labeledControl's for-arm).
    for (let p = this.parentElement; p; p = p.parentElement) {
      if (p.tagName === 'LABEL' && _labeledControl(p) === this && out.indexOf(p) === -1) out.push(p);
    }
    return _nodeList(out);
  },
  configurable: true,
});
Object.defineProperty(Element.prototype, 'control', {
  get() { return this.tagName === 'LABEL' ? _labeledControl(this) : undefined; },
  configurable: true,
});
// HTMLStyleElement.sheet / HTMLLinkElement.sheet (tag-gated, the same
// approximation the control getter uses for LABEL). #121: CKEditor's
// appendStyleText hands `styleEl.sheet` back to page code that reads
// `.ownerNode` on it.
Object.defineProperty(Element.prototype, 'sheet', {
  get() { return _elementSheet(this); },
  configurable: true,
});

Object.defineProperty(Element.prototype, 'assignedSlots', {
  get() {
    const s = +_dom("assigned_slot", this._nid);
    const w = s >= 0 ? _wrap(s) : null;
    return w ? [w] : [];
  },
  configurable: true,
});

// A native shadow root: a real arena node with its own child list (kept out
// of the host's light-tree links — see attach_shadow_root on the Rust side),
// so the inherited nid-based Node methods (innerHTML, appendChild,
// querySelector, ...) operate on the shadow tree directly. Constructed only
// by Element.prototype.attachShadow; there is no public constructor.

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
