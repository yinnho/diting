(function () { // @@SCOPE
// god-file split (刀58, MutationObserver family): the observer class
// (registration options validation, record queueing), the microtask
// flush (__moFlush — one checkpoint, registration order, re-arm on
// callback), the WebKitMutationObserver alias constructor, and
// __notifyMutation (the engine's record entry point: sibling slots,
// per-observer optioned oldValue). All installs are globalThis member
// forms; cross-file consumers (domcore dispatch, ctor_ladders,
// shape_fix, global_surface, window_order, worker) call at runtime.
// _wrap (domcore global) and __diting_mkMutationRecord (platform_bundle
// published) resolve at runtime. Native marking migrated here (刀22).
const _markNative = globalThis.__diting_markNative;
// Registry, matching, and the record queues are native (ops/mo.rs) — this
// file keeps the author-facing face only: the class object, record object
// construction (wrappers are page-visible), and callback invocation. The
// moid → observer-object map is face resolution, not semantic state — the
// same shape as CE registry objects staying in JS.
globalThis.__moById = new Map();
// Mirror of the live registration count, refreshed by every observe/
// disconnect op return. A fast-path gate cache for the domcore mutation
// sites (skip pre-mutation capture when nobody watches) — never read for
// semantics; Rust is the only matcher.
globalThis.__moCount = 0;
globalThis.MutationObserver = class MutationObserver {
  constructor(callback) {
    this._callback = callback;
    this._moid = _OPS.op_mo_new();
    globalThis.__moById.set(this._moid, this);
    __hideOwn(this);
  }
  observe(target, options) {
    // WebIDL validates parameter 1 first (Chrome: "parameter 1 is not of
    // type 'Node'."), then the dictionary needs at least one of the three
    // mutation kinds true — both messages pinned against Chrome 155 (#272).
    if (!target || typeof target._nid !== 'number') {
      throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
    }
    const o = options || {};
    // Chrome's dictionary coercion: the option-value keys imply their
    // family when the family's own key is ABSENT — attributeOldValue/
    // attributeFilter imply attributes (and records really are delivered
    // for {attributeOldValue:true} alone), characterDataOldValue implies
    // characterData. An explicitly-false family key kills the implication:
    // {attributes:false, attributeOldValue:true} throws (Chrome 155 probe).
    const effAttrs = o.attributes !== undefined
      ? !!o.attributes : (!!o.attributeOldValue || Array.isArray(o.attributeFilter));
    const effCd = o.characterData !== undefined ? !!o.characterData : !!o.characterDataOldValue;
    if (!o.childList && !effAttrs && !effCd) {
      throw new TypeError("Failed to execute 'observe' on 'MutationObserver': The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
    }
    // Normalize once (the spec snapshots the dictionary at observe time):
    // the notify bridge reads the effective booleans, not the raw ones.
    const normalized = {
      childList: !!o.childList,
      attributes: effAttrs,
      characterData: effCd,
      subtree: !!o.subtree,
      attributeOldValue: !!o.attributeOldValue,
      characterDataOldValue: !!o.characterDataOldValue,
    };
    if (Array.isArray(o.attributeFilter)) normalized.attributeFilter = o.attributeFilter;
    // Re-observing the same target replaces the options (never stacks a
    // second entry — Chrome delivers one record per mutation per observer);
    // the replacement is the registry's, in Rust.
    globalThis.__moCount = _OPS.op_mo_observe(
      this._moid, target._nid,
      normalized.childList, normalized.attributes, normalized.characterData,
      normalized.subtree, normalized.attributeOldValue, normalized.characterDataOldValue,
      Array.isArray(normalized.attributeFilter) ? normalized.attributeFilter.join(',') : '');
  }
  disconnect() {
    // Chrome empties the record queue on disconnect: a queued-but-undelivered
    // record is dropped, and the flush loop skips unregistered observers —
    // both fall out of the registry dropping the entry wholesale.
    globalThis.__moCount = _OPS.op_mo_disconnect(this._moid);
  }
  takeRecords() {
    return __moBuildRecords(JSON.parse(_OPS.op_mo_take_records(this._moid) || '[]'));
  }
};
// All records queued in the same synchronous block deliver in ONE callback
// per observer, at one microtask checkpoint, in registration order (Chrome
// truth: 3 sync childList mutations → calls=1, records=3). Mutations during
// a callback re-arm the flush for the next checkpoint.
globalThis.__moFlush = function () {
  globalThis.__moFlushArmed = false;
  const batches = JSON.parse(_OPS.op_mo_flush_drain() || '[]');
  const sharedCache = new Map();
  for (const batch of batches) {
    const obs = globalThis.__moById.get(batch.m);
    if (!obs || !batch.r.length) continue;
    const records = __moBuildRecords(batch.r, sharedCache);
    try { obs._callback.call(obs, records, obs); }
    catch (e) { globalThis.__diting_reportUncaughtError(e); }
  }
};
globalThis.__moFlushArmed = false;
// Arming factored out: the mutation ops themselves queue records inside
// their tree crossings now (the scan/attr/text payloads carry `mo: true`
// when anyone matched), so domcore arms through this after reading the
// payload flag — same one-checkpoint semantics as the composite path.
globalThis.__moArm = function () {
  if (!globalThis.__moFlushArmed) {
    globalThis.__moFlushArmed = true;
    Promise.resolve().then(globalThis.__moFlush);
  }
};
// (#39) Chrome exposes WebKitMutationObserver as an alias of the same
// constructor (zone.js patches both names; it skips absent classes, but
// `typeof WebKitMutationObserver` must be 'function'). A data prop holding
// the shared function survives the V8 snapshot and shares its native mark.
globalThis.WebKitMutationObserver = globalThis.MutationObserver;
// prevNid/nextNid carry the record's sibling slots (post-insertion
// neighbours for additions, pre-removal neighbours for removals; null for
// replace-all records like innerHTML/textContent writes). oldValue arrives
// from the mutation site (previous attribute value / previous text) and is
// attached per observer only when that observer asked for it — Chrome
// leaves oldValue null for observers without attributeOldValue/
// characterDataOldValue.
// Record construction is the author-facing half: wrappers are page-visible
// objects, and observers whose effective oldValue gating agrees must share
// ONE record instance (Chrome truth) — the dedup keys on (seq, old). The
// cache is per-build-batch: within one flush or one takeRecords call.
globalThis.__moBuildRecords = function(payloads, cache) {
  // The dedup cache spans EVERY observer batch of one flush: observers whose
  // option sets agree receive the very same record instance (Chrome truth).
  cache = cache || new Map();
  return payloads.map(p => {
    const key = p.seq + '|' + (p.old === null ? '\u0000' : p.old);
    let rec = cache.get(key);
    if (!rec) {
      rec = __diting_mkMutationRecord({
        type: p.type,
        target: _wrap(p.target) || null,
        addedNodes: __diting_mkNodeList((p.added || []).map(nid => _wrap(nid)).filter(Boolean)),
        removedNodes: __diting_mkNodeList((p.removed || []).map(nid => _wrap(nid)).filter(Boolean)),
        attributeName: p.attr || null,
        oldValue: p.old === undefined ? null : p.old,
        previousSibling: p.prev != null ? (_wrap(p.prev) || null) : null,
        nextSibling: p.next != null ? (_wrap(p.next) || null) : null,
      });
      cache.set(key, rec);
    }
    return rec;
  });
};
// The thin bridge every domcore mutation site calls: matching, filtering,
// subtree walking, and queueing all happen in the one op crossing. What
// comes back is only "did anyone care" — the microtask arming decision.
globalThis.__notifyMutation = function(type, target_nid, addedNodes, removedNodes, attributeName, oldValue, prevNid, nextNid) {
  if (!globalThis.__moCount) return;
  const matched = _OPS.op_mo_notify(
    type, target_nid,
    (addedNodes || []).join(','), (removedNodes || []).join(','),
    attributeName || '', oldValue != null, oldValue == null ? '' : String(oldValue),
    prevNid || 0, nextNid || 0);
  if (matched) globalThis.__moArm();
};

// 刀58: marking migrated from bootstrap's native-mark list.
_markNative(globalThis.MutationObserver);

// @@EXPORTS-BEGIN generated by tools/webplatform/analyze/analyze.mjs --gen-exports - do not edit
{
  // Only names the window does not already carry are defined (hidden, non-enumerable) - a Chrome-visible global keeps its value.
  const own = (n) => Object.prototype.hasOwnProperty.call(globalThis, n);
  const hide = (globalThis.__diting_hide_list || (globalThis.__diting_hide_list = []));
  const d = (n, v) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { value: v, writable: true, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
  const a = (n, get, set) => { if (own(n)) return; try { Object.defineProperty(globalThis, n, { get, set, enumerable: false, configurable: true }); hide.push(n); } catch (e) {} };
}
// @@EXPORTS-END
}).call(globalThis); // @@SCOPE-END
