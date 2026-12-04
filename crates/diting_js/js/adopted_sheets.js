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
  const tokenForHostRules = (hostKey) => {
    let token = hostGroupTokens.get(hostKey);
    if (!token) {
      token = 's' + (++hostSeq);
      hostGroupTokens.set(hostKey, token);
    }
    return token;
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
  let lastText = '';
  const sync = () => {
    const emitted = [];
    for (const o of owners) {
      const isShadow = !!(o && o.host && o.host.nodeType === 1);
      const hostTokens = isShadow ? [] : null;
      const hostTokenSet = isShadow ? new Set() : null;
      for (const sheet of ownerSheets(o)) {
        if (!sheet || sheet.disabled) continue;
        const rules = sheet._rules || [];
        if (!rules.length) continue;
        if (isShadow) {
          let hostParts = null;
          for (const r of rules) {
            const t = r.cssText;
            if (t && HOST_RE.test(t)) {
              HOST_RE.lastIndex = 0;
              if (!hostParts) hostParts = [];
              hostParts.push(t);
            }
          }
          let scope = '';
          if (hostParts) {
            const token = tokenForHostRules(hostParts.join('\n'));
            if (!hostTokenSet.has(token)) {
              hostTokenSet.add(token);
              hostTokens.push(token);
            }
            scope = '[data-diting-css-host~="' + token + '"]';
          }
          for (const r of rules) {
            const t = r.cssText;
            if (!t) continue;
            emitted.push(scope && HOST_RE.test(t) ? (HOST_RE.lastIndex = 0, t.replace(HOST_RE, scope)) : t);
            HOST_RE.lastIndex = 0;
          }
        } else {
          for (const r of rules) {
            if (r.cssText) emitted.push(r.cssText);
          }
        }
      }
      if (isShadow) setHostAttr(o.host, hostTokens);
    }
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
    const list = Array.from(sheets || []);
    if (list.length) {
      owners.add(owner);
    } else {
      owners.delete(owner);
      if (owner && owner.host && owner.host.nodeType === 1) setHostAttr(owner.host, []);
    }
    owner._adoptedStyleSheets = list;
    sync();
    return list;
  };
  // A sheet already adopted changes: push the new text. The check is cheap
  // when nothing is adopted.
  for (const m of ['insertRule', 'deleteRule', 'replace', 'replaceSync', 'addRule', 'removeRule']) {
    const orig = CSSStyleSheet.prototype[m];
    if (typeof orig !== 'function') continue;
    const wrapped = {
      [m](...args) {
        const r = orig.apply(this, args);
        if (owners.size) sync();
        return r;
      },
    }[m];
    Object.defineProperty(CSSStyleSheet.prototype, m, { value: wrapped, writable: true, configurable: true });
    _markNative(CSSStyleSheet.prototype[m]);
  }
})();
