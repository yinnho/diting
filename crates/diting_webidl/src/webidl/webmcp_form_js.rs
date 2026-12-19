//! Script half of the WebMCP declarative API: `<form toolname tooldescription>`
//! tools, registered in the same per-document registry as the imperative ones
//! (`webmcp_js.rs`).
//!
//! The factory receives the registry's internals from the imperative factory
//! and hands back `{ attach, discover, submitEvent }`:
//!
//! - `attach(state)` runs once per document state: an initial scan plus one
//!   `MutationObserver` on the document. Nothing is hooked into the DOM
//!   mutation paths themselves, so a page that never touches
//!   `document.modelContext` pays nothing; the observer only exists once the
//!   registry does, and its callback bails out early when the document has no
//!   tool form.
//! - `discover(state)` makes every same-origin frame of the tree visible to
//!   the registry (frames whose `modelContext` was never touched included) and
//!   re-reconciles, so `getTools()` is exact even before the observer's
//!   microtask has run.
//! - `submitEvent` carries `SubmitEvent.prototype.agentInvoked` /
//!   `respondWith()`.
//!
//! A form's tool is derived from its attributes and controls: `reconcile`
//! diffs the wanted tool set against what is registered and announces any
//! difference as a single `toolchange` per document.

pub(super) const WEBMCP_FORMS_JS: &str = r##"
(function (core) {
  'use strict';
  const { g, P, MapC, SetC, WM, forDoc, fire, active, dex, trust, nameOk, setActive, emit,
    describeTool, peers, visible, topOf, later, MAX_TOOLS_PER_DOC, MAX_TOOL_META_BYTES } = core;
  const stringify = g.JSON.stringify;
  const ArrIncludes = g.Array.prototype.includes;
  const StrSplit = g.String.prototype.split;
  const MAX_FORM_CONTROLS = 256;
  const unknown = (m) => dex(`Failed to execute 'executeTool' on 'ModelContext': ${m}`, 'OperationError');
  const dataErr = (m) => dex(`Failed to execute 'executeTool' on 'ModelContext': ${m}`, 'DataError');
  const abortErr = (m, st) => dex(`Failed to execute 'executeTool' on 'ModelContext': ${m}`, 'AbortError', st);
  const norm = (s) => String(s).replace(/\s+/g, ' ').trim();
  const agent = new WM();

  // ---- eligibility -------------------------------------------------------
  const eligible = (doc) => {
    try {
      const w = doc.defaultView;
      if (!w) return false;
      const fe = w.frameElement;
      if (fe) {
        let sb = fe.getAttribute('sandbox');
        if (sb === null && fe.sandbox !== undefined && String(fe.sandbox) !== '') sb = String(fe.sandbox);
        if (sb !== null && !ArrIncludes.call(StrSplit.call(sb, /\s+/), 'allow-scripts')) return false;
      }
      return true;
    } catch (e) { return false; }
  };

  // ---- schema derivation -------------------------------------------------
  const KNOWN = new SetC(['text', 'search', 'tel', 'url', 'email', 'password', 'number', 'range', 'date',
    'datetime-local', 'month', 'week', 'time', 'color', 'checkbox', 'radio', 'hidden', 'submit', 'reset',
    'button', 'image', 'file']);
  const SKIP = new SetC(['submit', 'reset', 'button', 'image', 'file', 'password']);
  const PATTERN_TYPES = new SetC(['text', 'search', 'tel', 'url', 'email', 'hidden', 'number', 'range']);
  const WRITABLE = new SetC(['text', 'search', 'tel', 'url', 'email', 'number', 'date', 'datetime-local',
    'month', 'week', 'time']);

  const typeOf = (c) => {
    const t = (c.getAttribute('type') || 'text').trim().toLowerCase();
    return KNOWN.has(t) ? t : 'text';
  };
  const compile = (p) => {
    try { return new g.RegExp(`^(?:${p})$`, 'v'); } catch (e) { /* fall back to the u flag */ }
    try { return new g.RegExp(`^(?:${p})$`, 'u'); } catch (e) { return null; }
  };
  const num = (v) => {
    if (v === null || String(v).trim() === '') return null;
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  };

  const controlsOf = (form) => {
    let els;
    try { els = Array.from(form.elements); } catch (e) { els = []; }
    if (els.length === 0) els = Array.from(form.querySelectorAll('input, select, textarea'));
    return els.filter((c) => c.localName === 'input' || c.localName === 'select' || c.localName === 'textarea');
  };

  const labelNodes = (c) => {
    try {
      if (c.labels) return Array.from(c.labels);
    } catch (e) { /* manual fallback */ }
    const out = [];
    const doc = c.ownerDocument;
    if (c.id) {
      for (const l of doc.querySelectorAll('label')) if (l.getAttribute('for') === c.id) out.push(l);
    }
    const anc = c.closest('label');
    if (anc && !out.includes(anc) && !anc.hasAttribute('for')) out.push(anc);
    return out;
  };
  const CONTROL_TAGS = new SetC(['input', 'select', 'textarea', 'button', 'output', 'meter', 'progress']);
  const textOfLabel = (n) => {
    let s = '';
    for (const k of Array.from(n.childNodes)) {
      if (k.nodeType === 3) s += k.nodeValue;
      else if (k.nodeType === 1 && !CONTROL_TAGS.has(k.localName)) s += ' ' + textOfLabel(k) + ' ';
    }
    return s;
  };
  const labelText = (c) => labelNodes(c).map((l) => norm(textOfLabel(l))).filter((t) => t !== '').join('; ');
  const describeOf = (c) => {
    const a = c.getAttribute('toolparamdescription');
    if (a !== null) return a;
    const l = labelText(c);
    if (l !== '') return l;
    const aria = c.getAttribute('aria-description');
    return aria !== null ? aria : undefined;
  };

  const timeTail = (c) => {
    const s = Number(c.getAttribute('step'));
    const sec = '([01][0-9]|2[0-3]):[0-5][0-9]';
    if (c.getAttribute('step') === null || !(s > 0) || s % 60 === 0) return sec;
    if (Number.isInteger(s)) return sec + '(:[0-5][0-9])?';
    return sec + '(:[0-5][0-9](\\.[0-9]{1,3})?)?';
  };
  const FORMATS = {
    date: () => 'date',
    'datetime-local': (c) => '^[0-9]{4}-(0[1-9]|1[0-2])-[0-9]{2}T' + timeTail(c) + '$',
    month: () => '^[0-9]{4}-(0[1-9]|1[0-2])$',
    week: () => '^[0-9]{4}-W(0[1-9]|[1-4][0-9]|5[0-3])$',
    time: (c) => '^' + timeTail(c) + '$',
    color: () => '^#[0-9a-zA-Z]{6}$',
  };

  // One entry per usable name: { name, kind, ctls }.
  const collect = (form) => {
    const order = [];
    const by = new MapC();
    let seenControls = 0;
    for (const c of controlsOf(form)) {
      if (++seenControls > MAX_FORM_CONTROLS) break;
      const name = c.getAttribute('name');
      if (!name) continue;
      if (c.hasAttribute('disabled')) continue;
      let kind = c.localName;
      if (kind === 'input') {
        kind = typeOf(c);
        if (SKIP.has(kind)) continue;
        if (kind === 'hidden' && !c.hasAttribute('toolparamdescription')) continue;
        if (c.hasAttribute('readonly') && WRITABLE.has(kind)) continue;
      } else if (kind === 'textarea' && c.hasAttribute('readonly')) continue;
      let e = by.get(name);
      if (!e) { e = { name, ctls: [], kinds: [] }; by.set(name, e); order.push(e); }
      e.ctls.push(c);
      e.kinds.push(kind);
    }
    const out = [];
    for (const e of order) {
      const kind = e.kinds[0];
      if (e.ctls.length > 1 && !(e.kinds.every((k) => k === kind) && (kind === 'radio' || kind === 'checkbox'))) continue;
      if (e.ctls.length === 1 && kind === 'select' && e.ctls[0].multiple) { e.kind = 'selectmulti'; }
      else if (e.ctls.length > 1 && kind === 'checkbox') e.kind = 'checkgroup';
      else e.kind = kind;
      out.push(e);
    }
    return out;
  };

  const optionItems = (items) => items.map(({ value, title }) => {
    const o = { type: 'string', const: value };
    if (title) o.title = title;
    return o;
  });
  const enumSchema = (items) => ({ type: 'string', anyOf: optionItems(items), enum: items.map((i) => i.value) });

  const propertyOf = (e) => {
    const c = e.ctls[0];
    const k = e.kind;
    const desc = describeOf(c);
    let p;
    if (k === 'radio') {
      p = enumSchema(e.ctls.map((r) => ({ value: r.value, title: labelText(r) })));
      return p;
    }
    if (k === 'checkgroup') {
      p = { type: 'array', items: enumSchema(e.ctls.map((r) => ({ value: r.value, title: labelText(r) }))), uniqueItems: true };
      return p;
    }
    if (k === 'checkbox') p = { type: 'boolean' };
    else if (k === 'select' || k === 'selectmulti') {
      const items = Array.from(c.options).map((o) => ({ value: o.value, title: norm(o.text) }));
      if (k === 'select') p = enumSchema(items);
      else p = { type: 'array', items: enumSchema(items), uniqueItems: true };
    } else if (k === 'number' || k === 'range') {
      p = { type: 'number' };
      let min = num(c.getAttribute('min')), max = num(c.getAttribute('max'));
      if (k === 'range') { if (min === null) min = 0; if (max === null) max = 100; }
      if (min !== null) p.minimum = min;
      if (max !== null) p.maximum = max;
      const sa = c.getAttribute('step');
      let step = 1, any = false;
      if (sa !== null) {
        if (sa.trim().toLowerCase() === 'any') any = true;
        else { const s = parseFloat(sa); if (s > 0 && Number.isFinite(s)) step = s; }
      }
      if (!any) {
        const q = (min === null ? 0 : min) / step;
        if (Math.abs(q - Math.round(q)) < 1e-9) p.multipleOf = step;
      }
    } else if (FORMATS[k]) {
      p = { type: 'string', format: FORMATS[k](c) };
    } else p = { type: 'string' };
    if (PATTERN_TYPES.has(k)) {
      const pat = c.getAttribute('pattern');
      if (pat !== null && compile(pat)) p.pattern = pat;
    }
    let d = desc;
    if (k === 'date') {
      const hint = "Dates MUST be provided in 'YYYY-MM-DD' format.";
      d = d === undefined || d === '' ? hint : `${d} ${hint}`;
    }
    if (d !== undefined && d !== '') p.description = d;
    return p;
  };

  const planOf = (form) => {
    const entries = collect(form);
    const properties = {};
    const required = [];
    for (const e of entries) {
      properties[e.name] = propertyOf(e);
      if (e.ctls.some((c) => c.hasAttribute('required'))) required.push(e.name);
    }
    const byName = new MapC(entries.map((e) => [e.name, e]));
    return { entries, byName, schema: { type: 'object', properties, required } };
  };

  // ---- registry reconciliation -------------------------------------------
  const wanted = (st) => {
    const out = [];
    const seen = new SetC();
    let list;
    try { list = st.doc.querySelectorAll('form[toolname]'); } catch (e) { return out; }
    for (const f of list) {
      if (out.length >= MAX_TOOLS_PER_DOC) break;
      const name = f.getAttribute('toolname');
      const description = f.getAttribute('tooldescription');
      if (name === null || description === null || !nameOk(name)) continue;
      if (st.rejected && st.rejected.has(f)) continue;
      if (seen.has(name)) {
        if (st.rejected) st.rejected.add(f);
        continue;
      }
      const owner = st.tools.get(name);
      if (owner && owner.form !== f) {
        if (st.rejected) st.rejected.add(f);
        continue;
      }
      seen.add(name);
      const title = (f.getAttribute('tooltitle') || '').toWellFormed();
      const plan = planOf(f);
      const schema = stringify(plan.schema);
      if (name.length + description.length + title.length + (schema ? schema.length : 0) > MAX_TOOL_META_BYTES) continue;
      // Attributes the schema ignores for some kinds (a radio's description)
      // still count as a change of the tool.
      const deps = stringify(plan.entries.map((e) => [e.name, e.kind, e.ctls.map(describeOf)]));
      const autosubmit = f.hasAttribute('toolautosubmit');
      out.push({ form: f, name, description, title, schema, autosubmit,
        sig: stringify([name, description, title, schema, autosubmit, deps]) });
    }
    return out;
  };

  const announce = (owner, removed, added) => {
    for (const r of removed) emit('WebMCP.toolsRemoved', { tools: [describeTool(r)] });
    for (const r of added) {
      r._cdpSent = true;
      emit('WebMCP.toolsAdded', { tools: [describeTool(r)] });
    }
    const all = removed.concat(added);
    for (const o of peers(owner)) {
      if (o === owner || all.some((r) => visible(r, o, true))) fire(o, 'Event', 'toolchange');
    }
  };

  const reconcile = (st, announceChanges) => {
    if (!st.declared || !st.eligible || !active(st.doc)) return;
    const want = wanted(st);
    const wantBy = new MapC(want.map((w) => [w.form, w]));
    const removed = [], added = [];
    for (const [form, rec] of Array.from(st.declared)) {
      const w = wantBy.get(form);
      if (w && w.sig === rec.sig) continue;
      st.declared.delete(form);
      if (st.tools.get(rec.name) === rec) st.tools.delete(rec.name);
      removed.push(rec);
    }
    for (const w of want) {
      if (st.declared.has(w.form)) continue;
      if (st.tools.has(w.name)) continue;
      if (st.tools.size >= MAX_TOOLS_PER_DOC) break;
      const rec = { state: st, name: w.name, description: w.description, title: w.title, annotations: undefined,
        schema: w.schema, exposed: [], signal: undefined, form: w.form, sig: w.sig, isDeclarative: true, execute: null };
      rec.execute = (args, opts) => execute(st, rec, args, opts);
      st.declared.set(w.form, rec);
      st.tools.set(w.name, rec);
      added.push(rec);
    }
    for (const [form, ex] of Array.from(st.pending)) {
      if (!ex.responded && !ex.ev && (!form.isConnected || !st.declared.has(form))) {
        ex.cancel(abortErr('the declarative tool was unregistered.', st));
        const tn = ex.toolName;
        later(() => { if (active(st.doc)) fire(st, 'ToolCancelEvent', 'toolcancel', { toolName: tn }); });
      } else if (!ex.responded && !form.isConnected) {
        ex.cancel(abortErr('the form was removed.', st));
      }
    }
    if (announceChanges && (removed.length || added.length)) announce(st, removed, added);
  };

  const WATCH = ['toolname', 'tooldescription', 'tooltitle', 'toolautosubmit', 'toolparamdescription', 'name',
    'type', 'required', 'pattern', 'min', 'max', 'step', 'multiple', 'value', 'disabled', 'readonly', 'id',
    'for', 'aria-description', 'label', 'form'];
  const attach = (st) => {
    st.declared = new MapC();
    st.pending = new MapC();
    st.rejected = new g.WeakSet();
    st.watchedFrames = new g.WeakSet();
    st.eligible = eligible(st.doc);
    if (!st.eligible) return;
    const attachFrameDoc = (el) => {
      try {
        const d = el && el._iframeDoc;
        if (d && d !== st.doc) forDoc(d);
      } catch (e) { /* cross-origin */ }
    };
    const watchFrame = (el) => {
      if (!el || st.watchedFrames.has(el)) return;
      st.watchedFrames.add(el);
      attachFrameDoc(el);
      try { el.addEventListener('load', () => attachFrameDoc(el)); } catch (e) { /* ignore */ }
    };
    try {
      for (const f of st.doc.querySelectorAll('iframe, frame')) watchFrame(f);
    } catch (e) { /* ignore */ }
    reconcile(st, false);
    const MO = g.MutationObserver;
    if (typeof MO !== 'function') return;
    const mo = new MO((records) => {
      try {
        if (records) {
          for (const mr of records) {
            if (st.rejected && mr.target) {
              st.rejected.delete(mr.target);
              if (typeof mr.target.closest === 'function') {
                const anc = mr.target.closest('form');
                if (anc) st.rejected.delete(anc);
              }
            }
            if (mr.addedNodes) {
              for (const n of mr.addedNodes) {
                if (st.rejected) st.rejected.delete(n);
                if (n && (n.localName === 'iframe' || n.localName === 'frame')) watchFrame(n);
                if (n && typeof n.querySelectorAll === 'function') {
                  if (st.rejected) {
                    for (const cf of n.querySelectorAll('form[toolname]')) st.rejected.delete(cf);
                  }
                  for (const fr of n.querySelectorAll('iframe, frame')) watchFrame(fr);
                }
              }
            }
          }
        }
        if (st.declared.size === 0 && st.pending.size === 0 && !st.doc.querySelector('form[toolname]')) return;
        reconcile(st, true);
      } catch (e) { /* a detached document */ }
    });
    mo.observe(st.doc, { childList: true, subtree: true, attributes: true, attributeFilter: WATCH });
  };

  const discover = (st) => {
    try {
      const top = topOf(st.doc);
      if (!top) return;
      const walk = (doc, depth) => {
        if (depth > 8) return;
        let frames;
        try { frames = doc.querySelectorAll('iframe, frame'); } catch (e) { return; }
        for (const el of frames) {
          let d = null;
          try { d = el.contentDocument; } catch (e) { d = null; }
          if (d && d !== doc) { try { forDoc(d); } catch (e) { /* skip */ } walk(d, depth + 1); }
        }
      };
      walk(top.document, 0);
      forDoc(top.document);
    } catch (e) { /* best effort */ }
    for (const o of peers(st)) { try { reconcile(o, true); } catch (e) { /* keep going */ } }
  };

  // ---- execution ---------------------------------------------------------
  const submitterOf = (form) => {
    for (const c of Array.from(form.elements)) {
      if (c.hasAttribute('disabled')) continue;
      if (c.localName === 'button') {
        const t = (c.getAttribute('type') || 'submit').toLowerCase();
        if (t === 'submit') return c;
      } else if (c.localName === 'input') {
        const t = typeOf(c);
        if (t === 'submit' || t === 'image') return c;
      }
    }
    return null;
  };

  const str = (v, what) => {
    if (typeof v === 'string') return v;
    if (typeof v === 'number' || typeof v === 'boolean' || typeof v === 'bigint') return String(v);
    if (v === null || v === undefined) return '';
    throw unknown(`'${what}' must be a primitive value.`);
  };
  const bool = (v, what) => {
    if (typeof v === 'boolean') return v;
    if (typeof v === 'number') return v !== 0;
    if (typeof v === 'string') return !['', 'false', '0', 'no', 'off'].includes(v.trim().toLowerCase());
    if (v === null || v === undefined) return false;
    throw unknown(`'${what}' must be a boolean.`);
  };
  const list = (v, what) => {
    if (Array.isArray(v)) return v.map((x) => str(x, what));
    return [str(v, what)];
  };

  // Resolves every argument to a closure that applies it; throws before any
  // control is touched when an argument is unusable.
  const fillOps = (plan, args) => {
    const ops = [];
    for (const key of Object.keys(args)) {
      const e = plan.byName.get(key);
      if (!e) throw dataErr(`the form has no parameter '${key}'.`);
      const v = args[key];
      const c = e.ctls[0];
      switch (e.kind) {
        case 'checkbox': {
          const want = bool(v, key);
          ops.push(() => { if (c.checked === want) return false; c.checked = want; return [c]; });
          break;
        }
        case 'checkgroup': {
          const want = list(v, key);
          for (const w of want) if (!e.ctls.some((x) => x.value === w)) throw dataErr(`'${w}' is not an option of '${key}'.`);
          ops.push(() => {
            const changed = [];
            for (const x of e.ctls) {
              const on = want.includes(x.value);
              if (x.checked !== on) { x.checked = on; changed.push(x); }
            }
            return changed.length ? changed : false;
          });
          break;
        }
        case 'radio': {
          const w = str(v, key);
          const target = e.ctls.find((x) => x.value === w);
          if (!target) throw dataErr(`'${w}' is not an option of '${key}'.`);
          ops.push(() => {
            if (target.checked) return false;
            target.checked = true;
            return [target];
          });
          break;
        }
        case 'select': {
          const w = str(v, key);
          const opt = Array.from(c.options).find((o) => o.value === w);
          if (!opt) throw dataErr(`'${w}' is not an option of '${key}'.`);
          ops.push(() => {
            if (opt.selected && c.value === w) return false;
            opt.selected = true;
            return [c];
          });
          break;
        }
        case 'selectmulti': {
          const want = list(v, key);
          const opts = Array.from(c.options);
          for (const w of want) if (!opts.some((o) => o.value === w)) throw dataErr(`'${w}' is not an option of '${key}'.`);
          ops.push(() => {
            let changed = false;
            for (const o of opts) {
              const on = want.includes(o.value);
              if (o.selected !== on) { o.selected = on; changed = true; }
            }
            return changed ? [c] : false;
          });
          break;
        }
        default: {
          const s = str(v, key);
          ops.push(() => { if (c.value === s) return false; c.value = s; return [c]; });
        }
      }
    }
    return ops;
  };
  const fireInputChange = (c) => {
    for (const type of ['input', 'change']) {
      const ev = type === 'input' && typeof g.InputEvent === 'function'
        ? new g.InputEvent(type, { bubbles: true }) : new g.Event(type, { bubbles: true });
      trust(ev);
      c.dispatchEvent(ev);
    }
  };

  const invalid = (plan) => {
    for (const e of plan.entries) {
      const c = e.ctls[0];
      if (e.kind === 'radio') {
        if (e.ctls.some((x) => x.hasAttribute('required')) && !e.ctls.some((x) => x.checked)) return true;
        continue;
      }
      if (e.kind === 'checkgroup') continue;
      if (c.hasAttribute('required')) {
        if (e.kind === 'checkbox' ? !c.checked : (c.value === '' || c.value === null)) return true;
      }
      if (e.kind === 'select' || e.kind === 'selectmulti' || e.kind === 'checkbox') continue;
      const v = c.value;
      if (v === '' || v === undefined) continue;
      const pat = c.getAttribute('pattern');
      if (pat !== null && PATTERN_TYPES.has(e.kind)) { const re = compile(pat); if (re && !re.test(v)) return true; }
      if (e.kind === 'number' || e.kind === 'range') {
        const n = Number(v), mn = num(c.getAttribute('min')), mx = num(c.getAttribute('max'));
        if (Number.isNaN(n) || (mn !== null && n < mn) || (mx !== null && n > mx)) return true;
      }
      if (c.validity && c.validity.valid === false) return true;
    }
    return false;
  };

  const execute = (st, rec, args, opts) => {
    const form = rec.form;
    const doc = st.doc;
    if (!form.isConnected || !active(doc)) throw dex('the form is not connected.', 'InvalidStateError', st);
    const plan = planOf(form);
    const ops = fillOps(plan, args);
    const prev = st.pending.get(form);
    if (prev) prev.cancel(unknown('the form was driven by another invocation.'));
    for (const op of ops) {
      const changed = op();
      if (changed) for (const c of changed) fireInputChange(c);
    }
    if (!active(doc) || !form.isConnected) throw abortErr('the form was detached.', st);
    const button = submitterOf(form);
    return new P((resolve, reject) => {
      const ex = { form, button, toolName: rec.name, navigated: false, settled: false, responded: false, respond: null, ev: null, driving: false, closed: false };
      const signal = opts && opts.signal;
      const finish = () => {
        ex.closed = true;
        if (st.pending.get(form) === ex) st.pending.delete(form);
        try { doc.removeEventListener('submit', ex.cap, true); } catch (e) { /* gone */ }
        try { form.removeEventListener('reset', ex.reset); } catch (e) { /* gone */ }
        try { if (ex.shadowed) delete form.submit; } catch (e) { /* gone */ }
        try { setActive(form, false, false); if (button) setActive(button, true, false); } catch (e) { /* gone */ }
      };
      const settle = (fn, v) => {
        if (ex.settled) return;
        ex.settled = true;
        finish();
        fn(v);
      };
      ex.cancel = (err) => settle(reject, err);
      const outcome = (ev) => {
        ex.closed = true;
        try { if (ex.shadowed) { delete form.submit; ex.shadowed = false; } } catch (e) { /* gone */ }
        if (ex.settled) return;
        if (!ev.defaultPrevented) { settle(resolve, undefined); return; }
        if (!ex.respond && ex.navigated) { settle(resolve, undefined); return; }
        if (!ex.respond) { settle(reject, unknown('the submit event was canceled without respondWith().')); return; }
        ex.respond.then((v) => settle(resolve, v), () => settle(reject, unknown('the submission was rejected.')));
      };
      ex.cap = (ev) => {
        if (ev.target !== form) return;
        if (!(ex.driving || !button || ev.submitter === button)) return;
        ex.ev = ev;
        ex.closed = false;
        // A handler that cancels the event and navigates with form.submit()
        // still completes the invocation (with no result).
        try {
          const real = form.submit;
          if (typeof real === 'function' && !Object.prototype.hasOwnProperty.call(form, 'submit')) {
            Object.defineProperty(form, 'submit', { configurable: true, writable: true, enumerable: false,
                value: function () { ex.navigated = true; return real.apply(this, arguments); } });
            ex.shadowed = true;
          }
        } catch (e) { /* leave submit() alone */ }
        agent.set(ev, ex);
        P.resolve().then(() => outcome(ev));
      };
      ex.reset = () => { if (!ex.responded) ex.cancel(abortErr('the form was reset.', st)); };
      doc.addEventListener('submit', ex.cap, true);
      form.addEventListener('reset', ex.reset);
      if (signal) signal.addEventListener('abort', () => ex.cancel(dex('The tool invocation was canceled.', 'AbortError', st)), { once: true });
      st.pending.set(form, ex);
      setActive(form, false, true);
      if (button) setActive(button, true, true);
      if (form.hasAttribute('toolautosubmit')) {
        P.resolve().then(() => {
          if (ex.settled) return;
          try {
            if (!form.isConnected || !active(doc)) throw unknown('the form was detached.');
            if (invalid(plan)) throw unknown('the form values fail validation.');
            ex.driving = true;
            try { if (button) form.requestSubmit(button); else form.requestSubmit(); } finally { ex.driving = false; }
            if (!ex.ev) throw unknown('the form did not submit.');
          } catch (e) {
            const winDomEx = st.win && st.win.DOMException;
            const isDomEx = e instanceof g.DOMException || (typeof winDomEx === 'function' && e instanceof winDomEx);
            ex.cancel(isDomEx ? e : unknown('the form could not be submitted.'));
          }
        });
      } else if (button) {
        try { button.focus(); } catch (e) { /* not focusable */ }
      }
    });
  };

  const submitEvent = {
    agentInvoked() {
      if (!(this instanceof g.SubmitEvent)) throw new TypeError('Illegal invocation');
      return agent.has(this);
    },
    respondWith(promise) {
      if (!(this instanceof g.SubmitEvent)) throw new TypeError('Illegal invocation');
      if (arguments.length < 1) throw new TypeError("Failed to execute 'respondWith' on 'SubmitEvent': 1 argument required, but only 0 present.");
      const what = "Failed to execute 'respondWith' on 'SubmitEvent'";
      const ex = agent.get(this);
      if (!ex) throw dex(`${what}: the submission was not invoked by an agent.`, 'InvalidStateError');
      if (this.eventPhase === 0 || ex.closed) throw dex(`${what}: the event is no longer being dispatched.`, 'InvalidStateError');
      if (!this.defaultPrevented) throw dex(`${what}: preventDefault() must be called first.`, 'InvalidStateError');
      if (ex.respond) throw dex(`${what}: respondWith() was already called.`, 'InvalidStateError');
      ex.respond = P.resolve(promise);
      ex.respond.then(undefined, () => {});
      ex.responded = true;
    },
  };

  return { attach, discover, submitEvent };
})
"##;
