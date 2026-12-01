(function () {
// Final snapshot-time native sweep: runs AFTER all late JS modules
// (css_rules, videoframe_gaps, speech_gaps, stub_members, window_order, etc.)
// so every WebIDL constructor, prototype method/accessor, window method, and
// chrome.* helper reports `[native code]` with its expected `.name`.
const _markNative = globalThis.__diting_markNative;
if (typeof _markNative !== 'function') return;
const _toStr = Function.prototype.toString;
const _gopn = Object.getOwnPropertyNames;
const _gopd = Object.getOwnPropertyDescriptor;
const _def = Object.defineProperty;
const _seen = new Set();

function fixAndMark(fn, expectedName) {
  if (typeof fn !== 'function') return;
  if (expectedName) {
    const cur = fn.name;
    if (cur === '' || cur === 'get' || cur === 'set' || cur === 'value' || cur === 'Ctor') {
      try { _def(fn, 'name', { value: expectedName, configurable: true }); } catch (e) {}
    }
  }
  let s = '';
  try { s = _toStr.call(fn); } catch (e) { return; }
  if (s.indexOf('[native code]') !== -1) return;
  _markNative(fn);
}

function sweepObj(obj, ctorName) {
  if (!obj || (typeof obj !== 'object' && typeof obj !== 'function')) return;
  if (_seen.has(obj)) return;
  _seen.add(obj);
  let keys;
  try { keys = _gopn(obj); } catch (e) { return; }
  for (let i = 0; i < keys.length; i++) {
    const p = keys[i];
    if (p.startsWith('_') || p.indexOf('diting') !== -1) continue;
    let d;
    try { d = _gopd(obj, p); } catch (e) { continue; }
    if (!d) continue;
    if (typeof d.value === 'function') {
      fixAndMark(d.value, p === 'constructor' && ctorName ? ctorName : p);
    }
    if (typeof d.get === 'function') fixAndMark(d.get, 'get ' + p);
    if (typeof d.set === 'function') fixAndMark(d.set, 'set ' + p);
  }
}

const gKeys = _gopn(globalThis);
for (let i = 0; i < gKeys.length; i++) {
  const k = gKeys[i];
  if (k.startsWith('_') || k.indexOf('diting') !== -1) continue;
  let d;
  try { d = _gopd(globalThis, k); } catch (e) { continue; }
  if (!d) continue;
  if (typeof d.get === 'function') fixAndMark(d.get, 'get ' + k);
  if (typeof d.set === 'function') fixAndMark(d.set, 'set ' + k);
  if (typeof d.value === 'function') {
    fixAndMark(d.value, k);
    if (/^[A-Z]/.test(k) && d.value.prototype) {
      sweepObj(d.value.prototype, k);
    }
  }
}

if (globalThis.Window && globalThis.Window.prototype) sweepObj(globalThis.Window.prototype, 'Window');
if (globalThis.chrome) {
  sweepObj(globalThis.chrome, '');
  if (globalThis.chrome.app) sweepObj(globalThis.chrome.app, '');
}
if (globalThis.Intl) {
  const iKeys = _gopn(globalThis.Intl);
  for (let i = 0; i < iKeys.length; i++) {
    const k = iKeys[i];
    const v = globalThis.Intl[k];
    if (typeof v === 'function') {
      fixAndMark(v, k);
      if (v.prototype) sweepObj(v.prototype, k);
    }
  }
}
})();
