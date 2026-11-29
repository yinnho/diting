(function () { // @@SCOPE
// god-file split (刀56, dynamic script preparation): __prepareInsertedScript
// in full — type/module/importmap triage, the fetch-driven execution paths
// (retry-on-network-failure-not-404, JSONP/mtop token dance, data: URLs,
// blob URLs), inline eval with __currentScriptNid bracketing, and the
// disconnected-script-stays-unstarted rule. Moved verbatim from bootstrap;
// consumers (insertion_prep.js tree walk, domcore.js script element
// creation) call at runtime through the published hidden global.
// Decode a data: URL whose payload is JavaScript (upstream 0c4740a + f841205
// final form). op_fetch_url's HTTP client cannot fetch the data: scheme, so
// dynamic <script src="data:text/javascript,..."> never ran. Chromium accepts
// any MIME type here (the fetch layer is bypassed entirely), rejects stray
// padding in base64, and handles %-escapes + non-ASCII by re-encoding through
// UTF-8 — matching that shape byte-for-byte avoids a fidelity gap pages can
// probe. _hexv is defined in url_search_params.js; resolution happens at call time.
function _decodeDataScriptUrl(url) {
  const comma = url.indexOf(',');
  if (!url.startsWith('data:') || comma < 5) {
    throw new TypeError('Invalid dynamic script data URL');
  }

  const meta = url.slice(5, comma);
  const fragment = url.indexOf('#', comma + 1);
  const payload = url.slice(comma + 1, fragment < 0 ? url.length : fragment);
  if (meta.split(';').some(part => part.toLowerCase() === 'base64')) {
    let encoded = payload.replace(/[\r\n\t\f ]/g, '');
    const remainder = encoded.length % 4;
    if (remainder === 1 || !/^[A-Za-z0-9+/]*={0,2}$/.test(encoded) || /=/.test(encoded.slice(0, -2))) {
      throw new TypeError('Invalid dynamic script data URL base64');
    }
    if (remainder > 0) encoded += '='.repeat(4 - remainder);
    if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(encoded)) {
      throw new TypeError('Invalid dynamic script data URL base64');
    }
    return new TextDecoder().decode(_base64ToUint8Array(encoded));
  }

  const bytes = [];
  for (let i = 0; i < payload.length; i++) {
    const code = payload.charCodeAt(i);
    if (code === 0x25 && i + 2 < payload.length) {
      const hi = _hexv(payload.charCodeAt(i + 1));
      const lo = _hexv(payload.charCodeAt(i + 2));
      if (hi >= 0 && lo >= 0) {
        bytes.push(hi * 16 + lo);
        i += 2;
        continue;
      }
    }
    if (code < 0x80) {
      bytes.push(code);
    } else {
      const character = String.fromCodePoint(payload.codePointAt(i));
      if (character.length === 2) i++;
      const encoded = new TextEncoder().encode(character);
      for (let j = 0; j < encoded.length; j++) bytes.push(encoded[j]);
    }
  }
  return new TextDecoder().decode(new Uint8Array(bytes));
}

// In-order execution queue drain (the async=false lazy-loader idiom).
// Rust owns the queue — insertion order, readiness, the contiguous-head
// pop (op_script_iorder_complete). JS keeps what is author-facing: the
// bodies themselves, keyed by nid until their slot reaches the head, and
// the eval + load/error events. A failure completes the slot exactly like
// a success (the entry carries failed:true) so one dead script never
// deadlocks the rest of the queue.
const iorderBodies = new Map();
function __drainIorder(nid) {
  const runlist = _OPS.op_script_iorder_complete(nid) || '';
  for (const rn of String(runlist).split(',')) {
    if (!rn) continue;
    const enid = +rn;
    const entry = iorderBodies.get(enid);
    iorderBodies.delete(enid);
    if (!entry) continue;
    const el = typeof _wrapEl === 'function' ? _wrapEl(enid) : null;
    if (entry.body != null && !entry.failed) {
      const prev = _OPS.op_current_script_swap(enid);
      try { (0, eval)(entry.body); }
      catch (e) { globalThis.__diting_reportUncaughtError(e, entry.url); }
      finally { _OPS.op_current_script_swap(prev); }
      try { el && el.dispatchEvent(new Event('load')); } catch (e) {}
    } else {
      try { el && el.dispatchEvent(new Event('error')); } catch (e) {}
    }
  }
}

function __prepareInsertedScript(script) {
  // The whole decision tree — type triage, the empty-script-consumes-no-slot
  // rule, the already-started claim — is one atomic Rust op (the spec's
  // prepare-a-script up to the fetch/eval steps). JS keeps what is genuinely
  // author-facing: the fetch, the eval, the load/error events. Prepare-
  // consumes-slot law survives moves and cloneNode() (upstream 41a8e1c), so
  // a script inserted a second time runs no more than once.
  const prep = JSON.parse(_OPS.op_script_prepare(script._nid) || '{}');
  const kind = prep.kind || 'inert';
  if (kind === 'inert' || kind === 'empty' || kind === 'claimed') return;
  if (kind === 'importmap') {
    // Upstream 34373c3: a dynamically inserted import map registers at its
    // insertion point, using the live document base URL. External import
    // maps are not supported (matching this engine's module pipeline).
    let error = '';
    if (prep.src) {
      error = 'External import maps are not supported';
    } else {
      const base = script.baseURI
        || globalThis.location?.href
        || 'about:blank';
      try {
        error = _OPS.op_add_import_map(prep.code || '', base) || '';
      } catch (e) {
        error = e && e.message ? e.message : String(e);
      }
    }
    if (error) {
      console.error('Import map error:', error);
      queueMicrotask(() => {
        try { script.dispatchEvent(new Event('error')); } catch (_) {}
      });
    }
    return;
  }
  const isModule = kind.indexOf('module') === 0;
  const src = prep.src || null;
  const code = src ? "" : (prep.code || '');
  // currentScript's backing slot lives in Rust (page/scripts.rs writes it
  // through the typed facade around parser scripts); each eval bracket below
  // swaps through the op — one crossing per transition, no dual store.
  if (src) {
    const fullUrl = src.startsWith('http') || src.startsWith('data:')
      ? src
      : new URL(src, globalThis.location?.href || 'http://localhost/').href;
    const pageOrigin = (function() { try { return new URL(globalThis.location?.href || "about:blank").origin; } catch(e) { return ""; } })();
    (async () => {
      try {
        if (isModule) {
          await import(fullUrl);
        } else {
          // The HTML script-fetch algorithm treats an unsuccessful HTTP
          // response as a network error — its body must never become script
          // source (404/500 diagnostic HTML executing as code is both unlike
          // browsers and dangerous). data: URLs bypass the HTTP client
          // entirely and decode in JS (f61493f + 0c4740a/f841205).
          let body;
          if (fullUrl.startsWith('data:')) {
            body = _decodeDataScriptUrl(fullUrl);
          } else if (fullUrl.startsWith('blob:')) {
            // Classic scripts stay MIME-blind (their HTTP path never checked
            // a content-type either); the body lives in __blobObjs.
            const b = globalThis.__blobObjs && globalThis.__blobObjs[fullUrl];
            if (!b || !(b._bytes instanceof Uint8Array)) {
              throw new TypeError('Failed to fetch script: ' + fullUrl);
            }
            body = new TextDecoder().decode(b._bytes);
          } else {
            // Bracket the fetch so the settle loop keeps pumping past its
            // fast-path deadline while this script is still in flight.
            // credentials "include": classic <script src> requests carry and
            // store cookies cross-origin in real browsers (JSONP-era APIs
            // depend on it — taobao mtop's token refresh rotates _m_h5_tk via
            // Set-Cookie on a cross-origin JSONP GET; with "same-origin" the
            // Set-Cookie is dropped and the refresh loops on TOKEN_EMPTY
            // forever, leaving decorated shop pages empty).
            // Lazy-chunk resilience (10-27 复盘: 抖店 UserLimit
            // ChunkLoadError 53414 — a transient network miss on one chunk
            // killed the whole publish flow until a manual refresh). One
            // automatic retry for NETWORK-shaped failures only: 5xx and
            // status-0 fetch errors. 4xx means the resource genuinely
            // isn't there, and policy refusals (SSRF/pattern) must not be
            // re-dialled — those fail identically and instantly.
            const fetchOnce = async () => {
              _OPS.op_dyn_script_fetch_begin();
              try {
                // #126: one real sample per dynamic script load.
                const _rtT0 = globalThis.performance ? performance.now() : 0;
                let raw;
                try {
                  raw = await _OPS.op_fetch_url(fullUrl, "GET", "{}", "", pageOrigin, "no-cors", "include", "\u0000about:client");
                } catch (transport) {
                  // A proxy-connect or reset rejects the op instead of
                  // returning status 0. Same one retry as a status-0 body:
                  // the chunk was never reached, so a second dial is safe.
                  const err = new Error((transport && transport.message) || String(transport));
                  err.__retryable = true;
                  throw err;
                }
                const parsed = JSON.parse(raw);
                __recordFetchTiming(_rtT0, fullUrl, 'script', parsed);
                if (!(parsed.status >= 200 && parsed.status <= 299)) {
                  // status 0 means the op refused before any wire traffic —
                  // the reason rides parsed.error (SSRF/pattern block) or
                  // parsed.corsError (post-response CORS gate). Dropping it
                  // printed a bare "HTTP 0" that read like a server-side
                  // failure (the taobao eg.js chase). The final URL rides
                  // parsed.url for the redirect-shaped refusals — a chain
                  // that ends somewhere other than the src is half the
                  // diagnosis.
                  const why = parsed.error || parsed.corsError;
                  let msg = 'HTTP ' + (parsed.status || 0) + (why ? ': ' + why : '');
                  const fin = parsed.final_url || parsed.url;
                  if (fin && fin !== fullUrl) msg += ' -> ' + fin;
                  const err = new Error(msg);
                  err.__retryable = parsed.status === 0 || (parsed.status >= 500 && parsed.status <= 599);
                  throw err;
                }
                return parsed.body;
              } finally {
                _OPS.op_dyn_script_fetch_end();
              }
            };
            try {
              body = await fetchOnce();
            } catch (e1) {
              if (!e1 || !e1.__retryable) throw e1;
              globalThis.__dynScriptRetries = (globalThis.__dynScriptRetries || 0) + 1;
              await new Promise(r => setTimeout(r, 75));
              body = await fetchOnce();
            }
          }
          if (prep.inorder) {
            // Force-async member: execution order is the queue's, not fetch
            // completion order. The body parks by nid; completing the slot
            // drains the contiguous-ready head — possibly several scripts
            // whose bodies arrived while their predecessors were in flight.
            iorderBodies.set(script._nid, { body: body, url: fullUrl });
            __drainIorder(script._nid);
          } else if (body) {
            const prevCs = _OPS.op_current_script_swap(script._nid);
            try { (0, eval)(body); }
            catch(e) { globalThis.__diting_reportUncaughtError(e, fullUrl); }
            finally { _OPS.op_current_script_swap(prevCs); }
          }
        }
        // dispatchEvent alone routes the on* property handler (element
        // dispatch resolves `on` + type generically) — calling it manually
        // first made onload fire twice. CKEditor's scriptLoader deletes its
        // pending-callback map on the first completion, so the second run
        // threw "Cannot read properties of undefined (reading 'length')"
        // and killed the source-import editor mount (#121). In-order members
        // fire from the queue drain instead — their moment is the slot's,
        // not the fetch's.
        if (!prep.inorder) {
          try { script.dispatchEvent(new Event('load')); } catch(e) {}
        }
      } catch(e) {
        console.error('Dynamic script fetch error (' + fullUrl + '):', e.message);
        if (prep.inorder) {
          // A failed member still completes its queue slot — Chrome fires
          // error on it and proceeds to the next in-order script.
          iorderBodies.set(script._nid, { failed: true, url: fullUrl });
          __drainIorder(script._nid);
        } else {
          // dispatchEvent fires both the onerror property handler and
          // registered listeners (a listener-only consumer still sees failures).
          try { script.dispatchEvent(new Event('error')); } catch(ex) {}
        }
      }
    })();
  } else {
    if (code) {
      if (isModule) {
        const dataUrl = 'data:text/javascript;base64,' + btoa(unescape(encodeURIComponent(code)));
        (async () => {
          try { await import(dataUrl); }
          catch(e) { globalThis.__diting_reportUncaughtError(e); }
        })();
      } else {
        const prevCs = _OPS.op_current_script_swap(script._nid);
        try { (0, eval)(code); }
        catch(e) { globalThis.__diting_reportUncaughtError(e); }
        finally { _OPS.op_current_script_swap(prevCs); }
      }
    }
  }
}

// HTML's script preparation algorithm leaves a disconnected script unstarted.
// When an ancestor is later connected, insertion steps visit every script in
// that subtree in tree order.

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  d('__prepareInsertedScript', __prepareInsertedScript);
  d('_decodeDataScriptUrl', _decodeDataScriptUrl);
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
