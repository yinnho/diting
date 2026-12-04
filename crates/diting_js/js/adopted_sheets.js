// Constructable stylesheets (split from bootstrap.js): `new CSSStyleSheet()`
// sheets adopted through document/shadowRoot.adoptedStyleSheets join the
// cascade. The engine's style pool is built natively from the DOM, so the
// adopted sheets' text is parked in the native ext-sheet table under a
// reserved key (ext_sheet_put also drops the layout cache) and re-parked
// whenever an adopting list or an adopted sheet's rules change. Shadow-root
// adoption joins the same global pool the shadow <style> blocks already use.
(() => {
  const owners = new Set();
  const ownerSheets = (o) => o._adoptedStyleSheets || [];
  // The cascade has one sheet pool and does not match :host. Shadow roots
  // adopting identical `:host` rule blocks share one group token on a
  // space-separated `data-diting-css-host` attribute (`[data-diting-css-host~="sN"]`),
  // so 100 instances of the same web component emit ONE scoped `:host` rule
  // and ONE copy of shared non-`:host` rules instead of 100 duplicates.
  const HOST_RE = /:host(?![\w(-])/g;
  let hostSeq = 0;
  const hostGroupTokens = new Map();
  // Per-sheet cached analysis (invalidated when CSSStyleSheet mutator runs).
  const sheetCache = new WeakMap();
  const tokenForHostRules = (hostKey) => {
    let token = hostGroupTokens.get(hostKey);
    if (!token) {
      token = 's' + (++hostSeq);
      hostGroupTokens.set(hostKey, token);
    }
    return token;
  };
  const analyzeSheet = (sheet) => {
    let info = sheetCache.get(sheet);
    if (info) return info;
    const rules = sheet._rules || [];
    let hostParts = null;
    for (const r of rules) {
      const t = r.cssText;
      if (t && HOST_RE.test(t)) {
        HOST_RE.lastIndex = 0;
        if (!hostParts) hostParts = [];
        hostParts.push(t);
      }
    }
    const token = hostParts ? tokenForHostRules(hostParts.join('\n')) : '';
    const scope = token ? '[data-diting-css-host~="' + token + '"]' : '';
    const docLines = [];
    const shadowLines = [];
    for (const r of rules) {
      const t = r.cssText;
      if (!t) continue;
      docLines.push(t);
      shadowLines.push(scope && HOST_RE.test(t) ? (HOST_RE.lastIndex = 0, t.replace(HOST_RE, scope)) : t);
      HOST_RE.lastIndex = 0;
    }
    info = { token, docLines, shadowLines };
    sheetCache.set(sheet, info);
    return info;
  };
  const setHostAttr = (host, tokens) => {
    const next = tokens.length ? tokens.join(' ') : '';
    if ((host._ditingCssHost || '') === next) return;
    try { host._ditingCssHost = next; } catch (e) {}
    try {
      if (next) host.setAttribute('data-diting-css-host', next);
      else host.removeAttribute('data-diting-css-host');
    } catch (e) {}
  };
  const updateOwnerHostAttr = (owner, sheets) => {
    if (!(owner && owner.host && owner.host.nodeType === 1)) return;
    const tokens = [];
    const seen = new Set();
    for (const sheet of sheets) {
      if (!sheet || sheet.disabled) continue;
      const { token } = analyzeSheet(sheet);
      if (token && !seen.has(token)) {
        seen.add(token);
        tokens.push(token);
      }
    }
    setHostAttr(owner.host, tokens);
  };
  // Track which (sheet, isShadow) pairs are already represented in `lastText`
  // so mounting component instance #2..#N with an already-adopted sheet is O(1)
  // and does not rescan all previous owners.
  let activeDocSheets = new Set();
  let activeShadowSheets = new Set();
  let lastText = '';
  const sync = () => {
    const emitted = [];
    const nextDoc = new Set();
    const nextShadow = new Set();
    for (const o of owners) {
      const isShadow = !!(o && o.host && o.host.nodeType === 1);
      const sheets = ownerSheets(o);
      if (isShadow) updateOwnerHostAttr(o, sheets);
      const activeSet = isShadow ? nextShadow : nextDoc;
      for (const sheet of sheets) {
        if (!sheet || sheet.disabled) continue;
        activeSet.add(sheet);
        const info = analyzeSheet(sheet);
        const lines = isShadow ? info.shadowLines : info.docLines;
        for (let i = 0; i < lines.length; i++) emitted.push(lines[i]);
      }
    }
    activeDocSheets = nextDoc;
    activeShadowSheets = nextShadow;
    // Keep the LAST occurrence of each identical emitted rule so cascade
    // precedence is preserved while eliminating N-way duplication across
    // shadow roots sharing the same stylesheet.
    const seen = new Set();
    const dedup = [];
    for (let i = emitted.length - 1; i >= 0; i--) {
      const line = emitted[i];
      if (!seen.has(line)) {
        seen.add(line);
        dedup.push(line);
      }
    }
    dedup.reverse();
    const text = dedup.length ? dedup.join('\n') + '\n' : '';
    if (text === lastText) return;
    lastText = text;
    try { _domRaw('ext_sheet_put', '\u0000adopted', text); } catch (e) {}
  };
  globalThis.__adoptedResync = () => { if (owners.size) sync(); };
  // Called by the Document/ShadowRoot adoptedStyleSheets setters (bootstrap).
  globalThis.__adoptedSet = (owner, sheets) => {
    for (const s of sheets || []) {
      if (!(s instanceof CSSStyleSheet)) {
        throw new TypeError("Failed to set the 'adoptedStyleSheets' property on '" + (owner.constructor && owner.constructor.name) + "': Failed to convert value to 'CSSStyleSheet'.");
      }
    }
    const prev = ownerSheets(owner);
    const list = Array.from(sheets || []);
    const isShadow = !!(owner && owner.host && owner.host.nodeType === 1);
    if (list.length) {
      owners.add(owner);
    } else {
      owners.delete(owner);
      if (isShadow) setHostAttr(owner.host, []);
    }
    owner._adoptedStyleSheets = list;
    // Fast path: fresh owner adopting sheets already emitted under the same
    // scope (e.g. shadow host #2..#150 of the same web component). Update this
    // host's attribute in O(1) without rescanning all owners.
    if (prev.length === 0 && list.length > 0) {
      const activeSet = isShadow ? activeShadowSheets : activeDocSheets;
      let allKnown = true;
      for (const s of list) {
        if (s && !s.disabled && !activeSet.has(s)) { allKnown = false; break; }
      }
      if (allKnown) {
        if (isShadow) updateOwnerHostAttr(owner, list);
        return list;
      }
    }
    sync();
    return list;
  };
  // A sheet already adopted changes: invalidate its cache and push new text.
  for (const m of ['insertRule', 'deleteRule', 'replace', 'replaceSync', 'addRule', 'removeRule']) {
    const orig = CSSStyleSheet.prototype[m];
    if (typeof orig !== 'function') continue;
    const wrapped = {
      [m](...args) {
        const r = orig.apply(this, args);
        sheetCache.delete(this);
        if (owners.size) sync();
        return r;
      },
    }[m];
    Object.defineProperty(CSSStyleSheet.prototype, m, { value: wrapped, writable: true, configurable: true });
    _markNative(CSSStyleSheet.prototype[m]);
  }
})();
