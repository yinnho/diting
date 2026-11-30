(function () { // @@SCOPE
"use strict";
// Phase 8 P8a: Document implementation bodies. These are strict because
// class-method bodies are strict; domcore keeps one ordered shell per original
// Document member and forwards `this` exactly. This file patches no prototype
// and reads DOM/platform names only at call time.

function __ditingDocCloneNode(deep) {
    try {
      const src = deep && this.documentElement ? '<!DOCTYPE html>' + this.documentElement.outerHTML : '';
      return new DOMParser().parseFromString(src, 'text/html');
    } catch (e) { return null; }
  }

function __ditingDocGetDoctype() {
    if (this._doctype !== undefined) return this._doctype;
    const info = _domParse("document_doctype");
    if (info && info.name) {
      __def(this, '_doctype', new DocumentType(info.nodeId, info.name, info.publicId || "", info.systemId || ""));
    } else {
      __def(this, '_doctype', null);
    }
    return this._doctype;
  }

function __ditingDocSetTitle(v) {
    v = String(v);
    _dom("set_document_title", v);
    const head = this.head;
    if (!head) return;
    let el = head.querySelector("title");
    if (!el) { el = this.createElement("title"); head.appendChild(el); }
    el.textContent = v;
  }

function __ditingDocGetDomain() {
    if (this._domainOverride !== undefined) return this._domainOverride;
    const loc = globalThis.location;
    return (loc && loc.hostname) || "";
  }

function __ditingDocSetDomain(v) {
    v = String(v);
    const cur = this.domain;
    if (v === cur || (v && cur.endsWith("." + v))) __def(this, '_domainOverride', v);
    else throw new DOMException("Illegal document.domain value \"" + v + "\"", "SecurityError");
  }

function __ditingDocGetContentType() {
    // An explicit type set by DOMParser/createDocument wins.
    if (this._contentType) return this._contentType;
    // `new Document()` (the WHATWG constructor, no backing node id) creates an
    // XML document, so createCDATASection/etc. must not throw. Live documents
    // wrapped from the tree carry a real nid and fall through to URL-derived.
    if (this._nid === undefined || this._nid === null) return "application/xml";
    // Chrome derives contentType from the response, not the URL: a text/plain
    // document served from an extension-less URL reports "text/plain". The
    // response type wins when the server delivered one.
    const responseType = _docContentType();
    if (responseType) return responseType;
    const url = this.URL || "";
    // data: URLs carry their MIME type explicitly.
    const dm = /^data:([^,;]+)/i.exec(url);
    if (dm) {
      const mime = dm[1].toLowerCase();
      if (mime === "application/xhtml+xml") return "application/xhtml+xml";
      if (mime === "text/xml") return "text/xml";
      if (mime === "application/xml" || mime.endsWith("+xml")) return "application/xml";
    }
    if (/\.xhtml(?:[?#]|$)/i.test(url)) return "application/xhtml+xml";
    if (/\.(?:xml|svg)(?:[?#]|$)/i.test(url)) return "application/xml";
    return "text/html";
  }

function __ditingDocGetCurrentScript() {
    // Next.js / Turbopack chunk loader reads document.currentScript.src to
    // derive its base path. The backing slot is Rust state — page/scripts.rs
    // writes it through the typed facade around parser scripts, script_prep
    // swaps through the op around dynamic evals.
    const nid = _OPS.op_current_script_get();
    return nid ? _wrapEl(+nid) : null;
  }

function __ditingDocGetElementById(id) {
    // WebIDL: the argument string-coerces (null → "null" finds
    // <div id="null">), and the empty string never matches.
    const needle = String(id);
    return needle === "" ? null : _wrapEl(_OPS.op_get_element_by_id(needle));
  }

function __ditingDocQuerySelector(s) {
    // -1 roots the walk at the document — what the legacy unscoped string
    // command did; the live document's nid IS the document node anyway.
    const id = _OPS.op_query_selector(-1, s);
    if (_parserScriptHidden(id)) return this.querySelectorAll(s)[0] || null;
    return _wrapEl(id);
  }

function __ditingDocQuerySelectorAll(s) {
    const ids = _parserVisibleIds(_OPS.op_query_selector_all(-1, s) || []);
    return _nodeList(ids.map(_wrapEl).filter(Boolean));
  }

function __ditingDocCreateElement(t) {
    // The namespace is passed explicitly: create_element maps an empty
    // second arg to the null namespace (correct for XML elements with no
    // xmlns), so the HTML path must say XHTML here.
    const lower = t.toLowerCase();
    const el = _wrapEl(_OPS.op_create_element(lower, "http://www.w3.org/1999/xhtml")); if (el && this !== globalThis.document) globalThis.__diting_ownerDocs?.set(el, this);
    if (el && lower === 'template') {
      el._templateContent = this.createDocumentFragment();
    }
    return el;
  }

function __ditingDocCreateElementNS(ns, t) {
    // Pass the namespace straight to the tree (create_element maps "" to the
    // null namespace and keeps the XML tag case), so tagName/localName/
    // namespaceURI all read true — the old path ran it through createElement,
    // which lowercased the tag and hardcoded XHTML (#28).
    const name = String(t);
    const el = _wrapEl(_OPS.op_create_element(name, String(ns ?? "")));
    if (el && this !== globalThis.document) globalThis.__diting_ownerDocs?.set(el, this);
    if (el && name.toLowerCase() === 'template') {
      el._templateContent = this.createDocumentFragment();
    }
    return el;
  }

function __ditingDocCreateComment(t) {
    const nid = _OPS.op_create_comment_node(String(t ?? ""));
    const n = new Comment(nid);
    _cache.set(nid, n);
    return n;
  }

function __ditingDocCreateCDATASection(data) {
    // Spec: throw NotSupportedError on an HTML document, reject data
    // containing "]]>", then return a CDATASection node.
    if (!_isXMLDocument(this)) {
      throw new DOMException("createCDATASection is not supported in HTML documents", "NotSupportedError");
    }
    const str = String(data);
    if (str.indexOf("]]>") !== -1) {
      throw new DOMException("CDATA section data must not contain ']]>'", "InvalidCharacterError");
    }
    const nid = _OPS.op_create_text_node(str);
    const n = new CDATASection(nid);
    _cache.set(nid, n);
    return n;
  }

function __ditingDocCreateProcessingInstruction(target, data) {
    // Spec: not gated on document type. Reject targets that are not an XML
    // Name, then reject data containing "?>", then return a PI node.
    const tgt = String(target);
    const str = String(data);
    if (!_isValidPITarget(tgt)) {
      throw new DOMException("Invalid processing instruction target", "InvalidCharacterError");
    }
    if (str.indexOf("?>") !== -1) {
      throw new DOMException("Processing instruction data must not contain '?>'", "InvalidCharacterError");
    }
    const nid = _OPS.op_create_text_node(str);
    const n = new ProcessingInstruction(nid, tgt);
    _cache.set(nid, n);
    return n;
  }

function __ditingDocCreateDocumentFragment() {
    const nid = +_dom("create_document_fragment");
    const frag = new DocumentFragment(nid);
    _cache.set(nid, frag);
    return frag;
  }

function __ditingDocCreateEvent(type) {
    const eventType = String(type || '');
    const normalized = eventType.toLowerCase();
    const map = {
      'event': Event, 'events': Event,
      'htmlevents': Event, 'svgevents': Event,
      'customevent': CustomEvent, 'customevents': CustomEvent,
      'mouseevent': MouseEvent,   'mouseevents': MouseEvent,
      'keyboardevent': KeyboardEvent, 'keyboardevents': KeyboardEvent,
      'focusevent': FocusEvent,
      'hashchangeevent': HashChangeEvent,
      'inputevent': InputEvent,
      'messageevent': MessageEvent,
      'closeevent': CloseEvent,
      'uievent': UIEvent, 'uievents': UIEvent,
      'compositionevent': CompositionEvent,
      'wheelevent': WheelEvent,
      'pointerevent': PointerEvent,
      'errorevent': ErrorEvent,
      'popstateevent': PopStateEvent,
      'animationevent': AnimationEvent,
      'transitionevent': TransitionEvent,
      'storageevent': StorageEvent,
    };
    // Chrome throws NotSupportedError for unknown interface names — silently
    // returning a generic Event hides typos from callers ('NotARealType' would
    // come back as an Event whose init* methods are all missing). Note
    // 'promiserejectionevent' is intentionally absent: Chrome rejects it too.
    const Cls = map[normalized];
    if (!Cls) {
      throw new DOMException(
        `The provided event type ('${eventType}') is invalid`,
        'NotSupportedError'
      );
    }
    return new Cls('');
  }

function __ditingDocGetImplementation() {
    // Chrome: one DOMImplementation per document (document.implementation === document.implementation); demote_own.js moves
    // these members onto DOMImplementation.prototype after the first read.
    if (this.__diting_impl) return this.__diting_impl;
    const ownerDoc = this;
    const impl = {
      // Spec: createHTMLDocument returns a NEW detached Document. jQuery
      // 3.x's selector feature-detect calls `body.innerHTML = '<form>'` on
      // the result — when we returned `globalThis.document`, the real
      // `<body>` was wiped, taking every page on the open web that ships
      // jQuery 3.x with it. Reuse the DOMParser path to build a detached
      // document, then optionally set the title.
      createHTMLDocument(title) {
        // Build head>title and body explicitly. Parsing a full skeleton string
        // as innerHTML of <html> collapses through the fragment parser (it
        // dropped head/body and kept only <title>), leaving doc.body null.
        const doc = new DOMParser().parseFromString("", "text/html");
        const root = doc.documentElement;
        const head = document.createElement("head");
        const titleEl = document.createElement("title");
        if (title != null) titleEl.textContent = String(title);
        head.appendChild(titleEl);
        const body = document.createElement("body");
        root.appendChild(head);
        root.appendChild(body);
        return doc;
      },
      // Real spec: createDocument(namespaceURI, qualifiedName, doctype) →
      // an XML document with a root element of the given name. We don't
      // have a separate XML stack, so return a minimal detached document
      // with an element of the requested local name as documentElement.
      createDocument(_ns, qualifiedName, _doctype) {
        const name = (qualifiedName && String(qualifiedName)) || "root";
        const safe = name.replace(/[^a-zA-Z0-9-]/g, "");
        const html = qualifiedName ? `<${safe}></${safe}>` : "";
        const doc = new DOMParser().parseFromString(html, "application/xml");
        if (_doctype) doc._docType = _doctype;
        return doc;
      },
      // createDocumentType(qualifiedName, publicId, systemId): build a detached
      // DocumentType node. Browsers validate leniently here (only a name with
      // ASCII whitespace or ">" is rejected, matching the WPT cases); the node's
      // owner document is the document whose implementation was used.
      createDocumentType(qualifiedName, publicId, systemId) {
        const name = String(qualifiedName);
        if (name === "" || /[\t\n\f\r >]/.test(name)) {
          throw new DOMException("The qualified name '" + name + "' contains an invalid character", "InvalidCharacterError");
        }
        const dt = new DocumentType(
          _OPS.op_create_comment_node(""),
          name,
          publicId === undefined ? "" : String(publicId),
          systemId === undefined ? "" : String(systemId)
        );
        dt._ownerDocument = ownerDoc;
        return dt;
      },
      hasFeature() { return true; },
    };
    Object.defineProperty(this, '__diting_impl', { value: impl, configurable: true });
    if (typeof globalThis.__diting_demote_own === 'function') globalThis.__diting_demote_own();
    return impl;
  }

function __ditingDocGetStyleSheets() {
    // Document-order sheet list: <style> elements plus <link rel=stylesheet>
    // whose navigation-time fetch succeeded (Chrome only lists loaded
    // sheets). Rule content is parsed engine-side by the same parser the
    // cascade uses, so cssRules and getComputedStyle can never disagree
    // about what a sheet says. One truth with the per-element `sheet`
    // property (_elementSheet), so both faces can't drift apart.
    const out = [];
    for (const el of this.querySelectorAll("style, link")) {
      const sheet = _elementSheet(el);
      if (sheet) out.push(sheet);
    }
    return _sheetList(out);
  }

function __ditingDocGetCookie() {
    __cookieGate(false);
    return _OPS.op_get_cookies();
  }

function __ditingDocSetCookie(v) {
    __cookieGate(true);
    if (!v) return;
    _OPS.op_set_cookie(v);
  }

function __ditingDocWrite(...args) {
    var html = args.join('');
    if (!html) return;
    var body = this.body;
    if (!body) return;
    // A write to a closed document erases it first — the write is an
    // implicit open (spec: dynamic markup insertion). A parser-inserted
    // script writes at its insertion point instead: its parse is still
    // open, so this never fires for it.
    if (!_OPS.op_current_script_get() && !this._writeStreamOpen) {
      this.open();
    }
    // The host parses into the input stream and returns [[parent, node], …], parents first.
    // The insertion stays here, because appendChild does more than append: it reports the
    // mutation and runs a written script.
    var placements = _domParse("document_write", "", html) || [];
    // The insertion point is the position of the running script. What it writes belongs
    // behind it, not at the end of the body. The point moves along with every node placed,
    // even across calls, so a script's second call lands behind the first instead of
    // directly behind the script again.
    var scriptNid = _OPS.op_current_script_get() || 0;
    var after = null;
    if (scriptNid) {
      var anchorNid = this._writeAnchorScript === scriptNid && this._writeAnchorNid
        ? this._writeAnchorNid
        : scriptNid;
      var anchor = _wrap(anchorNid);
      if (anchor && anchor.parentNode) after = anchor;
    }
    for (var i = 0; i < placements.length; i++) {
      var parentNid = +placements[i][0];
      var node = _wrap(+placements[i][1]);
      if (!node) continue;
      if (parentNid) {
        var parent = _wrap(parentNid);
        if (parent) parent.appendChild(node);
        continue;
      }
      if (after) {
        after.parentNode.insertBefore(node, after.nextSibling);
        after = node;
      } else {
        body.appendChild(node);
      }
    }
    if (scriptNid && after) {
      __def(this, '_writeAnchorScript', scriptNid);
      __def(this, '_writeAnchorNid', after._nid);
    }
    // No trailing document-wide iframe scan: every placement above already
    // went through append/insert scanning, whose scan.f covers the inserted
    // subtree and starts src/srcdoc navigation in tree order. The historical
    // querySelectorAll here re-walked the whole document once per write call.
  }

function __ditingDocWriteln(...args) {
    this.write(args.join('') + '\n');
  }

function __ditingDocOpen() {
    var body = this.body;
    if (body) body.innerHTML = '';
    // A new parse begins. Whatever the input stream still held is gone.
    _dom("document_write_reset");
    __def(this, '_writeAnchorScript', 0);
    __def(this, '_writeAnchorNid', 0);
    __def(this, '_writeStreamOpen', true);
    return this;
  }

function __ditingDocClose() {
    __def(this, '_writeStreamOpen', false);
  }

function __ditingDocExecCommand(cmd, _showUI, value) {
    cmd = String(cmd || '').toLowerCase();
    if (cmd !== 'inserttext' || value == null) return false;
    const el = this.activeElement;
    if (!el || !_ns_isTextEntry(el) || el.disabled || el.readOnly) return false;
    const text = String(value);
    // Chrome's beforeinput is cancelable; a page veto aborts the insert but the
    // command still ran (answers true) — both events are trusted (#60).
    const bi = globalThis.__diting_markTrusted(new InputEvent('beforeinput', { inputType: 'insertText', data: text, bubbles: true, cancelable: true }));
    if (!el.dispatchEvent(bi)) return true;
    const cur = String(el.value ?? '');
    const s = _ns_selectionStart.get(el) ?? cur.length;
    const e = _ns_selectionEnd.get(el) ?? cur.length;
    el.value = cur.slice(0, s) + text + cur.slice(e);
    const caret = s + text.length;
    el.setSelectionRange(caret, caret);
    el.dispatchEvent(globalThis.__diting_markTrusted(new InputEvent('input', { inputType: 'insertText', data: text, bubbles: true })));
    return true;
  }

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__ditingDocCloneNode', __ditingDocCloneNode);
  d('__ditingDocClose', __ditingDocClose);
  d('__ditingDocCreateCDATASection', __ditingDocCreateCDATASection);
  d('__ditingDocCreateComment', __ditingDocCreateComment);
  d('__ditingDocCreateDocumentFragment', __ditingDocCreateDocumentFragment);
  d('__ditingDocCreateElement', __ditingDocCreateElement);
  d('__ditingDocCreateElementNS', __ditingDocCreateElementNS);
  d('__ditingDocCreateEvent', __ditingDocCreateEvent);
  d('__ditingDocCreateProcessingInstruction', __ditingDocCreateProcessingInstruction);
  d('__ditingDocExecCommand', __ditingDocExecCommand);
  d('__ditingDocGetContentType', __ditingDocGetContentType);
  d('__ditingDocGetCookie', __ditingDocGetCookie);
  d('__ditingDocGetCurrentScript', __ditingDocGetCurrentScript);
  d('__ditingDocGetDoctype', __ditingDocGetDoctype);
  d('__ditingDocGetDomain', __ditingDocGetDomain);
  d('__ditingDocGetElementById', __ditingDocGetElementById);
  d('__ditingDocGetImplementation', __ditingDocGetImplementation);
  d('__ditingDocGetStyleSheets', __ditingDocGetStyleSheets);
  d('__ditingDocOpen', __ditingDocOpen);
  d('__ditingDocQuerySelector', __ditingDocQuerySelector);
  d('__ditingDocQuerySelectorAll', __ditingDocQuerySelectorAll);
  d('__ditingDocSetCookie', __ditingDocSetCookie);
  d('__ditingDocSetDomain', __ditingDocSetDomain);
  d('__ditingDocSetTitle', __ditingDocSetTitle);
  d('__ditingDocWrite', __ditingDocWrite);
  d('__ditingDocWriteln', __ditingDocWriteln);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
