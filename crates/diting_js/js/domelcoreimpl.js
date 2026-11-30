(function () { // @@SCOPE
"use strict";
// god-file split (Phase 7 E5): Element serialization/attribute/query/insertion
// implementation bodies. Strict like class methods; domcore keeps ordered shells.

function __ditingElGetLocalName() {
    // tagName is an op call and the tag never changes, so cache the localName.
    // This keeps the new <a>/<area> href getters (which read localName) and
    // every other localName consumer off the op path. HTML lowercases; the op
    // reports ns=html tags ALWAYS uppercased and XML-namespace tags in source
    // case, so a lowercase first letter already means non-HTML (svg
    // linearGradient must not fold, #28).
    if (this._lname !== undefined) return this._lname;
    const t = this.tagName || "";
    const ln = t && t[0] === t[0].toLowerCase() ? t : t.toLowerCase();
    if (ln) this._lname = ln;
    return ln;
  }

function __ditingElGetNamespaceURI() {
    // The tree carries the true per-node namespace (namespace_uri): parsed
    // SVG children inherit theirs, create_element records what was asked.
    // Legacy mirror: DOMParser's XML builder and old createElementNS set _ns
    // as an own prop, where "" maps to the null namespace per spec — keep
    // honoring it so those paths stay exact, then fall back to the tree.
    if (this._ns !== undefined) return this._ns === "" ? null : this._ns;
    const ns = _OPS.op_namespace_uri(this._nid);
    if (typeof ns === "string") return ns === "" ? null : ns;
    return "http://www.w3.org/1999/xhtml";
  }

function __ditingElSetInnerHTML(v) {
    if (this.localName === 'template') {
      // 刀57: the fragment prototype no longer carries an innerHTML setter
      // (Chrome truth), so parse straight through the op instead of writing
      // `content.innerHTML` — that would now be a plain no-parse expando.
      _dom("set_inner_html", this.content._nid, String(v ?? ""));
      return;
    }
    // Capture the children that are about to be replaced so we can deliver
    // them as `removedNodes` in the MutationObserver record. Without this,
    // libraries that mutate via `innerHTML =` (jQuery's `.html(s)`, React
    // `dangerouslySetInnerHTML`, vue-style content swaps) silently bypass
    // every MutationObserver subscriber and downstream hydration / polling
    // logic stalls.
    let oldChildren = [];
    let newChildren = [];
    if (globalThis.__moCount) {
      oldChildren = _OPS.op_child_nodes(this._nid) || [];
    }
    // (#48 + #16) The registry strips the wiped subtree's membership and
    // registers the replacement inside the op itself (Phase 1) — the
    // response carries the touched-name delta. Dead-nid aliasing cannot
    // occur: membership is re-evaluated against live nids in Rust before
    // the recycler can mint anything.
    const __ndr = _domParse("set_inner_html", this._nid, String(v ?? ""));
    if (__ndr && Array.isArray(__ndr.nd)) _namedDelta(__ndr.nd);
    // The insertion side rides the same scan op: one crossing lists every
    // script/link/style/iframe/bearer the markup built, instead of a scoped
    // querySelectorAll per family.
    const scan = _scanSubtree(this._nid);
    const scanOk = scan && Array.isArray(scan.s) ? scan : null;
    const inDoc = _nodeInDocument(this);
    // Detached markup upgrades too (Chrome: constructor + attribute
    // reactions at innerHTML time, connectedCallback waits for insertion).
    if (!inDoc) __upgradeCustomElementsIn(this, false, scanOk);
    if (inDoc) {
      _registerIframesIn(this, scanOk);
      // Custom elements instanced by the markup upgrade as it enters the
      // document — scripts among the new children stay inert (the
      // already-started flag), elements do not (Chrome upgrades innerHTML
      // custom elements synchronously).
      __upgradeCustomElementsIn(this, false, scanOk);
      // Stylesheets arriving through innerHTML-connected markup load like
      // any other (the replaced children are new nodes — scripts among them
      // stay inert per the already-started flag, sheets do not).
      __prepareInsertedStylesheetLinksIn(this, true, scanOk ? scanOk.l : undefined);
      __prepareInsertedStylesIn(this, true, scanOk ? scanOk.y : undefined);
      // Markup-level animations start when the markup enters the document.
      _scheduleAnimationCheck(this, true);
    }
    if (globalThis.__moCount) {
      newChildren = _OPS.op_child_nodes(this._nid) || [];
      globalThis.__notifyMutation('childList', this._nid, newChildren, oldChildren);
    }
  }

function __ditingElGetInnerText() {
    try {
      // A visibility:hidden root deliberately keeps the walk (the WeChat
      // fetch contract reads #js_content's innerText while the container is
      // still visibility:hidden SSR-pending — v0.3.1 P1-3); only display:none
      // / detachment are "not being rendered".
      const rootDisp = _innerTextDisplay(this);
      if (rootDisp === 'none') return this.textContent;
      if (!_nodeInDocument(this)) return this.textContent;
      // Seed the walk's context from the element's OWN declarations (批240):
      // reading innerText on the element carrying text-transform must reflect
      // it — a children-only walk never saw the declaration on the very
      // element innerText was read from. Deliberately NOT walking the
      // element itself as a node: the WeChat fetch contract reads
      // #js_content's innerText while the container is still
      // visibility:hidden (SSR-pending), and the container's own hiddenness
      // must not suppress that read (v0.3.1 P1-3).
      const cs = _itCascade(this);
      let tt0 = cs && typeof cs['text-transform'] === 'string' ? cs['text-transform'] : null;
      if (tt0 == null) tt0 = (this.style && this.style.textTransform) || null;
      let ws = cs && typeof cs['white-space'] === 'string' ? cs['white-space'] : '';
      if (!ws) ws = (this.style && this.style.whiteSpace) || '';
      const st = { hidden: false, pre: false };
      if (tt0) st.tt = tt0;
      if (_IT_PRE_TAGS.has(this.localName) || ws.startsWith('pre') || ws === 'break-spaces') st.pre = true;
      const out = [];
      const kids = this.childNodes;
      for (let i = 0; i < kids.length; i++) {
        _innerTextCollect(kids[i], out, st);
      }
      if (!out.length) return '';
      let s = '';
      for (const p of out) s += p.s;
      // Outer trim, except where a pre-formatted piece owns the edge —
      // Chromium keeps pre spacing even at the element boundary.
      if (!out[0].pre) s = s.replace(/^[ \t\r\n]+/, '');
      if (!out[out.length - 1].pre) s = s.replace(/[ \t\r\n]+$/, '');
      return s;
    } catch (e) {
      return this.textContent;
    }
  }

function __ditingElGetChildren() {
    const ids = _OPS.op_element_children(this._nid) || [];
    return __diting_mkCollection(ids.map(_wrapEl).filter(Boolean));
  }

function __ditingElGetContent() {
    // <template>.content is a DocumentFragment; <meta>.content reflects
    // the content attribute (read/write per spec). Next.js' next/head
    // iterates <meta> tags and sets .content during hydration, which
    // threw with the previous getter-only stub and put React into an
    // infinite retry loop (issue #210).
    const tag = this.localName;
    if (tag === 'template') {
      // Back the fragment with the node's real template contents.
      // The parser stores template children in a separate contents document
      // instead of under the element, so without this the getter handed back a
      // fabricated empty fragment and the parsed markup was unreachable.
      // `template_contents` allocates one on demand for created templates.
      const nid = +_dom("template_contents", this._nid);
      if (nid >= 0) {
        // Cache by node id so `.content` keeps a stable identity across reads —
        // frameworks stash the fragment and compare it later.
        if (!_cache.has(nid)) _cache.set(nid, new DocumentFragment(nid));
        const content = _cache.get(nid);
        content._fragmentContext = 'template';
        return content;
      }
      if (!this._templateContent) __def(this, '_templateContent', document.createDocumentFragment());
      return this._templateContent;
    }
    if (tag === 'meta') return this.getAttribute('content') || '';
    return undefined;
  }

function __ditingElSetContent(v) {
    if (this.localName === 'meta') {
      this.setAttribute('content', v == null ? '' : String(v));
    }
  }

function __ditingElGetClassList() {
    if (!this._classList) __def(this, '_classList', new DOMTokenList(this, "class"));
    return this._classList;
  }

function __ditingElGetRelList() {
    const ns = this.namespaceURI, ln = this.localName;
    const ok = (ns === "http://www.w3.org/2000/svg" && ln === "a") ||
               (ns === "http://www.w3.org/1999/xhtml" && (ln === "a" || ln === "area" || ln === "link"));
    if (!ok) return undefined;
    if (!this._relList) {
      __def(this, '_relList', new DOMTokenList(this, "rel",
        (ns === "http://www.w3.org/1999/xhtml" && ln === "link") ? LINK_REL_SUPPORTED : undefined));
    }
    return this._relList;
  }

function __ditingElGetRel() {
    const ns = this.namespaceURI, ln = this.localName;
    const ok = (ns === "http://www.w3.org/2000/svg" && ln === "a") ||
               (ns === "http://www.w3.org/1999/xhtml" && (ln === "a" || ln === "area" || ln === "link"));
    if (!ok) return undefined;
    return this.getAttribute("rel") || "";
  }

function __ditingElSetRel(v) {
    const ns = this.namespaceURI, ln = this.localName;
    const ok = (ns === "http://www.w3.org/2000/svg" && ln === "a") ||
               (ns === "http://www.w3.org/1999/xhtml" && (ln === "a" || ln === "area" || ln === "link"));
    if (ok) this.setAttribute("rel", v);
  }

function __ditingElGetRev() {
    const ns = this.namespaceURI, ln = this.localName;
    const ok = (ns === "http://www.w3.org/2000/svg" && ln === "a") ||
               (ns === "http://www.w3.org/1999/xhtml" && (ln === "a" || ln === "area" || ln === "link"));
    if (!ok) return undefined;
    return this.getAttribute("rev") || "";
  }

function __ditingElSetRev(v) {
    const ns = this.namespaceURI, ln = this.localName;
    const ok = (ns === "http://www.w3.org/2000/svg" && ln === "a") ||
               (ns === "http://www.w3.org/1999/xhtml" && (ln === "a" || ln === "area" || ln === "link"));
    if (ok) this.setAttribute("rev", v);
  }

function __ditingElGetScheme() {
    if (this.localName !== 'meta') return undefined;
    return this.getAttribute('scheme') || '';
  }

function __ditingElSetScheme(v) {
    if (this.localName === 'meta') {
      this.setAttribute('scheme', v == null ? '' : String(v));
    }
  }

function __ditingElGetSandbox() {
    if (this.namespaceURI !== "http://www.w3.org/1999/xhtml" || this.localName !== "iframe") return undefined;
    if (!this._sandboxList) __def(this, '_sandboxList', new DOMTokenList(this, "sandbox", SANDBOX_SUPPORTED));
    return this._sandboxList;
  }

function __ditingElGetSizes() {
    if (this.namespaceURI !== "http://www.w3.org/1999/xhtml" || this.localName !== "link") return undefined;
    if (!this._sizesList) __def(this, '_sizesList', new DOMTokenList(this, "sizes"));
    return this._sizesList;
  }

function __ditingElGetHtmlFor() {
    if (this.namespaceURI !== "http://www.w3.org/1999/xhtml") return undefined;
    const ln = this.localName;
    if (ln === "output") {
      if (!this._htmlForList) __def(this, '_htmlForList', new DOMTokenList(this, "for"));
      return this._htmlForList;
    }
    if (ln === "label") return this.getAttribute("for") || "";
    return undefined;
  }

function __ditingElSetHtmlFor(v) {
    if (this.namespaceURI === "http://www.w3.org/1999/xhtml" && this.localName === "label") {
      this.setAttribute("for", String(v));
    }
  }

function __ditingElGetStyle() {
    let s = this._style;
    if (s === undefined) {
      s = _styleProxy(_newCssDecl(this));
      Object.defineProperty(this, '_style', { value: s, writable: true, enumerable: false, configurable: true });
    }
    return s;
  }

function __ditingElGetAttribute(n) {
    // Fast path: HTML attributes are stored lowercase, so a direct hit needs no
    // case folding. Only on a miss do we lowercase (gated) and retry, so the hot
    // case (reading an existing lowercase attribute) pays zero scan.
    let v = _OPS.op_get_attribute(this._nid, n);
    if (v === null) { const ln = _htmlAttrName(this, n); if (ln !== n) v = _OPS.op_get_attribute(this._nid, ln); }
    return v;
  }

function __ditingElSetAttribute(n, v) {
    n = _htmlAttrName(this, n);
    const popoverPrev = (n === "popover") ? this.popover : undefined;
    // (#48 + #16) id/name writes re-key BOTH named registries; snapshot the
    // old names before the op drops them.
    if (n === "open") globalThis.__detailsAttr?.(this);
    // id/name writes re-key the named registries inside the op (Phase 1) —
    // the response carries the touched-name delta. The op also captures
    // the pre-write value and queues the attributes record in the same
    // crossing (`mo` arms the flush).
    // Typed-op epoch side effect (scan_bridge pattern): _domRaw bumped the
    // mutation epoch for the retired string command — getComputedStyle
    // snapshot staleness and the animation/transition drain key off it.
    _ditingMutationEpoch++;
    const __ar = _OPS.op_set_attribute(this._nid, n, String(v), "");
    if (__ar && typeof __ar === 'object') {
      if (Array.isArray(__ar.nd)) _namedDelta(__ar.nd);
      if (Array.isArray(__ar.ce)) globalThis.__diting_ceAttrInvoke?.(this, __ar.ce[1], __ar.ce[2], __ar.ce[3], __ar.ce[4]);
      if (__ar.mo) globalThis.__moArm();
    }
    if (popoverPrev !== undefined) this._popoverTypeMaybeChanged(popoverPrev);
    // A stylesheet link's href/rel changing while connected restarts its
    // fetch in a browser (HTML §the-link-element: "whenever an href is
    // set, changed... run these steps"). The tag/connectivity triage rides
    // the attribute op's `sh` payload bit — tree facts decided tree-side.
    // Covers both setAttribute and the IDL `link.href = …` reflection,
    // which funnels through here.
    if (__ar && typeof __ar === 'object' && __ar.sh) {
      __prepareInsertedStylesheetLink(this);
    }
    // An iframe's src changing while connected starts a navigation in a
    // browser. Framework DOM writers (React et al.) only touch the
    // attribute, never the IDL property — the tmall sucai-selector iframe
    // sat registered-but-never-fetched this way (#121). The IDL
    // `iframe.src = …` setter funnels through here as well; the loading
    // flag inside _loadIframeSrc collapses the repeat.
    if (n === "src" &&
        (this.tagName || '').toUpperCase() === 'IFRAME' && this.isConnected) {
      const s = String(v);
      if (s && s !== 'about:blank') this._loadIframeSrc(s);
    }
    // srcdoc present wins over src (HTML spec): setting it navigates the
    // frame to about:srcdoc regardless of any src attribute.
    if (n === "srcdoc" &&
        (this.tagName || '').toUpperCase() === 'IFRAME' && this.isConnected) {
      this._loadIframeSrc('about:srcdoc');
    }
    // class/style writes can start or stop a CSS animation on this element,
    // and may start a transition (before/after computed-value diff).
    if (n === "class" || n === "style") { _scheduleAnimationCheck(this); _scheduleTransitionCheck(this); }
  }

function __ditingElSetAttributeNS(ns, n, v) {
    n = String(n);
    _ditingMutationEpoch++;
    const __ar = _OPS.op_set_attribute(this._nid, n, String(v), String(ns ?? "")); // exact name, no HTML folding
    if (__ar && typeof __ar === 'object') {
      if (Array.isArray(__ar.ce)) globalThis.__diting_ceAttrInvoke?.(this, __ar.ce[1], __ar.ce[2], __ar.ce[3], __ar.ce[4]);
      if (__ar.mo) globalThis.__moArm();
    }
    const ln = n.toLowerCase();
    if (ln === "class" || ln === "style") { _scheduleAnimationCheck(this); _scheduleTransitionCheck(this); }
  }

function __ditingElRemoveAttribute(n) {
    n = _htmlAttrName(this, n);
    // No attribute present → no record (Chrome fires nothing when removing
    // an absent attribute): the op's presence capture gates emission.
    const popoverPrev = (n === "popover") ? this.popover : undefined;
    if (n === "open") globalThis.__detailsAttr?.(this);
    _ditingMutationEpoch++;
    const __ar = _OPS.op_remove_attribute(this._nid, n, false, "");
    if (__ar && typeof __ar === 'object') {
      if (Array.isArray(__ar.nd)) _namedDelta(__ar.nd);
      if (Array.isArray(__ar.ce)) globalThis.__diting_ceAttrInvoke?.(this, __ar.ce[1], __ar.ce[2], __ar.ce[3], __ar.ce[4]);
      if (__ar.mo) globalThis.__moArm();
    }
    if (popoverPrev !== undefined) this._popoverTypeMaybeChanged(popoverPrev);
    if (n === "class" || n === "style") { _scheduleAnimationCheck(this); _scheduleTransitionCheck(this); }
  }

function __ditingElRemoveAttributeNS(ns, n) {
    n = String(n);
    _ditingMutationEpoch++;
    const __ar = _OPS.op_remove_attribute(this._nid, n, true, String(ns ?? ""));
    if (__ar && typeof __ar === 'object') {
      if (Array.isArray(__ar.ce)) globalThis.__diting_ceAttrInvoke?.(this, __ar.ce[1], __ar.ce[2], __ar.ce[3], __ar.ce[4]);
      if (__ar.mo) globalThis.__moArm();
    }
    const ln = n.toLowerCase();
    if (ln === "class" || ln === "style") { _scheduleAnimationCheck(this); _scheduleTransitionCheck(this); }
  }

function __ditingElGetAttributeNames() {
    // Chrome 61+ API; the xhs creator publish page's mount path calls it
    // unguarded, so its absence rejects the whole component tree (#51).
    return _domParse("attribute_names", this._nid) || [];
  }

function __ditingElGetAttributes() {
    const el = this;
    const names = _domParse("attribute_names", el._nid) || [];
    const list = names.map((name) => ({
      name,
      localName: name,
      value: el.getAttribute(name) ?? "",
      namespaceURI: null,
      prefix: null,
      specified: true,
      ownerElement: el,
      nodeName: name,
      nodeValue: el.getAttribute(name) ?? "",
      nodeType: 2,
    }));
    list.length = names.length;
    list.getNamedItem = (n) => names.includes(n) ? list[names.indexOf(n)] : null;
    list.setNamedItem = (a) => { if (a && a.name) el.setAttribute(a.name, a.value); return a; };
    list.removeNamedItem = (n) => { const a = list.getNamedItem(n); if (a) el.removeAttribute(n); return a; };
    list.item = (i) => list[i] || null;
    for (let i = 0; i < names.length; i++) {
      Object.defineProperty(list, names[i], { value: list[i], configurable: true, enumerable: false });
    }
    return list;
  }

function __ditingElQuerySelector(s) {
    const id = _OPS.op_query_selector(this._nid, s);
    // Parser-order visibility (#120): if the engine's first match is a script
    // the parser has not reached yet, fall back to the filtered list so the
    // caller gets the first *visible* match, not null-with-phantoms.
    if (_parserScriptHidden(id)) return this.querySelectorAll(s)[0] || null;
    return _wrapEl(id);
  }

function __ditingElQuerySelectorAll(s) {
    const ids = _parserVisibleIds(_OPS.op_query_selector_all(this._nid, s) || []);
    return _nodeList(ids.map(_wrapEl).filter(Boolean));
  }

function __ditingElMatches(s) {
    // :popover-open is a JS-observable popover state, not understood by the
    // native selector engine. Handle it here (and strip it from compound
    // selectors so the rest can still be matched natively).
    if (typeof s === "string" && s.indexOf(":popover-open") !== -1) {
      if (this._popoverState !== "showing") return false;
      const rest = s.replace(/:popover-open/g, "").trim();
      if (rest === "") return true;
      return this.matches(rest);
    }
    // :modal is a JS-observable dialog state (a dialog opened via showModal()),
    // not understood by the native selector engine; handle it like :popover-open.
    if (typeof s === "string" && s.indexOf(":modal") !== -1) {
      if (this._dialogModal !== true) return false;
      const rest = s.replace(/:modal/g, "").trim();
      if (rest === "") return true;
      return this.matches(rest);
    }
    // Native single-element match. The Rust side binds `:scope` to the element
    // being tested (Element.matches semantics) and handles detached subjects,
    // so no :scope special case and no parent-scoped rescan are needed here.
    return !!_OPS.op_matches_selector(this._nid, s);
  }

function __ditingElClosest(s) {
    // :popover-open/:modal are JS-owned element states the native selector
    // engine cannot see; those selectors keep the matches()-per-hop path.
    // Everything else is one typed tree-side walk (Phase 5 刀2) instead of
    // parentNode + matches_selector crossings per ancestor.
    if (typeof s === "string" && (s.indexOf(":popover-open") !== -1 || s.indexOf(":modal") !== -1)) {
      let el = this;
      while (el) {
        if (el.nodeType === 1 && el.matches && el.matches(s)) return el;
        el = el.parentNode;
      }
      return null;
    }
    const nid = _OPS.op_closest_selector(this._nid, String(s));
    return nid >= 0 ? _wrap(nid) : null;
  }

function __ditingElInsertAdjacentHTML(position, html) {
    // Parse in the insertion element's context so table/select content
    // survives — a fixed <div> context makes the fragment parser drop
    // <tr>/<td>/<option> (set_inner_html parses with the target as context).
    const pos = String(position).toLowerCase();
    const parent = this.parentNode;
    const context = (pos === 'beforebegin' || pos === 'afterend') ? parent : this;
    const tag = context && context.nodeType === 1 ? String(context.tagName || 'body').toLowerCase() : 'body';
    const tmp = document.createElement(tag);
    tmp.innerHTML = html;
    // Pop firstChild repeatedly: tmp.childNodes is LIVE, so indexing it while
    // moving nodes out skips every other node.
    const nodes = [];
    let child;
    while ((child = tmp.firstChild)) nodes.push(tmp.removeChild(child));
    switch (pos) {
      case 'beforebegin':
        if (parent) { for (const n of nodes) parent.insertBefore(n, this); }
        break;
      case 'afterbegin':
        { const first = this.firstChild; for (const n of nodes) this.insertBefore(n, first); }
        break;
      case 'beforeend':
        for (const n of nodes) this.appendChild(n);
        break;
      case 'afterend':
        if (parent) { const next = this.nextSibling; for (const n of nodes) parent.insertBefore(n, next); }
        break;
      default:
        // Unknown position throws SyntaxError (a silent no-op before).
        throw new DOMException(
          "Failed to execute 'insertAdjacentHTML' on 'Element': The value provided ('" + position + "') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.",
          "SyntaxError"
        );
    }
  }

function __ditingElInsertAdjacentElement(position, element) {
    const parent = this.parentNode;
    switch (position) {
      case 'beforebegin':
        if (parent) { parent.insertBefore(element, this); return element; }
        break;
      case 'afterbegin':
        { const first = this.firstChild; this.insertBefore(element, first); return element; }
        break;
      case 'beforeend':
        this.appendChild(element);
        return element;
      case 'afterend':
        if (parent) { const next = this.nextSibling; parent.insertBefore(element, next); return element; }
        break;
    }
    return element;
  }

function __ditingElInsertAdjacentText(position, text) {
    const pos = String(position).toLowerCase();
    const node = document.createTextNode(String(text));
    const parent = this.parentNode;
    switch (pos) {
      case 'beforebegin':
        if (parent) parent.insertBefore(node, this);
        break;
      case 'afterbegin':
        this.insertBefore(node, this.firstChild);
        break;
      case 'beforeend':
        this.appendChild(node);
        break;
      case 'afterend':
        if (parent) parent.insertBefore(node, this.nextSibling);
        break;
      default:
        throw new DOMException(
          "Failed to execute 'insertAdjacentText' on 'Element': The value provided ('" + position + "') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.",
          "SyntaxError"
        );
    }
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingElClosest', __ditingElClosest);
  d('__ditingElGetAttribute', __ditingElGetAttribute);
  d('__ditingElGetAttributeNames', __ditingElGetAttributeNames);
  d('__ditingElGetAttributes', __ditingElGetAttributes);
  d('__ditingElGetChildren', __ditingElGetChildren);
  d('__ditingElGetClassList', __ditingElGetClassList);
  d('__ditingElGetContent', __ditingElGetContent);
  d('__ditingElGetHtmlFor', __ditingElGetHtmlFor);
  d('__ditingElGetInnerText', __ditingElGetInnerText);
  d('__ditingElGetLocalName', __ditingElGetLocalName);
  d('__ditingElGetNamespaceURI', __ditingElGetNamespaceURI);
  d('__ditingElGetRel', __ditingElGetRel);
  d('__ditingElGetRelList', __ditingElGetRelList);
  d('__ditingElGetRev', __ditingElGetRev);
  d('__ditingElGetSandbox', __ditingElGetSandbox);
  d('__ditingElGetScheme', __ditingElGetScheme);
  d('__ditingElGetSizes', __ditingElGetSizes);
  d('__ditingElGetStyle', __ditingElGetStyle);
  d('__ditingElInsertAdjacentElement', __ditingElInsertAdjacentElement);
  d('__ditingElInsertAdjacentHTML', __ditingElInsertAdjacentHTML);
  d('__ditingElInsertAdjacentText', __ditingElInsertAdjacentText);
  d('__ditingElMatches', __ditingElMatches);
  d('__ditingElQuerySelector', __ditingElQuerySelector);
  d('__ditingElQuerySelectorAll', __ditingElQuerySelectorAll);
  d('__ditingElRemoveAttribute', __ditingElRemoveAttribute);
  d('__ditingElRemoveAttributeNS', __ditingElRemoveAttributeNS);
  d('__ditingElSetAttribute', __ditingElSetAttribute);
  d('__ditingElSetAttributeNS', __ditingElSetAttributeNS);
  d('__ditingElSetContent', __ditingElSetContent);
  d('__ditingElSetHtmlFor', __ditingElSetHtmlFor);
  d('__ditingElSetInnerHTML', __ditingElSetInnerHTML);
  d('__ditingElSetRel', __ditingElSetRel);
  d('__ditingElSetRev', __ditingElSetRev);
  d('__ditingElSetScheme', __ditingElSetScheme);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
