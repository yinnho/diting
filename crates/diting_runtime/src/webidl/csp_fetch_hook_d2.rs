//! Runtime `_OPS.op_fetch_url` + `globalThis.fetch` security interceptor for:
//! - RFC 9530 `Unencoded-Digest` verification (including streaming `fetch()` & workers)
//! - WICG Signature-based SRI (`Accept-Signature`, `Signature`, `Signature-Input`, `ed25519-...`)
//! - W3C `Integrity-Policy` / `Integrity-Policy-Report-Only` enforcement & reporting
//! - CSP3 `'report-sha256'` / `'report-sha384'` / `'report-sha512'` (`csp-hash` reports)
//! - CSP3 Embedded Enforcement (`Sec-Required-CSP`, `Allow-CSP-From`, subsumption)
//! - Per-iframe response header capture (`CSP`, `Integrity-Policy`, `Reporting-Endpoints`)

use crate::webidl::blob_form_d1e::{get_prop, set_prop, v8_str};
use crate::webidl::csp_report_d2::{get_priv, set_priv};
use crate::webidl::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use crate::webidl::v8_util::{
    as_arr, as_fn, as_obj, prop_map, prop_obj, prop_str, set_prop_str, webidl_cb,
};
use crate::webidl::worker_d1m::call_method;
use v8::{Local, PropertyAttribute};

const PRIV_OPS_FETCH_HOOKED: &str = "diting:ops_fetch_sec_hooked";
const PRIV_BAKED_OPS_FETCH_HOOK: &str = "diting:baked_ops_fetch_hook";
const PRIV_BAKED_EXTRA_CSP_HOOK: &str = "diting:baked_extra_csp_dom_hook";

pub(super) const FETCH_HOOK_REFS: [RawCb; 1] = [cb_fetch_sec_wrap];

const OPS_FETCH_HOOK_JS: &str = r#"
const ops = globalThis._OPS;
if (!ops || typeof ops.op_fetch_url !== 'function' || ops.__ditingSecFetchHooked) return;
Object.defineProperty(ops, '__ditingSecFetchHooked', { value: true, configurable: true });
const origOpFetch = ops.op_fetch_url.bind(ops);
Object.defineProperty(globalThis, '__diting_origOpFetch', { value: origOpFetch, configurable: true });

const pendingFetchInteg = globalThis.__diting_pendingFetchInteg || new Map();
const pendingElemMeta = globalThis.__diting_pendingElemMeta || new Map();
const iframeRespHeaders = globalThis.__diting_iframeRespHeaders || new Map();
const pendingIframeCsp = globalThis.__diting_pendingIframeCsp || new Map();
let blockedFrameSeq = 0;
if (!globalThis.__diting_pendingFetchInteg) {
  Object.defineProperty(globalThis, '__diting_pendingFetchInteg', { value: pendingFetchInteg, configurable: true });
}
if (!globalThis.__diting_pendingElemMeta) {
  Object.defineProperty(globalThis, '__diting_pendingElemMeta', { value: pendingElemMeta, configurable: true });
}
if (!globalThis.__diting_iframeRespHeaders) {
  Object.defineProperty(globalThis, '__diting_iframeRespHeaders', { value: iframeRespHeaders, configurable: true });
}
if (!globalThis.__diting_pendingIframeCsp) {
  Object.defineProperty(globalThis, '__diting_pendingIframeCsp', { value: pendingIframeCsp, configurable: true });
}

function sendIframeNetReport(doc, win, v) {
  try {
    if (!v || v._netReported) return;
    v._netReported = true;
    const ic = (doc && doc.__diting_iframeCsp) || (win && win.__diting_iframeCsp) || null;
    const rawBase = String((ic && ic.docUrl) || v.documentURI || '').replace(/^blob:/i, '');
    const base = /^https?:/i.test(rawBase)
      ? rawBase
      : String((globalThis.location && globalThis.location.href) || '').replace(/^blob:/i, '');
    if (v.reportTo && ic && ic.ep) {
      const epUrl = parseReportingEndpoints(ic.ep, base)[v.reportTo];
      if (epUrl) {
        const ua = (globalThis.navigator && globalThis.navigator.userAgent) || '';
        postJsonReport(epUrl, [{
          age: 0, type: 'csp-violation', url: v.documentURI || base, user_agent: ua,
          body: {
            documentURL: v.documentURI || '', referrer: v.referrer || '',
            blockedURL: v.blockedURI || '', effectiveDirective: v.effectiveDirective || '',
            originalPolicy: v.originalPolicy || '', sourceFile: v.sourceFile || '',
            sample: v.sample || '', disposition: v.disposition || 'enforce',
            statusCode: typeof v.statusCode === 'number' ? v.statusCode : 200,
            lineNumber: typeof v.lineNumber === 'number' ? v.lineNumber : 0,
            columnNumber: typeof v.columnNumber === 'number' ? v.columnNumber : 0,
          },
        }]);
        return;
      }
    }
    if (Array.isArray(v.reportUris) && v.reportUris.length > 0 && base) {
      const inner = {
        'document-uri': v.documentURI || '', referrer: v.referrer || '',
        'violated-directive': v.violatedDirective || '', 'effective-directive': v.effectiveDirective || '',
        'original-policy': v.originalPolicy || '', disposition: v.disposition || 'enforce',
        'blocked-uri': v.blockedURI || '', 'status-code': typeof v.statusCode === 'number' ? v.statusCode : 200,
        'script-sample': v.sample || '',
      };
      if (v.urlHash) inner['url-hash'] = v.urlHash;
      if (v.evalHash) inner['eval-hash'] = v.evalHash;
      const payload = JSON.stringify({ 'csp-report': inner });
      const hdrs = JSON.stringify({ 'Content-Type': 'application/csp-report' });
      const orig = (globalThis.location && globalThis.location.origin) || '';
      for (const rawUri of v.reportUris) {
        try {
          const u = new URL(String(rawUri), base).href;
          if (/^https?:/i.test(u)) {
            const p = origOpFetch(u, 'POST', hdrs, payload, orig, 'no-cors', 'same-origin', '\0about:client');
            if (p && typeof p.catch === 'function') p.catch(() => {});
          }
        } catch (_) {}
      }
    }
  } catch (_) {}
}

function dispatchIframeSpv(doc, win, targetEl, v) {
  try {
    const Ctor = globalThis.SecurityPolicyViolationEvent;
    if (typeof Ctor !== 'function') return;
    const init = {
      bubbles: true, composed: true,
      documentURI: v.documentURI || '', referrer: v.referrer || '',
      blockedURI: v.blockedURI || '', violatedDirective: v.violatedDirective || '',
      effectiveDirective: v.effectiveDirective || '', originalPolicy: v.originalPolicy || '',
      disposition: v.disposition || 'enforce', sourceFile: v.sourceFile || '',
      statusCode: typeof v.statusCode === 'number' ? v.statusCode : 200,
      lineNumber: typeof v.lineNumber === 'number' ? v.lineNumber : 0,
      columnNumber: typeof v.columnNumber === 'number' ? v.columnNumber : 0,
      sample: v.sample || '',
    };
    const ev = new Ctor('securitypolicyviolation', init);
    try {
      Object.defineProperty(ev, 'urlHash', { value: v.urlHash || '', enumerable: true, configurable: true });
      Object.defineProperty(ev, 'evalHash', { value: v.evalHash || '', enumerable: true, configurable: true });
    } catch (_) {}
    const tgt = (targetEl && typeof targetEl.dispatchEvent === 'function')
      ? targetEl : (doc && typeof doc.dispatchEvent === 'function' ? doc : win);
    if (tgt && typeof tgt.dispatchEvent === 'function') tgt.dispatchEvent(ev);
    sendIframeNetReport(doc, win, v);
  } catch (_) {}
}
Object.defineProperty(globalThis, '__diting_dispatchIframeSpv', { value: dispatchIframeSpv, configurable: true });
Object.defineProperty(globalThis, '__diting_queueIframeSpvs', {
  value: function queueIframeSpvs(doc, win, targetEl, violations) {
    if (!Array.isArray(violations) || !violations.length) return;
    for (const v of violations) {
      queueMicrotask(() => dispatchIframeSpv(doc, win, targetEl || doc, v));
    }
  },
  configurable: true,
});

function evalIframeCspAction(iframeCsp, doc, win, targetEl, payload) {
  if (!iframeCsp || typeof ops.op_csp_check_policy !== 'function') return { blocked: false, violations: [] };
  if (!iframeCsp.csp && !iframeCsp.cspRo && (!iframeCsp.metaPolicies || iframeCsp.metaPolicies.length === 0)) {
    return { blocked: false, violations: [] };
  }
  const req = Object.assign({
    csp: iframeCsp.csp || '',
    cspRo: iframeCsp.cspRo || '',
    metaPolicies: iframeCsp.metaPolicies || [],
    docUrl: iframeCsp.docUrl || (doc && (doc._url || doc.URL)) || '',
  }, payload);
  const raw = ops.op_csp_check_policy(JSON.stringify(req), '', '__csp_check_iframe__', '');
  if (!raw) return { blocked: false, violations: [] };
  if (raw === '1') return { blocked: true, violations: [] };
  try {
    const res = JSON.parse(raw);
    return {
      blocked: Boolean(res && res.blocked),
      ttEnforced: Boolean(res && res.ttEnforced),
      ttReportOnly: Boolean(res && res.ttReportOnly),
      violations: Array.isArray(res && res.violations) ? res.violations : [],
    };
  } catch (_) {
    return { blocked: false, violations: [] };
  }
}
Object.defineProperty(globalThis, '__diting_evalIframeCspAction', { value: evalIframeCspAction, configurable: true });

function decodeLocalDataOrBlob(urlStr) {
  if (urlStr.startsWith('data:')) {
    const comma = urlStr.indexOf(',');
    if (comma < 0) return null;
    const meta = urlStr.slice(5, comma);
    const dataPart = urlStr.slice(comma + 1);
    const isB64 = /;base64$/i.test(meta);
    const mime = (isB64 ? meta.slice(0, -7) : meta).trim() || 'text/plain;charset=US-ASCII';
    try {
      if (isB64) {
        const clean = dataPart.replace(/\s+/g, '');
        const bin = atob(clean);
        const u8 = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i);
        const text = new TextDecoder().decode(u8);
        return { status: 200, url: urlStr, final_url: urlStr, headers: { 'content-type': mime }, body: text, bodyBase64: clean };
      } else {
        const text = decodeURIComponent(dataPart);
        const u8 = new TextEncoder().encode(text);
        return { status: 200, url: urlStr, final_url: urlStr, headers: { 'content-type': mime }, body: text, bodyBase64: bytesToBase64(u8) };
      }
    } catch (_) {
      return null;
    }
  }
  if (urlStr.startsWith('blob:')) {
    const store = globalThis.__blobObjs;
    const blob = store && store[urlStr];
    if (!blob || !blob._bytes) return null;
    try {
      const u8 = blob._bytes;
      const text = new TextDecoder().decode(u8);
      return {
        status: 200,
        url: urlStr,
        final_url: urlStr,
        headers: { 'content-type': blob.type || 'application/octet-stream' },
        body: text,
        bodyBase64: bytesToBase64(u8),
      };
    } catch (_) {
      return null;
    }
  }
  return null;
}

if (typeof globalThis._runSrcdocScripts === 'function' && !globalThis._runSrcdocScripts.__ditingCspWrapped) {
  const origRunSrcdoc = globalThis._runSrcdocScripts;
  const wrappedRunSrcdoc = function _runSrcdocScripts(el, seq) {
    try {
      const doc = el && el._iframeDoc;
      const win = el && el._iframeWin;
      if (doc && win) {
        const docUrl = String(doc._url || doc.URL || '');
        const isLocal = !docUrl || docUrl === 'about:blank' || docUrl === 'about:srcdoc'
          || docUrl.startsWith('blob:') || docUrl.startsWith('data:');
        let rec = docUrl ? iframeRespHeaders.get(docUrl) : null;
        let csp = (rec && rec.csp) || '';
        let cspRo = (rec && rec.cspRo) || '';
        let requiredCsp = (rec && rec.requiredCsp) || '';
        let ep = (rec && rec.ep) || '';
        let rt = (rec && rec.rt) || '';
        let ipEnf = (rec && rec.ipEnf) || '';
        let ipRo = (rec && rec.ipRo) || '';

        let effectiveDocUrl = docUrl;
        if (isLocal) {
          const pwin = el._parentWin;
          const pcsp = pwin && pwin.__diting_iframeCsp;
          if (pcsp && pcsp.docUrl && /^https?:/i.test(pcsp.docUrl)) {
            effectiveDocUrl = pcsp.docUrl;
          } else if (globalThis.location && /^https?:/i.test(globalThis.location.href || '')) {
            effectiveDocUrl = globalThis.location.href;
          }
          if (pcsp) {
            if (pcsp.csp) csp = csp ? (csp + ', ' + pcsp.csp) : pcsp.csp;
            if (pcsp.cspRo) cspRo = cspRo ? (cspRo + ', ' + pcsp.cspRo) : pcsp.cspRo;
            if (!requiredCsp && pcsp.requiredCsp) requiredCsp = pcsp.requiredCsp;
            if (!ep && pcsp.ep) ep = pcsp.ep;
            if (!rt && pcsp.rt) rt = pcsp.rt;
          } else if (typeof ops.op_csp_get_serialized === 'function') {
            const topRaw = String(ops.op_csp_get_serialized() || '');
            if (topRaw) {
              let topObj = null;
              try { topObj = JSON.parse(topRaw); } catch (_) {}
              const tc = topObj && typeof topObj === 'object' ? (topObj.csp || '') : topRaw;
              const tro = topObj && typeof topObj === 'object' ? (topObj.cspRo || '') : '';
              if (tc) csp = csp ? (csp + ', ' + tc) : tc;
              if (tro) cspRo = cspRo ? (cspRo + ', ' + tro) : tro;
              if (topObj && !ep && topObj.ep) ep = topObj.ep;
              if (topObj && !rt && topObj.rt) rt = topObj.rt;
            }
          }
          const activeReq = el.__diting_activeRequiredCsp || '';
          if (activeReq) {
            csp = csp ? (csp + ', ' + activeReq) : activeReq;
            if (!requiredCsp) requiredCsp = activeReq;
          }
        }

        const metaPolicies = [];
        const seenMeta = new Set();
        const pushMeta = (c) => {
          const t = String(c || '').trim();
          if (t && !seenMeta.has(t)) { seenMeta.add(t); metaPolicies.push(t); }
        };
        if (rec && Array.isArray(rec.rawMetaPolicies)) {
          for (const mp of rec.rawMetaPolicies) pushMeta(mp);
        }
        if (docUrl === 'about:srcdoc' && typeof globalThis.__diting_parseRawMetaCsp === 'function') {
          const sdRaw = el && el.getAttribute && el.getAttribute('srcdoc');
          if (sdRaw) {
            for (const mp of globalThis.__diting_parseRawMetaCsp(sdRaw)) pushMeta(mp);
          }
        }
        const root = doc._root;
        if (root && typeof root.querySelectorAll === 'function') {
          const metas = root.querySelectorAll('meta');
          for (let i = 0; i < metas.length; i++) {
            const m = metas[i];
            const he = String((m.getAttribute && m.getAttribute('http-equiv')) || '').trim().toLowerCase();
            if (he === 'content-security-policy') {
              pushMeta(m.getAttribute && m.getAttribute('content'));
            }
          }
        }

        const iframeCsp = {
          docUrl: effectiveDocUrl || docUrl || (globalThis.location && globalThis.location.href) || '',
          isLocal,
          csp,
          cspRo,
          metaPolicies,
          requiredCsp,
          ep,
          rt,
          ipEnf,
          ipRo,
        };
        try {
          Object.defineProperty(doc, '__diting_iframeCsp', { value: iframeCsp, writable: true, configurable: true });
          Object.defineProperty(win, '__diting_iframeCsp', { value: iframeCsp, writable: true, configurable: true });
        } catch (_) {
          doc.__diting_iframeCsp = iframeCsp;
          win.__diting_iframeCsp = iframeCsp;
        }
        // Attach per-iframe `Document` metadata, non-configurable `win.name`,
        // `win.location` setter, and named-frame getter on parent window.
        try {
          if (typeof globalThis.Document === 'function') {
            const docCtor = (win.Document && win.Document !== globalThis.Document)
              ? win.Document : Object.create(globalThis.Document);
            Object.defineProperty(docCtor, '__diting_iframeCsp', { value: iframeCsp, writable: true, configurable: true });
            Object.defineProperty(docCtor, '__diting_iframeDoc', { value: doc, writable: true, configurable: true });
            Object.defineProperty(docCtor, '__diting_iframeWin', { value: win, writable: true, configurable: true });
            Object.defineProperty(docCtor, 'parseHTMLUnsafe', {
              value: function parseHTMLUnsafe(html) { return globalThis.Document.parseHTMLUnsafe.call(docCtor, html); },
              writable: true, configurable: true,
            });
            if (win.Document !== docCtor) {
              try { Object.defineProperty(win, 'Document', { value: docCtor, writable: true, configurable: true }); }
              catch (_) { win.Document = docCtor; }
            }
          }
        } catch (_) {}
        try {
          const fname = String((el.getAttribute && el.getAttribute('name')) || '');
          const nd = Object.getOwnPropertyDescriptor(win, 'name');
          if (!nd || nd.configurable) {
            Object.defineProperty(win, 'name', {
              value: String(win.name || fname), writable: true, enumerable: true, configurable: false,
            });
          }
          const ld = Object.getOwnPropertyDescriptor(win, 'location');
          if (ld && ld.configurable && 'value' in ld && ld.value && typeof ld.value === 'object') {
            let locObj = ld.value;
            Object.defineProperty(win, 'location', {
              get() { return locObj; },
              set(v) { if (v && typeof v === 'object' && v._iframeEl) { locObj = v; return; } locObj.href = v; },
              enumerable: true, configurable: true,
            });
          }
          if (fname) {
            const pwin = el._parentWin || globalThis;
            const pd = Object.getOwnPropertyDescriptor(pwin, fname);
            if (!pd || (pd.configurable && pd.get && pd.get._ditingNamedFrame)) {
              const g = function() { return el.isConnected ? el.contentWindow : undefined; };
              g._ditingNamedFrame = true;
              Object.defineProperty(pwin, fname, { get: g, configurable: true });
            }
          }
        } catch (_) {}
        // Stamp iframe CSP metadata onto the iframe's native isolated TrustedTypePolicyFactory.
        try {
          const ftt = win.trustedTypes;
          if (ftt && ftt !== globalThis.trustedTypes) {
            Object.defineProperty(ftt, '__diting_iframeCsp', { value: iframeCsp, writable: true, configurable: true });
            Object.defineProperty(ftt, '__diting_iframeDoc', { value: doc, writable: true, configurable: true });
            Object.defineProperty(ftt, '__diting_iframeWin', { value: win, writable: true, configurable: true });
          }
        } catch (_) {}
        if (docUrl && !isLocal && !iframeRespHeaders.has(docUrl)) {
          iframeRespHeaders.set(docUrl, iframeCsp);
        }

        const hasPolicies = Boolean(csp || cspRo || metaPolicies.length > 0);
        if (hasPolicies) {
          // Wrap iframe `win.eval` to enforce iframe `script-src` / `'unsafe-eval'`.
          if (typeof win.eval === 'function' && !win.eval.__ditingCspWrapped) {
            const origIframeEval = win.eval;
            const wrappedEval = function eval(code) {
              if (globalThis.__diting_inJsUrlEval) {
                return origIframeEval.apply(this, arguments);
              }
              if (typeof code === 'string') {
                const evRes = evalIframeCspAction(iframeCsp, doc, win, null, {
                  kind: 'eval',
                  isInline: false,
                  inlineCode: code,
                });
                for (const v of evRes.violations) {
                  queueMicrotask(() => dispatchIframeSpv(doc, win, doc, v));
                }
                if (evRes.blocked) {
                  let cw = win;
                  try { if (el && el.contentWindow) cw = el.contentWindow; } catch (_) {}
                  const ErrCtor = (cw && typeof cw.EvalError === 'function') ? cw.EvalError : EvalError;
                  const err = new ErrCtor("Refused to evaluate a string as JavaScript because 'unsafe-eval' is not an allowed source of script in the following Content Security Policy directive.");
                  if (ErrCtor && ErrCtor.prototype && Object.getPrototypeOf(err) !== ErrCtor.prototype) Object.setPrototypeOf(err, ErrCtor.prototype);
                  if (ErrCtor && err.constructor !== ErrCtor) Object.defineProperty(err, 'constructor', { value: ErrCtor, writable: true, configurable: true });
                  throw err;
                }
              }
              const prevWrapped = globalThis.__diting_inWrappedIframeEval;
              globalThis.__diting_inWrappedIframeEval = true;
              try {
                return origIframeEval.apply(this, arguments);
              } finally {
                globalThis.__diting_inWrappedIframeEval = prevWrapped;
              }
            };
            wrappedEval.__ditingCspWrapped = true;
            try { win.eval = wrappedEval; } catch (_) {}
          }

          // Wrap iframe `win.WebSocket` to enforce iframe `connect-src`.
          if (typeof globalThis.WebSocket === 'function' && (!win.WebSocket || !win.WebSocket.__ditingCspWrapped)) {
            const OrigWS = win.WebSocket || globalThis.WebSocket;
            const WrappedWS = function WebSocket(url, protocols) {
              if (!(this instanceof WrappedWS)) {
                throw new TypeError("Failed to construct 'WebSocket': Please use the 'new' operator.");
              }
              let resolved = String(url || '');
              try {
                const base = iframeCsp.docUrl || (globalThis.location && globalThis.location.href) || '';
                resolved = new URL(resolved, base.replace(/^http/i, 'ws')).href;
              } catch (_) {}
              const chk = evalIframeCspAction(iframeCsp, doc, win, doc, {
                kind: 'connect',
                targetUrl: resolved,
                isInline: false,
              });
              for (const v of chk.violations) {
                queueMicrotask(() => dispatchIframeSpv(doc, win, doc, v));
              }
              if (chk.blocked) {
                throw new DOMException("Refused to connect to '" + resolved + "' because it violates the document's Content Security Policy.", 'SecurityError');
              }
              return arguments.length > 1 ? new OrigWS(url, protocols) : new OrigWS(url);
            };
            WrappedWS.prototype = OrigWS.prototype;
            WrappedWS.CONNECTING = 0; WrappedWS.OPEN = 1; WrappedWS.CLOSING = 2; WrappedWS.CLOSED = 3;
            WrappedWS.__ditingCspWrapped = true;
            try { win.WebSocket = WrappedWS; } catch (_) {}
          }

          // Enforce HTTP CSP `sandbox` without `allow-scripts`.
          const sandboxBlocks = csp && evalIframeCspAction(iframeCsp, doc, win, doc, { kind: 'sandbox-check' }).blocked;
          if (sandboxBlocks && root && typeof root.querySelectorAll === 'function') {
            const scripts = root.querySelectorAll('script');
            for (let i = 0; i < scripts.length; i++) scripts[i]._ditingIframeScriptStarted = true;
          }

          // Enforce CSP on parser-inserted `<script>` and `<style>` elements in the iframe.
          const deferredSpvs = [];
          const deferredErrs = [];
          const baseUri = String(
            (doc.baseURI && /^https?:/i.test(doc.baseURI) ? doc.baseURI : '')
            || iframeCsp.docUrl
            || (globalThis.location && globalThis.location.href)
            || ''
          );
          if (!sandboxBlocks && root && typeof root.querySelectorAll === 'function') {
            const scripts = root.querySelectorAll('script');
            for (let i = 0; i < scripts.length; i++) {
              const s = scripts[i];
              if (s._ditingIframeScriptStarted) continue;
              const ty = String((s.getAttribute && s.getAttribute('type')) || '').trim().toLowerCase();
              if (ty && ty !== 'text/javascript' && ty !== 'module' && ty !== 'application/javascript' && ty !== 'application/ecmascript' && ty !== 'importmap') {
                continue;
              }
              const rawSrcAttr = String(
                (s.getAttribute && s.getAttribute('src'))
                || (s.getAttribute && s.getAttribute('href'))
                || (s.getAttributeNS && s.getAttributeNS('http://www.w3.org/1999/xlink', 'href'))
                || ''
              );
              const rawSrcTrimmed = rawSrcAttr.trim();
              const nonce = String(s.nonce || (s.getAttribute && s.getAttribute('nonce')) || '');
              const integ = String((s.getAttribute && s.getAttribute('integrity')) || '');
              if (rawSrcTrimmed) {
                let resolved = rawSrcTrimmed;
                try { resolved = new URL(rawSrcTrimmed, baseUri).href; } catch (_) {}
                const chk = evalIframeCspAction(iframeCsp, doc, win, s, {
                  kind: 'script',
                  targetUrl: resolved,
                  rawSrc: rawSrcAttr,
                  nonce: nonce,
                  integrity: integ,
                  isInline: false,
                });
                for (const v of chk.violations) deferredSpvs.push([s, v]);
                if (chk.blocked) {
                  s._ditingIframeScriptStarted = true;
                  deferredErrs.push(s);
                }
              } else {
                const txt = String(s.textContent || '');
                if (!txt) continue;
                const chk = evalIframeCspAction(iframeCsp, doc, win, s, {
                  kind: 'script',
                  isInline: true,
                  inlineCode: txt,
                  nonce: nonce,
                });
                for (const v of chk.violations) deferredSpvs.push([s, v]);
                if (chk.blocked) {
                  s._ditingIframeScriptStarted = true;
                }
              }
            }
            const styles = root.querySelectorAll('style');
            for (let i = 0; i < styles.length; i++) {
              const st = styles[i];
              const txt = String(st.textContent || '');
              if (!txt) continue;
              const nonce = String(st.nonce || (st.getAttribute && st.getAttribute('nonce')) || '');
              const chk = evalIframeCspAction(iframeCsp, doc, win, st, {
                kind: 'style',
                isInline: true,
                inlineCode: txt,
                nonce: nonce,
              });
              for (const v of chk.violations) deferredSpvs.push([st, v]);
              if (chk.blocked) {
                try { st.textContent = ''; } catch (_) {}
              }
            }
          }
          for (const [, v] of deferredSpvs) sendIframeNetReport(doc, win, v);
          if ((deferredSpvs.length > 0 || deferredErrs.length > 0) && typeof doc.addEventListener === 'function') {
            doc.addEventListener('DOMContentLoaded', function _ditingFlushIframeSpvs() {
              for (const s of deferredErrs) {
                try { s.dispatchEvent(new Event('error')); } catch (_) {}
              }
              for (const [tgt, v] of deferredSpvs) {
                dispatchIframeSpv(doc, win, tgt, v);
              }
            }, { once: true });
          }
        }
      }
    } catch (_) {}
    return origRunSrcdoc.apply(this, arguments);
  };
  wrappedRunSrcdoc.__ditingCspWrapped = true;
  globalThis._runSrcdocScripts = wrappedRunSrcdoc;
}

function popQueue(map, key) {
  const q = map.get(key);
  if (!q || q.length === 0) return null;
  const item = q.shift();
  if (q.length === 0) map.delete(key);
  return item;
}

function getHeaderCi(hdrs, name) {
  if (!hdrs || typeof hdrs !== 'object') return '';
  const low = name.toLowerCase();
  for (const k of Object.keys(hdrs)) {
    if (k.toLowerCase() === low) return String(hdrs[k] || '');
  }
  return '';
}

function parseReportingEndpoints(epHdr, baseUrl) {
  const out = Object.create(null);
  if (!epHdr) return out;
  const re = /([!#$%&'*+\-.^_`|~0-9A-Za-z]+)\s*=\s*"([^"]*)"/g;
  let m;
  while ((m = re.exec(epHdr)) !== null) {
    try {
      out[m[1]] = new URL(m[2], baseUrl).href;
    } catch (_) {}
  }
  return out;
}

function postJsonReport(epUrl, payloadObj) {
  try {
    const u = String(epUrl || '');
    if (!u) return;
    const origFetch = globalThis.fetch;
    if (typeof origFetch !== 'function') return;
    const body = JSON.stringify(payloadObj);
    const hdrs = JSON.stringify({ 'Content-Type': 'application/reports+json' });
    const orig = (globalThis.location && globalThis.location.origin) || '';
    const p = origOpFetch(u, 'POST', hdrs, body, orig, 'no-cors', 'same-origin', '\0about:client');
    if (p && typeof p.catch === 'function') p.catch(() => {});
  } catch (_) {}
}

function bytesToBase64(bytes) {
  let bin = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
  }
  return btoa(bin);
}

async function drainStreamIfNeeded(parsed) {
  if (typeof parsed.streamId !== 'number') return false;
  const sid = String(parsed.streamId);
  const chunks = [];
  let total = 0;
  while (true) {
    const raw = await origOpFetch(sid, '__DITING_STREAM_READ', '{}', '', '', '', '', '');
    let msg;
    try { msg = JSON.parse(raw); } catch (_) { break; }
    if (!msg || msg.error || msg.aborted) break;
    if (msg.bodyBase64) {
      const u8 = globalThis._base64ToUint8Array
        ? globalThis._base64ToUint8Array(msg.bodyBase64)
        : Uint8Array.from(atob(msg.bodyBase64), c => c.charCodeAt(0));
      chunks.push(u8);
      total += u8.byteLength;
    }
    if (msg.done) break;
  }
  const full = new Uint8Array(total);
  let off = 0;
  for (const c of chunks) {
    full.set(c, off);
    off += c.byteLength;
  }
  parsed.bodyBase64 = bytesToBase64(full);
  try {
    parsed.body = new TextDecoder().decode(full);
  } catch (_) {
    parsed.body = '';
  }
  delete parsed.streamId;
  return true;
}

function emitIntegrityViolation(docUrl, blockedUrl, dest, reportOnly, endpoints, epHdr) {
  if (typeof globalThis.__diting_pushIntegrityReport === 'function') {
    globalThis.__diting_pushIntegrityReport(docUrl, blockedUrl, dest, !!reportOnly);
  }
  if (!endpoints || endpoints.length === 0 || !epHdr) return;
  const epMap = parseReportingEndpoints(epHdr, docUrl);
  const ua = (globalThis.navigator && globalThis.navigator.userAgent) || '';
  for (const name of endpoints) {
    const epUrl = epMap[name];
    if (!epUrl) continue;
    postJsonReport(epUrl, [{
      age: 0,
      type: 'integrity-violation',
      url: docUrl,
      user_agent: ua,
      body: {
        documentURL: docUrl,
        blockedURL: blockedUrl,
        destination: dest,
        reportOnly: !!reportOnly,
      },
    }]);
  }
}

ops.op_fetch_url = function op_fetch_url(url, method, headersJson, body, origin, mode, creds, refPack) {
  if (method === '__DITING_STREAM_READ' || method === '__DITING_STREAM_ABORT') {
    return origOpFetch(url, method, headersJson, body, origin, mode, creds, refPack);
  }
  const urlStr = String(url || '');
  const modeStr = String(mode || '');
  let hdrStr = String(headersJson || '{}');
  let isScriptDest = hdrStr.includes('"__diting_preload_dest":"script"');
  let elemMeta = null;
  let integrity = '';
  let reqIframeCsp = null;

  if (modeStr === 'navigate') {
    reqIframeCsp = popQueue(pendingIframeCsp, urlStr);
    if (reqIframeCsp && reqIframeCsp.requiredCsp) {
      try {
        const hObj = JSON.parse(hdrStr || '{}');
        hObj['Sec-Required-CSP'] = reqIframeCsp.requiredCsp;
        hdrStr = JSON.stringify(hObj);
      } catch (_) {}
    }
  } else {
    const fetchInteg = popQueue(pendingFetchInteg, urlStr);
    if (fetchInteg !== null) {
      integrity = fetchInteg;
    } else {
      elemMeta = popQueue(pendingElemMeta, urlStr);
      if (elemMeta) {
        integrity = elemMeta.integrity || '';
        if (elemMeta.dest === 'script') isScriptDest = true;
      }
    }
  }

  // Per-iframe CSP enforcement for dynamically inserted `<script>` / `<link>` subresources.
  if (elemMeta && (elemMeta.dest === 'script' || elemMeta.dest === 'style')) {
    const oDoc = elemMeta.ownerDoc || null;
    const oWin = elemMeta.ownerWin || null;
    const iframeCsp = (oDoc && oDoc.__diting_iframeCsp)
      || (elemMeta.ownerDocUrl ? iframeRespHeaders.get(elemMeta.ownerDocUrl) : null);
    if (iframeCsp && (iframeCsp.csp || iframeCsp.cspRo || (iframeCsp.metaPolicies && iframeCsp.metaPolicies.length))) {
      const chk = evalIframeCspAction(iframeCsp, oDoc, oWin, elemMeta.el || oDoc, {
        kind: elemMeta.dest === 'script' ? 'script-dynamic' : 'style',
        targetUrl: urlStr,
        rawSrc: elemMeta.rawSrc || urlStr,
        nonce: elemMeta.nonce || '',
        integrity: integrity,
        isInline: false,
      });
      for (const v of chk.violations) {
        queueMicrotask(() => dispatchIframeSpv(oDoc, oWin, elemMeta.el || oDoc, v));
      }
      if (chk.blocked) {
        return Promise.resolve(JSON.stringify({
          blocked: true,
          status: 499,
          error: 'Blocked by iframe CSP',
        }));
      }
    }
  }

  // Decode local `data:` and `blob:` subresource URLs (e.g. dynamic `<script>` inside iframes).
  if (modeStr !== 'navigate' && (urlStr.startsWith('data:') || urlStr.startsWith('blob:'))) {
    const localResp = decodeLocalDataOrBlob(urlStr);
    if (localResp) {
      return Promise.resolve(JSON.stringify(localResp));
    }
  }

  // W3C Integrity-Policy pre-fetch enforcement & reporting for <script> and <link rel="stylesheet">.
  if (elemMeta && (elemMeta.dest === 'script' || elemMeta.dest === 'style')) {
    let ipEnf = '';
    let ipRo = '';
    let epHdr = '';
    let docUrl = elemMeta.ownerDocUrl || (globalThis.location && globalThis.location.href) || '';
    const oDocIp = elemMeta.ownerDoc || null;
    const iframeMeta = (oDocIp && oDocIp.__diting_iframeCsp)
      || (elemMeta.ownerDocUrl ? iframeRespHeaders.get(elemMeta.ownerDocUrl) : null);
    if (iframeMeta) {
      ipEnf = iframeMeta.ipEnf || '';
      ipRo = iframeMeta.ipRo || '';
      epHdr = iframeMeta.ep || '';
      docUrl = iframeMeta.docUrl || docUrl;
    } else if (typeof ops.op_csp_doc_report_only_check === 'function') {
      const docIpRaw = ops.op_csp_doc_report_only_check('__doc_integrity_policy__', '');
      if (docIpRaw) {
        try {
          const d = JSON.parse(docIpRaw);
          ipEnf = d.enforce || '';
          ipRo = d.reportOnly || '';
          epHdr = d.ep || '';
          if (d.docUrl) docUrl = d.docUrl;
        } catch (_) {}
      }
    }
    if ((ipEnf || ipRo) && typeof ops.op_csp_check_policy === 'function') {
      const resRaw = ops.op_csp_check_policy(
        JSON.stringify({
          enforce: ipEnf,
          reportOnly: ipRo,
          dest: elemMeta.dest,
          url: urlStr,
          hasCors: !!elemMeta.hasCors,
          integrity: integrity,
        }),
        '',
        '__integrity_policy_check__',
        ''
      );
      if (resRaw) {
        try {
          const res = JSON.parse(resRaw);
          if (res.enfViolated) {
            emitIntegrityViolation(docUrl, urlStr, elemMeta.dest, false, res.enfEndpoints, epHdr);
          }
          if (res.roViolated) {
            emitIntegrityViolation(docUrl, urlStr, elemMeta.dest, true, res.roEndpoints, epHdr);
          }
          if (res.blocked) {
            return Promise.resolve(JSON.stringify({
              blocked: true,
              status: 499,
              error: 'Blocked by Integrity-Policy',
            }));
          }
        } catch (_) {}
      }
    }
  }

  // Inject RFC 9421 Accept-Signature request header when integrity contains ed25519 keys.
  // Per WICG Signature-based SRI, Accept-Signature is appended after CORS preflight and
  // must NOT itself trigger a CORS preflight on simple cross-origin GET requests.
  let wireMode = mode;
  let verifyManualCors = false;
  let pageOriginStr = String(origin || (globalThis.location && globalThis.location.origin) || '');
  let credsStr = String(creds || 'same-origin');
  const integrityHasEd25519 = !!integrity && /ed25519-/i.test(integrity);
  if (integrityHasEd25519 && typeof ops.op_csp_check_policy === 'function') {
    const acceptSig = ops.op_csp_check_policy(integrity, '', '__sri_accept_signature__', '');
    if (acceptSig) {
      try {
        const hObj = JSON.parse(hdrStr || '{}');
        const userKeys = Object.keys(hObj).filter(k => !k.startsWith('__diting_') && k.toLowerCase() !== 'origin');
        let hasExisting = false;
        for (const k of Object.keys(hObj)) {
          if (k.toLowerCase() === 'accept-signature') { hasExisting = true; break; }
        }
        if (!hasExisting) {
          hObj['Accept-Signature'] = acceptSig;
          let isCross = false;
          try {
            const targetOrigin = new URL(urlStr, (globalThis.location && globalThis.location.href) || undefined).origin;
            if (pageOriginStr && targetOrigin && targetOrigin !== pageOriginStr) isCross = true;
          } catch (_) {}
          if (isCross && modeStr === 'cors' && String(method || 'GET').toUpperCase() === 'GET' && userKeys.length === 0) {
            if (pageOriginStr && !Object.keys(hObj).some(k => k.toLowerCase() === 'origin')) {
              hObj['Origin'] = pageOriginStr;
            }
            wireMode = 'no-cors';
            verifyManualCors = true;
          }
          hdrStr = JSON.stringify(hObj);
        }
      } catch (_) {}
    }
  }

  const p = origOpFetch(url, method, hdrStr, body, origin, wireMode, creds, refPack);
  if (!p || typeof p.then !== 'function') return p;

  return p.then(async (raw) => {
    if (typeof raw !== 'string' || !raw) return raw;
    const bodyPos = raw.indexOf(',"body":');
    const hdrPos = bodyPos > 0 ? raw.indexOf('"headers":') : -1;
    const scanSlice = (bodyPos > 0 && hdrPos >= 0 && hdrPos < bodyPos) ? raw.slice(0, bodyPos) : raw;
    const hasDigestOrSig = /unencoded-digest|signature-input/i.test(scanSlice);
    const hasRedirect = scanSlice.includes('"redirected":true');
    let secFlags = 0;
    if (typeof ops.op_csp_doc_report_only_check === 'function') {
      const fRaw = ops.op_csp_doc_report_only_check('__doc_sec_flags__', '');
      if (fRaw) secFlags = Number(fRaw) | 0;
    } else if (typeof ops.op_csp_get_serialized === 'function' && ops.op_csp_get_serialized()) {
      secFlags = 3;
    }
    const docHasCsp = (secFlags & 1) !== 0;
    const docHasReportHash = (secFlags & 2) !== 0;
    const scriptNeedsOpaqueSri = isScriptDest && !!integrity && !!(elemMeta && !elemMeta.hasCors);
    const needsInspect = verifyManualCors || modeStr === 'navigate' || integrityHasEd25519 || scriptNeedsOpaqueSri || (isScriptDest && docHasReportHash) || hasDigestOrSig || (hasRedirect && docHasCsp);
    if (!needsInspect) return raw;

    let parsed;
    try { parsed = JSON.parse(raw); } catch (_) { return raw; }
    if (!parsed || typeof parsed !== 'object') return raw;

    // Post-redirect CSP checks run BEFORE CORS blocking (Fetch / CSP3 §4.2).
    // Check EVERY hop in `parsed.redirect_chain` (catches A -> B -> A swap-origin redirects).
    const finRedirUrl = parsed.final_url || parsed.url || '';
    const isWindowRealm = typeof globalThis.document === 'object' && globalThis.document !== null;
    if (isWindowRealm && parsed.redirected && docHasCsp
        && !hdrStr.includes('application/csp-report') && !hdrStr.includes('application/reports+json')
        && typeof ops.op_csp_check_element === 'function') {
      const rawChain = Array.isArray(parsed.redirect_chain) ? parsed.redirect_chain : [];
      const hops = rawChain.length > 0
        ? rawChain.filter((u, idx) => u && !(idx === 0 && u === urlStr))
        : (finRedirUrl && finRedirUrl !== urlStr ? [finRedirUrl] : []);
      if (finRedirUrl && finRedirUrl !== urlStr && !hops.includes(finRedirUrl)) hops.push(finRedirUrl);
      const redirKind = modeStr === 'navigate'
        ? 'frame:redirect'
        : (elemMeta && elemMeta.dest === 'img'
            ? 'img:redirect'
            : (elemMeta && elemMeta.dest === 'style'
                ? 'style:redirect'
                : (((elemMeta && elemMeta.dest === 'script') || isScriptDest)
                    ? 'script:redirect'
                    : 'connect:redirect')));
      if (redirKind && hops.length > 0) {
        const extraArg = redirKind === 'frame:redirect' ? '' : ('__orig_url__' + urlStr);
        let okRedir = true;
        for (let hi = 0; hi < hops.length; hi++) {
          const hopUrl = String(hops[hi] || '');
          if (!hopUrl) continue;
          if (!ops.op_csp_check_element(redirKind, hopUrl, extraArg)) {
            okRedir = false;
            break;
          }
        }
        if (typeof globalThis.__diting_flushCspViolations === 'function') {
          globalThis.__diting_flushCspViolations();
        }
        if (!okRedir) {
          if (modeStr === 'navigate') {
            const blkUrl = 'https://csp-blocked-' + (++blockedFrameSeq) + '.invalid/';
            return JSON.stringify({ status: 200, url: blkUrl, final_url: blkUrl, headers: { 'content-type': 'text/html' }, body: '' });
          }
          return JSON.stringify({ blocked: true, status: 499, error: 'Blocked redirected fetch by Content-Security-Policy' });
        }
      }
    }

    if (parsed.blocked || parsed.corsBlocked) return raw;
    let modified = false;

    if (verifyManualCors) {
      const chdrs = parsed.headers || {};
      const acao = getHeaderCi(chdrs, 'access-control-allow-origin').trim();
      const acac = getHeaderCi(chdrs, 'access-control-allow-credentials').trim();
      const credInc = credsStr === 'include';
      const corsOk = credInc
        ? (acao === pageOriginStr && acac === 'true')
        : (acao === '*' || (pageOriginStr && acao === pageOriginStr));
      if (!corsOk) {
        return JSON.stringify({
          blocked: true,
          status: 499,
          error: 'CORS check failed for Accept-Signature request',
        });
      }
      parsed.isOpaqueNoCors = false;
      parsed.corsTainted = false;
      modified = true;
    }

    if (modeStr === 'navigate') {
      const hdrs = parsed.headers || {};
      const finUrl = parsed.final_url || parsed.url || urlStr;
      const rec = {
        docUrl: finUrl,
        csp: getHeaderCi(hdrs, 'content-security-policy'),
        cspRo: getHeaderCi(hdrs, 'content-security-policy-report-only'),
        ep: getHeaderCi(hdrs, 'reporting-endpoints'),
        rt: getHeaderCi(hdrs, 'report-to'),
        ipEnf: getHeaderCi(hdrs, 'integrity-policy'),
        ipRo: getHeaderCi(hdrs, 'integrity-policy-report-only'),
        allowCspFrom: getHeaderCi(hdrs, 'allow-csp-from'),
        rawMetaPolicies: (typeof globalThis.__diting_parseRawMetaCsp === 'function' && typeof parsed.body === 'string')
          ? globalThis.__diting_parseRawMetaCsp(parsed.body)
          : [],
      };
      if (iframeRespHeaders.size >= 256) iframeRespHeaders.clear();
      iframeRespHeaders.set(finUrl, rec);
      if (urlStr !== finUrl) iframeRespHeaders.set(urlStr, rec);

      if (reqIframeCsp && reqIframeCsp.requiredCsp && typeof ops.op_csp_check_policy === 'function') {
        const subOk = ops.op_csp_check_policy(
          JSON.stringify({
            requiredCsp: reqIframeCsp.requiredCsp,
            returnedCsp: rec.csp,
            allowCspFrom: rec.allowCspFrom,
            embedderOrigin: reqIframeCsp.embedderOrigin || '',
            targetUrl: finUrl,
          }),
          '',
          '__csp_embedded_check__',
          ''
        );
        if (subOk === 'BLOCK') {
          const blkUrl = 'https://csp-blocked-' + (++blockedFrameSeq) + '.invalid/';
          return JSON.stringify({ status: 200, url: blkUrl, final_url: blkUrl, headers: { 'content-type': 'text/html' }, body: '' });
        }
        rec.requiredCsp = reqIframeCsp.requiredCsp;
        if (subOk === 'ENFORCE_REQUIRED') {
          rec.csp = rec.csp
            ? (rec.csp + ', ' + reqIframeCsp.requiredCsp)
            : reqIframeCsp.requiredCsp;
        }
      }
      return modified ? JSON.stringify(parsed) : raw;
    }

    const status = typeof parsed.status === 'number' ? parsed.status : 0;
    const hdrs = parsed.headers || {};
    const respHasDigestOrSig = Boolean(
      getHeaderCi(hdrs, 'unencoded-digest') || getHeaderCi(hdrs, 'signature-input')
    );

    if (respHasDigestOrSig || integrityHasEd25519) {
      if (typeof parsed.streamId === 'number') {
        if (await drainStreamIfNeeded(parsed)) modified = true;
      }
      const isOpaque = Boolean(parsed.isOpaqueNoCors)
        || (Boolean(parsed.corsTainted) && modeStr === 'no-cors')
        || (Boolean(parsed.corsTainted) && elemMeta && !elemMeta.hasCors);
      const needBodyForDigest = Boolean(getHeaderCi(hdrs, 'unencoded-digest'));
      if (typeof ops.op_csp_check_policy === 'function') {
        const sriErr = ops.op_csp_check_policy(
          JSON.stringify({
            headers: hdrs,
            bodyBase64: needBodyForDigest ? (parsed.bodyBase64 || '') : '',
            body: needBodyForDigest ? (parsed.body || '') : '',
            status: status,
            url: parsed.final_url || parsed.url || urlStr,
            integrity: integrity,
            isCorsOrSameOrigin: !isOpaque,
          }),
          '',
          '__sri_check_response__',
          ''
        );
        if (sriErr) return JSON.stringify({ blocked: true, status: 499, error: sriErr });
      }
    }

    // Dynamic <script> with unknown-algorithm-only integrity on no-cors cross-origin:
    // per W3C SRI §3.5, unknown algorithms do not fail opaque responses.
    if (isScriptDest && integrity && parsed.corsTainted && elemMeta && !elemMeta.hasCors) {
      if (typeof ops.op_csp_check_policy === 'function'
          && !ops.op_csp_check_policy(integrity, '', '__sri_has_valid_metadata__', '')) {
        parsed.corsTainted = false;
        modified = true;
      }
    }

    // CSP3 `'report-sha256'` / `'report-sha384'` / `'report-sha512'` (`csp-hash` reports)
    if (isScriptDest && docHasReportHash && status >= 200 && status <= 299
        && typeof ops.op_csp_doc_report_only_check === 'function') {
      const isOpaque = Boolean(parsed.isOpaqueNoCors)
        || (Boolean(parsed.corsTainted) && modeStr === 'no-cors')
        || (Boolean(parsed.corsTainted) && elemMeta && !elemMeta.hasCors);
      let sriPasses = true;
      const trimInteg = integrity ? integrity.trim() : '';
      if (trimInteg) {
        if (isOpaque && typeof ops.op_csp_check_policy === 'function'
            && ops.op_csp_check_policy(trimInteg, '', '__sri_has_valid_metadata__', '')) {
          sriPasses = false;
        } else if (typeof ops.op_sri_verify === 'function') {
          const payload = parsed.bodyBase64 || parsed.body || '';
          const isB64 = Boolean(parsed.bodyBase64);
          if (!ops.op_sri_verify(payload, isB64, trimInteg)) {
            sriPasses = false;
          }
        }
      }
      if (sriPasses) {
        const rhRaw = ops.op_csp_doc_report_only_check(
          '__doc_report_hash__',
          JSON.stringify({
            url: parsed.final_url || parsed.url || urlStr,
            bodyBase64: parsed.bodyBase64 || '',
            body: parsed.body || '',
            isOpaque: isOpaque,
          })
        );
        if (rhRaw) {
          try {
            const posts = JSON.parse(rhRaw);
            const ua = (globalThis.navigator && globalThis.navigator.userAgent) || '';
            for (const item of posts) {
              postJsonReport(item.endpoint, [{
                age: 0, type: 'csp-hash', url: item.docUrl, user_agent: ua,
                body: { documentURL: item.docUrl, subresourceURL: item.subresourceUrl, hash: item.hash, type: 'subresource', destination: 'script' },
              }]);
            }
          } catch (_) {}
        }
      }
    }

    return modified ? JSON.stringify(parsed) : raw;
  });
};
"#;

const HOOK_BLOBS: [(&str, &str); 2] = [
    (PRIV_BAKED_OPS_FETCH_HOOK, OPS_FETCH_HOOK_JS),
    (
        PRIV_BAKED_EXTRA_CSP_HOOK,
        super::iframe_csp::EXTRA_CSP_DOM_HOOK_JS,
    ),
];

/// Pre-compile the fetch/CSP hook installers into snapshot-serializable private
/// functions on `global` so live realms call them with zero `Script::compile`.
pub(crate) fn bake_ops_fetch_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    for (priv_name, src) in HOOK_BLOBS {
        if get_priv(tc, global, priv_name).and_then(as_fn).is_some() {
            continue;
        }
        let code = v8_str(tc, &format!("(function(){{\n{src}\n}})"));
        if let Some(f) = v8::Script::compile(tc, code, None)
            .and_then(|s| s.run(tc))
            .and_then(as_fn)
        {
            set_priv(tc, global, priv_name, f.into());
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

/// Lazily install the `_OPS.op_fetch_url` security interceptor once per isolate
/// (works in Window, DedicatedWorker, and SharedWorker isolates).
pub(crate) fn ensure_ops_fetch_hooked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if get_priv(scope, global, PRIV_OPS_FETCH_HOOKED).is_some() {
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    if !get_prop(scope, ops, "op_fetch_url").is_some_and(|v| v.is_function()) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    set_priv(scope, global, PRIV_OPS_FETCH_HOOKED, tv.into());
    v8::tc_scope!(let tc, scope);
    for (priv_name, src) in HOOK_BLOBS {
        if let Some(f) = get_priv(tc, global, priv_name).and_then(as_fn) {
            let _ = f.call(tc, global.into(), &[]);
        } else {
            let code = v8_str(tc, &format!("(function(){{\n{src}\n}})();"));
            if let Some(script) = v8::Script::compile(tc, code, None) {
                let _ = script.run(tc);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn push_map_queue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    map_name: &str,
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let map = match prop_map(scope, global, map_name) {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let k = v8_str(scope, map_name);
            let _ =
                global.define_own_property(scope, k.into(), m.into(), PropertyAttribute::DONT_ENUM);
            m
        }
    };
    if map.size() >= 256 {
        map.clear();
    }
    let kv = v8_str(scope, key);
    let arr = match map.get(scope, kv.into()).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = map.set(scope, kv.into(), a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, val);
}

fn resolve_elem_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw: &str,
) -> (String, String) {
    let owner_doc_url = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| {
            get_prop(scope, d, "_url")
                .or_else(|| get_prop(scope, d, "URL"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .filter(|s| !s.is_empty() && s != "about:blank")
        .unwrap_or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
    let base_uri = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:blank")
        .unwrap_or_else(|| owner_doc_url.clone());
    let resolved = url::Url::parse(raw)
        .ok()
        .or_else(|| {
            url::Url::parse(&base_uri)
                .ok()
                .and_then(|b| b.join(raw).ok())
        })
        .map(|u| u.to_string())
        .unwrap_or_else(|| raw.to_string());
    (resolved, owner_doc_url)
}

/// Record pending `<script>` / `<link rel="stylesheet">` integrity & metadata
/// right before DOM insertion triggers fetch (called from `cb_tt_head_insert_wrap`).
pub(crate) fn record_inserted_subresource_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Value>,
) {
    let Some(el) = as_obj(node) else {
        return;
    };
    let tag = get_prop(scope, el, "localName")
        .or_else(|| get_prop(scope, el, "tagName"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if tag.eq_ignore_ascii_case("iframe") {
        ensure_ops_fetch_hooked(scope, global);
        return;
    }
    let is_script = tag.eq_ignore_ascii_case("script");
    let is_link = tag.eq_ignore_ascii_case("link");
    if !is_script && !is_link {
        return;
    }
    let attr_str = |s: &mut v8::PinScope<'_, '_>, name: &str| -> String {
        let k = v8_str(s, name);
        call_method(s, el, "getAttribute", &[k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(s))
            .unwrap_or_default()
    };
    let has_attr = |s: &mut v8::PinScope<'_, '_>, name: &str| -> bool {
        let k = v8_str(s, name);
        call_method(s, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(s))
    };
    let (dest, raw_url) = if is_script {
        let raw = attr_str(scope, "src");
        if raw.trim().is_empty() {
            return;
        }
        ("script", raw)
    } else {
        let rel = attr_str(scope, "rel");
        let is_sheet = rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"));
        if !is_sheet {
            return;
        }
        let raw = attr_str(scope, "href");
        if raw.trim().is_empty() {
            return;
        }
        ("style", raw)
    };
    ensure_ops_fetch_hooked(scope, global);
    let integrity = attr_str(scope, "integrity");
    let nonce = prop_str(scope, el, "nonce")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| attr_str(scope, "nonce"));
    let has_cors = has_attr(scope, "crossorigin");
    let (resolved, owner_doc_url) = resolve_elem_url(scope, global, el, raw_url.trim());
    if is_script {
        if let Some(ops) = prop_obj(scope, global, "_OPS") {
            let k = v8_str(scope, "__record_script_meta__");
            let payload = v8_str(
                scope,
                &format!("{resolved}\0{integrity}\0{}", raw_url.trim()),
            );
            let _ = call_method(
                scope,
                ops,
                "op_csp_doc_report_only_check",
                &[k.into(), payload.into()],
            );
        }
    }
    let meta = v8::Object::new(scope);
    let dv = v8_str(scope, dest);
    let iv = v8_str(scope, &integrity);
    let nv = v8_str(scope, &nonce);
    let rv = v8_str(scope, raw_url.trim());
    let cv = v8::Boolean::new(scope, has_cors);
    let ov = v8_str(scope, &owner_doc_url);
    set_prop(scope, meta, "dest", dv.into());
    set_prop(scope, meta, "integrity", iv.into());
    set_prop(scope, meta, "nonce", nv.into());
    set_prop(scope, meta, "rawSrc", rv.into());
    set_prop(scope, meta, "hasCors", cv.into());
    set_prop(scope, meta, "ownerDocUrl", ov.into());
    set_prop(scope, meta, "el", el.into());
    if let Some(od) = prop_obj(scope, el, "ownerDocument") {
        set_prop(scope, meta, "ownerDoc", od.into());
        if let Some(ow) = get_prop(scope, od, "_win")
            .or_else(|| get_prop(scope, od, "defaultView"))
            .filter(|v| !v.is_null_or_undefined())
        {
            set_prop(scope, meta, "ownerWin", ow);
        }
    }
    push_map_queue(
        scope,
        global,
        "__diting_pendingElemMeta",
        &resolved,
        meta.into(),
    );
}

/// Record pending top-document `<img>` metadata so `ops.op_fetch_url` can
/// enforce post-redirect `img-src` checks reporting the pre-redirect URL.
pub(crate) fn record_pending_img_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    resolved_url: &str,
) {
    ensure_ops_fetch_hooked(scope, global);
    let meta = v8::Object::new(scope);
    set_prop_str(scope, meta, "dest", "img");
    set_prop(scope, meta, "el", el.into());
    push_map_queue(
        scope,
        global,
        "__diting_pendingElemMeta",
        resolved_url,
        meta.into(),
    );
}

/// Record pending `<iframe>` `csp` attribute metadata for Embedded Enforcement
/// (`Sec-Required-CSP` + `Allow-CSP-From` + subsumption check + nested cascade).
pub(crate) fn record_pending_iframe_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_url: &str,
) {
    ensure_ops_fetch_hooked(scope, global);
    let csp_k = v8_str(scope, "csp");
    let child_attr = call_method(scope, el, "getAttribute", &[csp_k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let parent_req = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "__diting_iframeCsp"))
        .and_then(as_obj)
        .and_then(|c| get_prop(scope, c, "requiredCsp"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (resolved, owner_doc_url) = resolve_elem_url(scope, global, el, raw_url);
    let effective = if child_attr.is_empty() && parent_req.is_empty() {
        String::new()
    } else {
        prop_obj(scope, global, "_OPS")
            .and_then(|ops| {
                let pobj = v8::Object::new(scope);
                let pr = v8_str(scope, &parent_req);
                let ca = v8_str(scope, &child_attr);
                let tu = v8_str(scope, &resolved);
                set_prop(scope, pobj, "parentReq", pr.into());
                set_prop(scope, pobj, "childAttr", ca.into());
                set_prop(scope, pobj, "targetUrl", tu.into());
                let pv = v8::json::stringify(scope, pobj.into())?;
                let emp = v8_str(scope, "");
                let kind = v8_str(scope, "__csp_validate_required__");
                call_method(
                    scope,
                    ops,
                    "op_csp_check_policy",
                    &[pv.into(), emp.into(), kind.into(), emp.into()],
                )
            })
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let active_k = v8_str(scope, "__diting_activeRequiredCsp");
    let eff_v = v8_str(scope, &effective);
    let _ = el.define_own_property(
        scope,
        active_k.into(),
        eff_v.into(),
        PropertyAttribute::DONT_ENUM,
    );
    let low = resolved.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return;
    }
    let embedder_origin = url::Url::parse(&owner_doc_url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let rec = v8::Object::new(scope);
    let rv = v8_str(scope, &effective);
    let ov = v8_str(scope, &embedder_origin);
    set_prop(scope, rec, "requiredCsp", rv.into());
    set_prop(scope, rec, "embedderOrigin", ov.into());
    push_map_queue(
        scope,
        global,
        "__diting_pendingIframeCsp",
        &resolved,
        rec.into(),
    );
}

webidl_cb!(fn cb_fetch_sec_wrap(scope, global, args, mut rv) {
    let Some(orig_fetch) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        return;
    };
    ensure_ops_fetch_hooked(scope, global);

    // Extract optional `integrity` from `init` or `Request` input.
    if args.length() >= 1 {
        let input = args.get(0);
        let init = args.get(1);
        let integ_opt = as_obj(init)
            .and_then(|o| get_prop(scope, o, "integrity"))
            .filter(|v| v.is_string())
            .or_else(|| {
                as_obj(input)
                    .and_then(|o| get_prop(scope, o, "integrity"))
                    .filter(|v| v.is_string())
            })
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.trim().is_empty());
        if let Some(integ) = integ_opt {
            let raw_u = as_obj(input)
                .and_then(|o| get_prop(scope, o, "url"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .or_else(|| {
                    input
                        .to_string(scope)
                        .map(|s| s.to_rust_string_lossy(scope))
                })
                .unwrap_or_default();
            let base = prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let resolved = url::Url::parse(&raw_u)
                .ok()
                .or_else(|| {
                    url::Url::parse(&base)
                        .ok()
                        .and_then(|b| b.join(&raw_u).ok())
                })
                .map(|u| u.to_string())
                .unwrap_or(raw_u);
            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                let iv = v8_str(scope, &integ);
                push_map_queue(
                    scope,
                    global,
                    "__diting_pendingFetchInteg",
                    &resolved,
                    iv.into(),
                );
            }
        }
    }

    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig_fetch.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
});

pub(super) fn install_fetch_sec_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(orig) = get_prop(scope, global, "fetch").filter(|v| v.is_function()) else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, orig);
    if let Some(w) = make_native_fn(scope, cb_fetch_sec_wrap, "fetch", 1, Some(slot)) {
        let k = v8_str(scope, "fetch");
        let _ = global.define_own_property(scope, k.into(), w.into(), PropertyAttribute::NONE);
    }
}
