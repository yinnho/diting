//! module: storage
//! layer: L2
//! exposes: localStorage, sessionStorage
//! requires-load: gen/storage
//! requires-call: legacy:_OPS, legacy:location

// Storage behavior only; the interface shape (classes, descriptors, the
// legacy-platform-object Proxy, conversions, error wording) is generated from
// WebIDL in gen/storage.gen.js. This file supplies the BACKING objects the
// generated createStorage() delegates to.
//
// localStorage syncs through the Rust-side process-global origin map
// (`op_storage_read` / `op_storage_write`) so writes survive immediate reloads
// and stay visible across same-origin tabs; sessionStorage stays memory-only
// (per-tab lifetime is the spec'd behavior). Opaque origins (`data:`,
// `about:blank` -> `"null"`) stay memory-only too.
const gen = require('gen/storage');

function makeBacking(persistent) {
  const data = Object.create(null);

  const originOrNull = () => {
    const origin = location.origin;
    return (!origin || origin === 'null') ? null : origin;
  };
  const flushNow = (op, key, value) => {
    if (!persistent) return;
    try {
      const origin = originOrNull();
      if (origin === null) return;
      // Whole-object writes race across same-origin realms: one tab can
      // snapshot before another tab's write and then clobber it. Ship the
      // mutation instead; Rust applies it atomically to the shared map.
      const write = { __diting_op: op };
      if (key !== undefined) write.key = key;
      if (value !== undefined) write.value = value;
      _OPS.op_storage_write(origin, JSON.stringify(write));
    } catch (e) { }
  };
  const ensureLoaded = () => {
    if (!persistent) return;
    try {
      const origin = originOrNull();
      if (origin === null) return;
      const entries = JSON.parse(_OPS.op_storage_read(origin));
      for (const k of Object.keys(data)) {
        if (!Object.prototype.hasOwnProperty.call(entries, k)) delete data[k];
      }
      for (const k in entries) data[k] = entries[k];
    } catch (e) { }
  };

  // localStorage changes are announced to every other same-origin window.
  // The document that wrote does not hear its own event. Engine bookkeeping
  // keys (the IndexedDB mirror) are not page storage.
  const notifyStorage = (key, oldValue, newValue) => {
    if (typeof key === 'string' && key.indexOf('__diting_idb__') === 0) return;
    let area = null;
    try { area = globalThis.localStorage; } catch (e) {}
    const init = { key, oldValue, newValue, url: String(location.href || ''), storageArea: area };
    const source = globalThis.__diting_incumbentWindow || globalThis;
    const deliver = (win) => {
      if (!win || win === source) return;
      try { win.dispatchEvent(new globalThis.StorageEvent('storage', init)); } catch (e) {}
    };
    deliver(globalThis);
    try {
      const frames = globalThis.document.querySelectorAll('iframe');
      for (let i = 0; i < frames.length; i++) deliver(frames[i].contentWindow);
    } catch (e) {}
  };

  return {
    get length() { ensureLoaded(); return Object.keys(data).length; },
    key(i) { ensureLoaded(); const ks = Object.keys(data); return i < ks.length ? ks[i] : null; },
    getItem(k) { ensureLoaded(); return (k in data) ? data[k] : null; },
    setItem(k, v) {
      ensureLoaded();
      const next = String(v);
      const had = Object.prototype.hasOwnProperty.call(data, k);
      const old = had ? data[k] : null;
      if (had && old === next) return;
      data[k] = next;
      flushNow('set', k, next);
      if (persistent) notifyStorage(k, old, next);
    },
    removeItem(k) {
      ensureLoaded();
      if (!Object.prototype.hasOwnProperty.call(data, k)) return;
      const old = data[k];
      delete data[k];
      flushNow('remove', k);
      if (persistent) notifyStorage(k, old, null);
    },
    clear() {
      ensureLoaded();
      if (!Object.keys(data).length) return;
      for (const k of Object.keys(data)) delete data[k];
      flushNow('clear');
      if (persistent) notifyStorage(null, null, null);
    },
    supportedPropertyNames() { ensureLoaded(); return Object.keys(data); },
  };
}

P.exposeValue('localStorage', gen.createStorage(makeBacking(true)));
P.exposeValue('sessionStorage', gen.createStorage(makeBacking(false)));
