//! Script half of the WebMCP imperative API: the per-realm registry, the
//! promise plumbing and the event dispatch behind `webmcp_api.rs`'s native
//! `ModelContext` shell. Page code never sees these functions: the native
//! methods call them, and `ModelContext` itself carries no script-visible
//! members beyond the Web IDL surface.
//!
//! The declarative half (`<form toolname>`) lives in `webmcp_form_js.rs` and
//! plugs into this registry through the `formsFactory` argument.
//!
//! The factory receives its natives from the Rust side:
//! `nameOk(string) -> bool`, `normOrigin(string) -> string | null` (the pure
//! algorithms in `crate::webmcp`), `trust(event)` (marks an event trusted) and
//! `emitNative(json)` (ships one DevTools event through the console drain).
//!
//! `api.cdp` is the DevTools face of the registry (`webmcp_api.rs` parks it
//! behind a hidden global): `tools()` enumerates, `invoke`/`cancel` drive an
//! invocation, and every registry change or invocation step is announced
//! through `emitNative` — the bridge filters per session.

pub(super) const WEBMCP_HELPERS_JS: &str = r##"
(function (g, nameOk, normOrigin, trust, emitNative, setActive, formsFactory) {
  'use strict';
  const stringify = g.JSON.stringify, parse = g.JSON.parse;
  const P = g.Promise, WM = g.WeakMap, SetC = g.Set, MapC = g.Map;
  const URLC = g.URL, TypeErr = g.TypeError, RangeErr = g.RangeError, ErrC = g.Error;
  const ArrayFrom = g.Array.from, ArrIncludes = g.Array.prototype.includes;
  const ArrSlice = g.Array.prototype.slice, ArrPush = g.Array.prototype.push;
  const StrSplit = g.String.prototype.split, StrTrim = g.String.prototype.trim, StrReplace = g.String.prototype.replace;
  const ObjFreeze = g.Object.freeze, SymIter = g.Symbol.iterator;
  const AbortCtrl = g.AbortController, AbortSig = g.AbortSignal;
  const ET = g.EventTarget, etDispatch = g.EventTarget.prototype.dispatchEvent;
  const setTimeoutFn = g.setTimeout;
  const construct = g.Reflect.construct;
  const MAX_TOOLS_PER_DOC = 256;
  const MAX_TOOL_META_BYTES = 64 * 1024;
  const MAX_EXPOSED_ORIGINS = 64;
  const MAX_CONCURRENT_INVOCATIONS = 64;
  const MAX_IO_BYTES = 1024 * 1024;
  const later = (fn) => setTimeoutFn(fn, 0);
  const winOfDoc = (d) => {
    if (!d) return null;
    const direct = d._win || d.defaultView || (d._iframeEl && d._iframeEl._iframeWin);
    if (direct && typeof direct.DOMException === 'function') return direct;
    const cd = d._creatorDoc;
    if (cd && cd !== d) {
      const cw = cd._win || cd.defaultView || (cd._iframeEl && cd._iframeEl._iframeWin);
      if (cw && typeof cw.DOMException === 'function') return cw;
    }
    return null;
  };
  const realmOf = (st) => {
    try {
      if (st && st.win && typeof st.win.DOMException === 'function') return st.win;
      const w = winOfDoc(st && st.doc);
      if (w) return w;
    } catch (e) { /* fall back to top realm */ }
    return g;
  };
  const dex = (m, n, st) => {
    const C = realmOf(st).DOMException || g.DOMException;
    return new C(m, n);
  };
  const dom = (v) => `${v}`;
  const isObj = (v) => (typeof v === 'object' && v !== null) || typeof v === 'function';
  const states = new WM();
  const docs = new WM();
  const winToState = new WM();
  const elToLastState = new WM();
  const toolData = new WM();
  const live = new SetC();
  const api = { ctor: null, toolCtor: null };
  let forms = null;
  const cdp = { seq: 0, last: null, inv: new MapC() };
  const emit = (method, params) => {
    try { emitNative(stringify({ method, params })); } catch (e) { /* telemetry only */ }
  };

  const fire = (st, ctorName, type, init) => {
    const ev = init === undefined ? new g[ctorName](type) : new g[ctorName](type, init);
    trust(ev);
    etDispatch.call(st.mc, ev);
  };

  const frameElOf = (doc) => {
    try {
      if (doc && doc._iframeEl) return doc._iframeEl;
      const w = doc && doc.defaultView;
      return (w && (w._frameEl || w.frameElement)) || null;
    } catch (e) { return null; }
  };
  const originOf = (doc) => {
    try {
      const fe = frameElOf(doc);
      const w = (fe && fe._iframeWin) || (doc && doc.defaultView) || g;
      const wo = String(w.origin);
      if (wo === 'null') return 'null';
    } catch (e) { /* fall through to the document URL */ }
    try {
      const u = String(doc.URL);
      if (/^https?:/i.test(u)) return new URLC(u).origin;
    } catch (e) { /* fall through to the window origin */ }
    try {
      const fe = frameElOf(doc);
      const w = (fe && fe._iframeWin) || (doc && doc.defaultView) || g;
      return String(w.origin);
    } catch (e) { return 'null'; }
  };
  // Permissions-Policy `tools`: a frame is allowed when it is same-origin with
  // its parent (default allowlist 'self') or its <iframe allow> grants it.
  const policyOk = (doc) => {
    try {
      const fe = frameElOf(doc);
      if (!fe) return true;
      const parent = fe.ownerDocument;
      if (!policyOk(parent)) return false;
      const me = originOf(doc);
      const allow = fe.getAttribute('allow') || '';
      const parts = StrSplit.call(allow, ';');
      for (const part of parts) {
        const t = StrSplit.call(StrTrim.call(part), /\s+/);
        if (t[0] !== 'tools') continue;
        if (t.length === 1) return true;
        for (const tok of ArrSlice.call(t, 1)) {
          if (tok === '*' || tok === "'src'" || (tok === "'self'" && originOf(parent) === me) || StrReplace.call(tok, /\/$/, '') === me) return true;
        }
        return false;
      }
      return originOf(parent) === me;
    } catch (e) { return false; }
  };
  const checkPolicy = (st, what) => {
    if (!policyOk(st.doc)) throw dex(`${what}: the 'tools' permissions policy is disabled in this frame.`, 'NotAllowedError', st);
  };
  const topOf = (doc) => {
    try {
      const fe = frameElOf(doc);
      if (fe) {
        let cur = fe.ownerDocument;
        while (cur) {
          const pfe = frameElOf(cur);
          if (!pfe) return (cur.defaultView || g).top || cur.defaultView || g;
          cur = pfe.ownerDocument;
        }
      }
      return (doc.defaultView || g).top;
    } catch (e) { return null; }
  };
  const active = (doc) => {
    try {
      if (!doc) return false;
      const mc = docs.get(doc);
      const st = mc && states.get(mc);
      if (st && st.unloaded) return false;
      const fe = frameElOf(doc);
      if (fe) {
        if (fe.isConnected === false) return false;
        if (fe._iframeDoc && fe._iframeDoc !== doc) return false;
        return true;
      }
      const w = doc.defaultView;
      if (!w || w.closed) return false;
      return true;
    } catch (e) { return false; }
  };
  const sameTree = (a, b) => { const t = topOf(a); return t !== null && t === topOf(b); };
  const recordWindow = (st) => {
    try {
      const fe = frameElOf(st.doc);
      if (fe) {
        elToLastState.set(fe, st);
        if (fe._iframeWin) winToState.set(fe._iframeWin, st);
        if (fe._iframeWinProxy) winToState.set(fe._iframeWinProxy, st);
      }
      const w = st.doc.defaultView;
      if (w) winToState.set(w, st);
    } catch (e) { /* ignore */ }
  };
  const stateForWindow = (win) => {
    try {
      const wm = g.__diting_winProxyElWm;
      if (wm && typeof wm.get === 'function') {
        const fe = wm.get(win);
        if (fe) {
          if (fe.isConnected !== false && fe._iframeDoc) {
            const tmc = docs.get(fe._iframeDoc);
            return (tmc && states.get(tmc)) || null;
          }
          return elToLastState.get(fe) || winToState.get(win) || null;
        }
      }
    } catch (e) { /* ignore */ }
    const mapped = winToState.get(win);
    if (mapped) return mapped;
    try {
      const tdoc = win.document;
      const tmc = tdoc && docs.get(tdoc);
      return (tmc && states.get(tmc)) || null;
    } catch (e) { return null; }
  };

  const need = (self) => {
    const st = states.get(self);
    if (!st) throw new TypeError('Illegal invocation');
    return st;
  };
  const forDoc = (doc) => {
    let mc = docs.get(doc);
    if (!mc) {
      mc = construct(ET, [], api.ctor);
      const fe = frameElOf(doc);
      const st = {
        mc,
        doc,
        win: winOfDoc(doc) || (fe && fe._iframeWin) || g,
        tools: new MapC(),
        on: { __proto__: null },
        outgoing: new SetC(),
        incoming: new SetC(),
        unloaded: false,
        detached: false,
      };
      states.set(mc, st);
      docs.set(doc, mc);
      recordWindow(st);
      live.add(st);
      if (forms) forms.attach(st);
    }
    return mc;
  };

  // A tool is visible to `caller` when it lives in the caller's document, in
  // a same-origin document, or in a document of a requested origin that
  // exposed it to the caller's origin. `from === true` skips the origin filter.
  const visible = (rec, caller, from) => {
    const owner = rec.state;
    if (owner === caller) return true;
    const to = originOf(owner.doc);
    if (to === originOf(caller.doc)) return true;
    if (from !== true && !(from && from.has(to))) return false;
    return ArrIncludes.call(rec.exposed, originOf(caller.doc));
  };
  const peers = (st) => {
    const out = [];
    for (const o of live) {
      if (o === st || (active(o.doc) && sameTree(o.doc, st.doc))) out.push(o);
      else if (!active(o.doc) && o.tools.size === 0) live.delete(o);
    }
    return out;
  };
  // Frame id of a document: '' is the top frame (the bridge names it); a child
  // frame is the id the frame registry gave its <iframe>.
  const frameIdOf = (doc) => {
    try {
      const w = doc.defaultView;
      if (!w || w === w.top) return '';
      if (typeof g.__diting_listFrames !== 'function') return null;
      for (const f of g.__diting_listFrames()) {
        const el = g.__diting_findIframeById(f.frameId);
        if (el && (el._iframeWin || el.contentWindow) === w) return f.frameId;
      }
    } catch (e) { /* unknown frame */ }
    return null;
  };
  const describeTool = (rec) => {
    const d = { name: rec.name, description: rec.description, frameId: frameIdOf(rec.state.doc), origin: originOf(rec.state.doc) };
    if (rec.title) d.title = rec.title;
    if (rec.schema !== undefined) d.inputSchema = parse(rec.schema);
    if (rec.outputSchema !== undefined) d.outputSchema = parse(rec.outputSchema);
    if (rec.annotations !== undefined) d.annotations = { ...rec.annotations };
    return d;
  };
  const winFaceOf = (o) => {
    recordWindow(o);
    const fe = frameElOf(o.doc);
    let w = o.doc.defaultView || g;
    if (fe && typeof g.__diting_frameWindowFace === 'function') {
      try { w = g.__diting_frameWindowFace(fe) || w; } catch (e) {}
    }
    if (w) winToState.set(w, o);
    return w;
  };
  const makeToolObj = (rec, owner) => {
    const proto = api.toolCtor ? api.toolCtor.prototype : g.Object.prototype;
    const obj = g.Object.create(proto);
    toolData.set(obj, { rec, owner, origin: originOf(owner.doc) });
    return obj;
  };
  const needTool = (self) => {
    const entry = toolData.get(self);
    if (!entry) throw new TypeErr('Illegal invocation');
    return entry;
  };
  api.toolGetters = {
    name() { return needTool(this).rec.name; },
    title() { return needTool(this).rec.title; },
    description() { return needTool(this).rec.description; },
    inputSchema() {
      const r = needTool(this).rec;
      return r.schema !== undefined ? parse(r.schema) : null;
    },
    outputSchema() {
      const r = needTool(this).rec;
      return r.outputSchema !== undefined ? parse(r.outputSchema) : null;
    },
    source() {
      const e = needTool(this);
      return active(e.owner.doc) ? winFaceOf(e.owner) : null;
    },
    origin() { return needTool(this).origin; },
    annotations() {
      const r = needTool(this).rec;
      return r.annotations !== undefined ? { ...r.annotations } : null;
    },
  };
  const notify = (owner, rec, kind) => {
    if (kind !== 'removed') rec._cdpSent = true;
    emit(kind === 'removed' ? 'WebMCP.toolsRemoved' : 'WebMCP.toolsAdded', { tools: [describeTool(rec)] });
    for (const o of peers(owner)) {
      if (o === owner || (policyOk(o.doc) && visible(rec, o, true))) fire(o, 'Event', 'toolchange');
    }
  };

  const convAnnotations = (a) => {
    if (a === undefined || a === null) return undefined;
    if (!isObj(a)) throw new TypeError("Failed to execute 'registerTool' on 'ModelContext': annotations is not an object.");
    return {
      readOnlyHint: !!a.readOnlyHint,
      untrustedContentHint: !!a.untrustedContentHint,
      consequentialHint: !!a.consequentialHint,
      debugging: !!a.debugging,
    };
  };
  const reqMember = (d, k) => {
    const v = d[k];
    if (v === undefined) throw new TypeError(`Failed to read the '${k}' property: required member is undefined.`);
    return v;
  };
  const strSeq = (v, what) => {
    if (!isObj(v) || typeof v[SymIter] !== 'function') throw new TypeErr(`${what} is not iterable.`);
    const out = ArrayFrom(v, dom);
    if (out.length > MAX_EXPOSED_ORIGINS) throw new RangeErr(`${what} exceeds maximum length (${MAX_EXPOSED_ORIGINS}).`);
    return out;
  };
  const toSignal = (opts, what) => {
    if (opts === undefined || opts === null) return undefined;
    if (!isObj(opts)) throw new TypeErr(`${what}: options is not an object.`);
    const s = opts.signal;
    if (s === undefined) return undefined;
    if (!(s instanceof AbortSig)) throw new TypeErr(`${what}: signal is not an AbortSignal.`);
    return s;
  };

  const validateSchema = (val, field, what) => {
    if (val === undefined) return undefined;
    if (!isObj(val)) throw new TypeErr(`${what}: ${field} is not an object.`);
    const serialized = stringify(val);
    if (serialized === undefined) throw new TypeErr(`${what}: ${field} is not serializable.`);
    const parsed = parse(serialized);
    if (typeof parsed !== 'object' || parsed === null || g.Array.isArray(parsed)) {
      throw new TypeErr(`${what}: ${field} must serialize to a JSON object.`);
    }
    return serialized;
  };

  api.waitForToolsUntil = function (promise) {
    const st = need(this);
    const what = "Failed to execute 'waitForToolsUntil' on 'ModelContext'";
    if (arguments.length < 1) {
      throw new TypeErr(`${what}: 1 argument required, but only 0 present.`);
    }
    if (!active(st.doc)) {
      throw dex(`${what}: the document is not fully active.`, 'InvalidStateError', st);
    }
    checkPolicy(st, what);
    P.resolve(promise).then(undefined, () => {});
  };

  api.registerTool = function (tool, options) {
    try {
      const st = need(this);
      const what = "Failed to execute 'registerTool' on 'ModelContext'";
      checkPolicy(st, what);
      if (!isObj(tool)) throw new TypeError(`${what}: parameter 1 is not of type 'ModelContextTool'.`);
      const rec = {
        state: st,
        description: dom(reqMember(tool, 'description')),
        name: dom(reqMember(tool, 'name')),
        title: tool.title === undefined ? '' : dom(tool.title).toWellFormed(),
        annotations: convAnnotations(tool.annotations),
        execute: reqMember(tool, 'execute'),
        schema: undefined,
        outputSchema: undefined,
        exposed: [],
        signal: undefined,
      };
      if (typeof rec.execute !== 'function') throw new TypeError(`${what}: execute is not a function.`);
      rec.schema = validateSchema(tool.inputSchema, 'inputSchema', what);
      rec.outputSchema = validateSchema(tool.outputSchema, 'outputSchema', what);
      const metaBytes = rec.name.length + rec.description.length + rec.title.length
        + (rec.schema ? rec.schema.length : 0) + (rec.outputSchema ? rec.outputSchema.length : 0);
      if (metaBytes > MAX_TOOL_META_BYTES) {
        throw new RangeErr(`${what}: tool metadata and schema exceed ${MAX_TOOL_META_BYTES} bytes.`);
      }
      if (options !== undefined && options !== null && !isObj(options)) {
        throw new TypeErr(`${what}: parameter 2 is not of type 'ModelContextRegisterToolOptions'.`);
      }
      const signal = toSignal(options, what);
      const exposedTo = options && options.exposedTo !== undefined ? strSeq(options.exposedTo, 'exposedTo') : [];
      if (signal && signal.aborted) return P.reject(signal.reason);
      for (const o of exposedTo) {
        const n = normOrigin(o);
        if (n === null) throw dex(`${what}: '${o}' is not a valid potentially trustworthy origin.`, 'SecurityError', st);
        ArrPush.call(rec.exposed, n);
      }
      rec.signal = signal;
      return new P((resolve, reject) => {
        let pending = true;
        const early = () => { if (pending) { pending = false; reject(signal.reason); } };
        if (signal) signal.addEventListener('abort', early, { once: true });
        P.resolve().then(() => {
          if (!pending) return;
          pending = false;
          if (signal) signal.removeEventListener('abort', early);
          try {
            if (!active(st.doc)) throw dex(`${what}: the document is not fully active.`, 'InvalidStateError', st);
            if (!nameOk(rec.name)) throw dex(`${what}: invalid tool name '${rec.name}'.`, 'InvalidStateError', st);
            if (/^[\t\n\f\r ]*$/.test(rec.description)) throw dex(`${what}: tool description cannot be empty or ASCII whitespace.`, 'InvalidStateError', st);
            if (st.tools.has(rec.name)) throw dex(`${what}: a tool named '${rec.name}' is already registered.`, 'InvalidStateError', st);
            if (st.tools.size >= MAX_TOOLS_PER_DOC) throw dex(`${what}: maximum registered tools per document (${MAX_TOOLS_PER_DOC}) exceeded.`, 'QuotaExceededError', st);
          } catch (e) { reject(e); return; }
          st.tools.set(rec.name, rec);
          if (signal) {
            signal.addEventListener('abort', () => {
              if (st.tools.get(rec.name) !== rec) return;
              st.tools.delete(rec.name);
              notify(st, rec, 'removed');
            }, { once: true });
          }
          notify(st, rec, 'added');
          resolve(undefined);
        });
      });
    } catch (e) { return P.reject(e); }
  };

  api.getTools = function (options) {
    try {
      const st = need(this);
      const what = "Failed to execute 'getTools' on 'ModelContext'";
      checkPolicy(st, what);
      let from = null;
      if (options !== undefined && options !== null) {
        if (!isObj(options)) throw new TypeError(`${what}: parameter 1 is not of type 'GetToolsOptions'.`);
        if (options.fromOrigins !== undefined) {
          from = new SetC();
          for (const o of strSeq(options.fromOrigins, 'fromOrigins')) {
            const n = normOrigin(o);
            if (n === null) throw dex(`${what}: '${o}' is not a valid potentially trustworthy origin.`, 'SecurityError', st);
            from.add(n);
          }
        }
      }
      if (!active(st.doc)) throw dex(`${what}: the document is not fully active.`, 'InvalidStateError', st);
      return P.resolve().then(() => {
        if (!active(st.doc)) throw dex(`${what}: the document is not fully active.`, 'InvalidStateError', st);
        if (forms) forms.discover(st);
        const out = [];
        for (const o of peers(st)) {
          for (const rec of o.tools.values()) {
            if (!visible(rec, st, from)) continue;
            winFaceOf(o);
            out.push(makeToolObj(rec, o));
          }
        }
        out.sort((a, b) => {
          const an = toolData.get(a).rec.name, bn = toolData.get(b).rec.name;
          return an < bn ? -1 : an > bn ? 1 : 0;
        });
        return out;
      });
    } catch (e) { return P.reject(e); }
  };

  const toJsonResult = (v) => {
    if (v === undefined) return null;
    if (typeof v === 'string') {
      if (v.length > MAX_IO_BYTES) throw new RangeErr('Tool output exceeds maximum size.');
      return v;
    }
    if (typeof v === 'symbol' || typeof v === 'function') {
      throw new TypeErr('Tool output is not serializable.');
    }
    const s = stringify(v);
    if (s === undefined) throw new TypeErr('Tool output is not serializable.');
    if (s.length > MAX_IO_BYTES) throw new RangeErr('Tool output exceeds maximum size.');
    return s;
  };

  api.executeTool = function (tool, input, options) {
    try {
      const st = need(this);
      const what = "Failed to execute 'executeTool' on 'ModelContext'";
      checkPolicy(st, what);
      const entry = isObj(tool) ? toolData.get(tool) : null;
      if (!entry) throw new TypeError(`${what}: parameter 1 is not of type 'Tool'.`);
      const rec = entry.rec;
      const tst = entry.owner;
      const name = rec.name;
      const origin = entry.origin;
      let argText = '{}';
      if (input !== undefined) {
        if (!isObj(input)) throw new TypeErr(`${what}: parameter 2 is not an object.`);
        argText = stringify(input);
        if (argText === undefined) throw new TypeErr(`${what}: input is not JSON serializable.`);
        if (argText.length > MAX_IO_BYTES) throw new RangeErr(`${what}: input exceeds maximum size.`);
      }
      const args = parse(argText);
      if (!isObj(args)) throw new TypeErr(`${what}: input is not a JSON object.`);
      const signal = toSignal(options, what);
      if (signal && signal.aborted) return P.reject(signal.reason);
      if (!active(st.doc)) throw dex(`${what}: the document is not fully active.`, 'InvalidStateError', st);
      if (cdp.inv.size >= MAX_CONCURRENT_INVOCATIONS) {
        throw dex(`${what}: maximum concurrent tool invocations (${MAX_CONCURRENT_INVOCATIONS}) exceeded.`, 'QuotaExceededError', st);
      }
      const opErr = (m) => dex(`${what}: ${m}`, 'OperationError', st);
      const tfe = frameElOf(tst.doc);
      if (tst.detached || (tfe && tfe.isConnected === false)) {
        throw dex(`${what}: the tool's frame is detached.`, 'InvalidStateError', st);
      }
      if (!sameTree(st.doc, tst.doc) || !active(tst.doc)) {
        throw dex(`${what}: the tool is not available.`, 'InvalidStateError', st);
      }
      if (tst.tools.get(name) !== rec) throw dex(`${what}: no such tool.`, 'NotFoundError', st);
      if (tst !== st) {
        let tupleOrigin = false;
        try { tupleOrigin = new URLC(origin).origin !== 'null'; } catch (e) { /* not a URL */ }
        if (!tupleOrigin || originOf(tst.doc) !== origin || !visible(rec, st, true)) {
          throw opErr('no such tool.');
        }
      }

      const ctrl = new AbortCtrl();
      const invocationId = `inv-${++cdp.seq}`;
      const frameId = frameIdOf(tst.doc);
      return new P((resolve, reject) => {
        let settled = false;
        const inv = {
          onCallerUnload: () => cancelNow(dex('The caller document was unloaded.', 'AbortError', st)),
          onTargetUnload: () => done(reject, dex(`${what}: the tool document was unloaded.`, 'AbortError', st), 'Canceled', {}),
        };
        const cleanupInv = () => {
          st.outgoing.delete(inv);
          tst.incoming.delete(inv);
        };
        const respond = (status, extra) => {
          cdp.inv.delete(invocationId);
          emit('WebMCP.toolResponded', { invocationId, frameId, status, ...extra });
        };
        const done = (fn, v, status, extra) => {
          if (settled) return;
          settled = true;
          cleanupInv();
          if (signal) signal.removeEventListener('abort', onAbort);
          respond(status, extra);
          fn(v);
        };
        const cancelNow = (reason) => {
          if (settled) return;
          settled = true;
          cleanupInv();
          if (signal) signal.removeEventListener('abort', onAbort);
          respond('Canceled', {});
          reject(reason);
          later(() => {
            ctrl.abort();
            if (active(tst.doc)) fire(tst, 'ToolCancelEvent', 'toolcancel', { toolName: name });
          });
        };
        const onAbort = () => cancelNow(signal.reason);
        if (signal) signal.addEventListener('abort', onAbort, { once: true });
        st.outgoing.add(inv);
        tst.incoming.add(inv);
        cdp.inv.set(invocationId, () => cancelNow(dex('The tool invocation was canceled.', 'AbortError', st)));
        cdp.last = invocationId;
        emit('WebMCP.toolInvoked', { invocationId, toolName: name, frameId, input: args });
        let ret;
        try {
          ret = rec.execute(args, { signal: ctrl.signal });
        } catch (e) {
          if (!active(tst.doc)) {
            done(reject, dex(`${what}: the tool document was detached.`, 'AbortError', st), 'Canceled', {});
            return;
          }
          const rDomEx = realmOf(st).DOMException || g.DOMException;
          const isDom = e instanceof g.DOMException || e instanceof rDomEx;
          const errOut = rec.isDeclarative && isDom && (e.name === 'DataError' || e.name === 'AbortError' || e.name === 'InvalidStateError' || e.name === 'OperationError')
            ? dex(e.message, e.name, st) : opErr('the tool threw an exception.');
          done(reject, errOut, 'Error', { errorText: 'the tool threw an exception' });
          return;
        }
        if (!active(tst.doc)) { done(reject, dex(`${what}: the tool document was detached.`, 'AbortError', st), 'Canceled', {}); return; }
        fire(tst, 'ToolActivatedEvent', 'toolactivated', { toolName: name });
        P.resolve(ret).then((v) => {
          let text;
          try { text = toJsonResult(v); } catch (e) { done(reject, opErr('the tool result is not serializable.'), 'Error', { errorText: 'the tool result is not serializable' }); return; }
          done(resolve, text, 'Completed', { output: text });
        }, (e) => {
          if (!active(tst.doc)) {
            done(reject, dex(`${what}: the tool document was detached.`, 'AbortError', st), 'Canceled', {});
            return;
          }
          const rDomEx = realmOf(st).DOMException || g.DOMException;
          const isDom = e instanceof g.DOMException || e instanceof rDomEx;
          const errOut = rec.isDeclarative && isDom && (e.name === 'DataError' || e.name === 'AbortError' || e.name === 'InvalidStateError' || e.name === 'OperationError')
            ? dex(e.message, e.name, st) : opErr('the tool rejected.');
          done(reject, errOut, 'Error', { errorText: 'the tool rejected' });
        });
      });
    } catch (e) { return P.reject(e); }
  };

  const handlerPair = (type) => ({
    get: function () { return need(this).on[type] || null; },
    set: function (v) {
      const st = need(this);
      st.on[type] = typeof v === 'function' ? v : null;
    },
  });
  api.handlers = { toolchange: handlerPair('toolchange'), toolactivated: handlerPair('toolactivated'), toolcancel: handlerPair('toolcancel') };

  const seedTopDoc = () => {
    if (g.isSecureContext !== false && g.document) {
      try { forDoc(g.document); } catch (e) { /* opaque or detached */ }
    }
    if (forms) for (const o of Array.from(live)) if (active(o.doc)) forms.discover(o);
  };

  api.cdp = ObjFreeze({
    tools() {
      seedTopDoc();
      const out = [];
      for (const o of live) {
        if (!active(o.doc)) continue;
        for (const rec of o.tools.values()) {
          rec._cdpSent = true;
          out.push(describeTool(rec));
        }
      }
      return out;
    },
    flushUnannounced() {
      seedTopDoc();
      const out = [];
      for (const o of live) {
        if (!active(o.doc)) continue;
        for (const rec of o.tools.values()) {
          if (!rec._cdpSent) {
            rec._cdpSent = true;
            out.push(describeTool(rec));
          }
        }
      }
      return out;
    },
    invoke(frameId, toolName, input) {
      seedTopDoc();
      for (const o of live) {
        if (!active(o.doc) || frameIdOf(o.doc) !== frameId) continue;
        const rec = o.tools.get(toolName);
        if (!rec) continue;
        cdp.last = null;
        const p = api.executeTool.call(o.mc, makeToolObj(rec, o), input);
        p.then(undefined, () => {});
        if (cdp.last === null) throw new ErrC('The tool could not be invoked');
        return cdp.last;
      }
      throw new ErrC('No tool named ' + toolName + ' in that frame');
    },
    cancel(invocationId) {
      const c = cdp.inv.get(invocationId);
      if (!c) return false;
      c();
      return true;
    },
    onUnload(doc, isDetach) {
      const mc = doc && docs.get(doc);
      const st = mc && states.get(mc);
      if (!st) return;
      st.unloaded = true;
      if (isDetach) st.detached = true;
      live.delete(st);
      st.tools.clear();
      for (const inv of ArrayFrom(st.outgoing)) {
        try { inv.onCallerUnload(); } catch (e) {}
      }
      for (const inv of ArrayFrom(st.incoming)) {
        try { inv.onTargetUnload(); } catch (e) {}
      }
    },
  });

  forms = formsFactory({ g, P, MapC, SetC, WM, forDoc, fire, active, dex, trust, nameOk, setActive, emit,
    describeTool, peers, visible, topOf, later, MAX_TOOLS_PER_DOC, MAX_TOOL_META_BYTES });
  api.submitEvent = forms.submitEvent;

  api.docGetter = function () {
    if (!isObj(this)) throw new TypeError('Illegal invocation');
    if (g.isSecureContext === false) return undefined;
    return forDoc(this);
  };
  return api;
})
"##;
