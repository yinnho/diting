(function() {
  if (globalThis.__diting_dom_dbg) return globalThis.__diting_dom_dbg;

  var state = {
    cfg: { frameId: '', eventSessions: [], xhrSessions: [], domSessions: [] },
    dom: null,
    xhrHooked: false,
    domHooked: false,
    inHook: false,
    detachedSeqs: new Set(),
    boundSeqNodes: new Map()
  };

  var _markNativeFn = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.markNative === 'function')
    ? globalThis.__diting_cdp.markNative
    : null;
  function markNative(fn) {
    if (typeof _markNativeFn === 'function') {
      try { _markNativeFn(fn); } catch (_) {}
    }
    return fn;
  }

  var _insp = null;
  function claimInspector() {
    if (!_insp && typeof globalThis.__diting_inspector_claim === 'function') {
      try { _insp = globalThis.__diting_inspector_claim(); } catch (_) {}
    }
    return _insp;
  }
  claimInspector();

  function pauseSession(sid, reason, dataObj) {
    var insp = claimInspector();
    var sched = insp && insp.schedulePause;
    if (typeof sched !== 'function') return;
    if (!sched(sid, reason, JSON.stringify(dataObj))) return;
    try {
      (function __diting_dom_debugger_pause__() { return 0; })();
    } finally {
      var cancel = insp && insp.cancelPause;
      if (typeof cancel === 'function') cancel(sid);
    }
  }

  function emitToSession(sid, method, params) {
    var insp = claimInspector();
    var emit = insp && insp.emit;
    if (typeof emit === 'function') {
      emit(sid, JSON.stringify({ method: method, params: params }));
    }
  }

  function beforeEventListener(target, typeStr) {
    var sessions = state.cfg && state.cfg.eventSessions;
    if (!sessions || !sessions.length) return;
    var snap = sessions.slice();
    var evLow = String(typeStr || '').toLowerCase();
    var actualTargetName = 'EventTargetImpl';
    if (target) {
      if (target === globalThis || (typeof window !== 'undefined' && target === window) || target.window === target) {
        actualTargetName = 'Window';
      } else if (typeof target.nodeType === 'number' && target.nodeName) {
        actualTargetName = String(target.nodeName);
      } else {
        var cn = (target.constructor && target.constructor.name) ? String(target.constructor.name) : '';
        actualTargetName = (!cn || cn === 'EventTarget') ? 'EventTargetImpl' : cn;
      }
    }
    var tgtLow = actualTargetName.toLowerCase();
    for (var i = 0; i < snap.length; i++) {
      var s = snap[i];
      var hit = false;
      for (var j = 0; j < s.rules.length; j++) {
        var r = s.rules[j];
        if (r.ev === evLow && (r.tgt === '*' || r.tgt === tgtLow)) {
          hit = true;
          break;
        }
      }
      if (hit) {
        pauseSession(s.sid, 'EventListener', {
          eventName: 'listener:' + String(typeStr || ''),
          targetName: actualTargetName
        });
      }
    }
  }

  function resolveReqUrl(raw) {
    var s = (raw === undefined || raw === null) ? '' : String(raw);
    if (!s) return '';
    var cw = globalThis.__diting_current_win;
    var base = (cw && cw.location && cw.location.href)
      || (typeof location !== 'undefined' && location && location.href)
      || undefined;
    try {
      return base ? new URL(s, base).href : new URL(s).href;
    } catch (_) {
      return s;
    }
  }

  function checkXhrPause(reqUrl) {
    var sessions = state.cfg && state.cfg.xhrSessions;
    if (!sessions || !sessions.length) return;
    var snap = sessions.slice();
    var u = String(reqUrl == null ? '' : reqUrl);
    for (var i = 0; i < snap.length; i++) {
      var s = snap[i];
      for (var j = 0; j < s.patterns.length; j++) {
        var pat = s.patterns[j];
        if (u.indexOf(pat) !== -1) {
          pauseSession(s.sid, 'XHR', { breakpointURL: pat, url: u });
          break;
        }
      }
    }
  }

  function hasInternalHeader(hdrs) {
    if (!hdrs || typeof hdrs !== 'object') return false;
    try {
      if (typeof hdrs.has === 'function') {
        if (hdrs.has('__diting_worker_wid') || hdrs.has('__diting_resource_type')) return true;
      }
      if ('__diting_worker_wid' in hdrs || '__diting_resource_type' in hdrs) return true;
    } catch (_) {}
    return false;
  }

  function isWorkerOrInternalFetch(input, init) {
    if (init && typeof init === 'object' && hasInternalHeader(init.headers)) return true;
    if (input && typeof input === 'object' && hasInternalHeader(input.headers)) return true;
    return false;
  }

  function ensureXhrHooks() {
    if (state.xhrHooked) return;
    state.xhrHooked = true;
    if (typeof globalThis.fetch === 'function') {
      var origFetch = globalThis.fetch;
      var wrappedFetch = markNative(function fetch(input, init) {
        if (state.cfg && state.cfg.xhrSessions && state.cfg.xhrSessions.length && !isWorkerOrInternalFetch(input, init)) {
          var reqUrl = '';
          if (input && typeof input === 'object' && typeof input.url === 'string') {
            reqUrl = resolveReqUrl(input.url);
          } else if (typeof URL === 'function' && input instanceof URL) {
            reqUrl = String(input.href || '');
          } else {
            reqUrl = resolveReqUrl(input);
          }
          checkXhrPause(reqUrl);
        }
        return origFetch.apply(this, arguments);
      });
      globalThis.fetch = wrappedFetch;
    }
    if (typeof XMLHttpRequest === 'function' && XMLHttpRequest.prototype) {
      var xp = XMLHttpRequest.prototype;
      var origOpen = xp.open;
      var origSend = xp.send;
      if (typeof origOpen === 'function' && typeof origSend === 'function') {
        xp.open = markNative(function open(method, url) {
          try {
            Object.defineProperty(this, '__diting_dbg_xhr_url', {
              value: resolveReqUrl(url),
              writable: true,
              configurable: true,
              enumerable: false
            });
          } catch (_) {}
          return origOpen.apply(this, arguments);
        });
        xp.send = markNative(function send() {
          if (state.cfg && state.cfg.xhrSessions && state.cfg.xhrSessions.length && !(this && this.__diting_worker_wid)) {
            var u = (this && typeof this.__diting_dbg_xhr_url === 'string')
              ? this.__diting_dbg_xhr_url
              : ((this && typeof this.__diting_xhr_u === 'string') ? this.__diting_xhr_u : '');
            checkXhrPause(u);
          }
          return origSend.apply(this, arguments);
        });
      }
    }
  }

  function bindDomBreakpoints() {
    var dom = state.dom;
    if (!dom || !state.cfg || !state.cfg.domSessions) return;
    for (var i = 0; i < state.cfg.domSessions.length; i++) {
      var ds = state.cfg.domSessions[i];
      for (var j = 0; j < ds.bps.length; j++) {
        var bp = ds.bps[j];
        var seq = bp[2];
        if (state.detachedSeqs.has(seq)) continue;
        if (!state.boundSeqNodes.has(seq)) {
          var n = dom.byFrontId(bp[0], ds.domSid);
          if (n) state.boundSeqNodes.set(seq, n);
        }
      }
    }
  }

  function buildSessionNodeMap(ds, dom) {
    var map = new Map();
    if (!dom) return map;
    for (var j = 0; j < ds.bps.length; j++) {
      var bp = ds.bps[j];
      var nid = bp[0], kind = bp[1], seq = bp[2];
      if (state.detachedSeqs.has(seq)) continue;
      var node = state.boundSeqNodes.get(seq);
      if (!node) {
        node = dom.byFrontId(nid, ds.domSid);
        if (node) state.boundSeqNodes.set(seq, node);
      }
      if (!node) continue;
      var entry = map.get(node);
      if (!entry) {
        entry = { nodeId: nid, types: Object.create(null) };
        map.set(node, entry);
      }
      entry.types[kind] = true;
    }
    return map;
  }

  function clearSubtreeBreakpoints(root) {
    if (!root) return;
    var subtree = new Set();
    var stack = [root];
    while (stack.length) {
      var cur = stack.pop();
      if (!cur || subtree.has(cur)) continue;
      subtree.add(cur);
      if (cur.nodeType === 1) {
        var sr = cur.shadowRoot || cur._shadowRoot;
        if (sr) stack.push(sr);
      }
      if (cur.childNodes) {
        for (var i = 0; i < cur.childNodes.length; i++) stack.push(cur.childNodes[i]);
      }
    }
    state.boundSeqNodes.forEach(function(node, seq) {
      if (subtree.has(node)) {
        state.detachedSeqs.add(seq);
      }
    });
  }

  function ensurePublished(ds, dom, targetNode) {
    if (!dom || !targetNode) return 0;
    dom.id(targetNode);
    if (ds.docPublished) {
      var p = dom.publishPath(ds.domSid, targetNode, state.cfg.frameId, ds.includeWs);
      if (p.events && p.events.length) {
        for (var i = 0; i < p.events.length; i++) {
          emitToSession(ds.sid, p.events[i].method, p.events[i].params);
        }
      }
      return p.nodeId || dom.frontId(targetNode);
    }
    return dom.frontId(targetNode);
  }

  function preEmitChildRemoved(dom, oldParent, child) {
    if (!dom || !oldParent || !child) return;
    var parentId = dom.reg.frontIds.get(oldParent);
    var childId = dom.reg.frontIds.get(child);
    if (!parentId || !childId) return;
    var sids = dom.publishedSids(oldParent);
    if (!sids.length) return;
    var preMap = dom.reg.preRemoved || (dom.reg.preRemoved = new WeakMap());
    for (var i = 0; i < sids.length; i++) {
      var domSid = sids[i];
      if (!dom.isExp(domSid, oldParent) || !dom.isPub(domSid, child)) continue;
      var set = preMap.get(child);
      if (!set) { set = new Set(); preMap.set(child, set); }
      if (set.has(domSid)) continue;
      set.add(domSid);
      var colon = domSid.lastIndexOf(':');
      var rawSid = colon > 0 ? domSid.slice(0, colon) : domSid;
      emitToSession(rawSid, 'DOM.childNodeRemoved', {
        parentNodeId: parentId,
        nodeId: childId
      });
    }
  }

  function willRemoveNode(child) {
    var dom = state.dom;
    var sessions = state.cfg && state.cfg.domSessions;
    if (!dom || !sessions || !sessions.length || !child || !child.parentNode) return;
    bindDomBreakpoints();
    var oldParent = child.parentNode;
    var snap = sessions.slice();
    var hits = [];
    for (var i = 0; i < snap.length; i++) {
      var ds = snap[i];
      var map = buildSessionNodeMap(ds, dom);
      if (!map.size) continue;
      var direct = map.get(child);
      if (direct && direct.types['node-removed']) {
        hits.push({ ds: ds, data: { nodeId: direct.nodeId, type: 'node-removed' }, target: null });
        continue;
      }
      var anc = oldParent;
      while (anc) {
        var ae = map.get(anc);
        if (ae && ae.types['subtree-modified']) {
          hits.push({
            ds: ds,
            ancId: ae.nodeId,
            target: child
          });
          break;
        }
        anc = anc.parentNode;
      }
    }
    if (!hits.length) return;
    preEmitChildRemoved(dom, oldParent, child);
    for (var h = 0; h < hits.length; h++) {
      var item = hits[h];
      var payload = item.data;
      if (!payload) {
        var tid = ensurePublished(item.ds, dom, item.target);
        payload = {
          nodeId: item.ancId,
          targetNodeId: tid,
          type: 'subtree-modified',
          insertion: false
        };
      }
      pauseSession(item.ds.sid, 'DOM', payload);
    }
  }

  function willInsertNode(parent) {
    var dom = state.dom;
    var sessions = state.cfg && state.cfg.domSessions;
    if (!dom || !sessions || !sessions.length || !parent) return;
    bindDomBreakpoints();
    var snap = sessions.slice();
    for (var i = 0; i < snap.length; i++) {
      var ds = snap[i];
      var map = buildSessionNodeMap(ds, dom);
      if (!map.size) continue;
      var anc = parent;
      while (anc) {
        var ae = map.get(anc);
        if (ae && ae.types['subtree-modified']) {
          var tid = ensurePublished(ds, dom, parent);
          pauseSession(ds.sid, 'DOM', {
            nodeId: ae.nodeId,
            targetNodeId: tid,
            type: 'subtree-modified',
            insertion: true
          });
          break;
        }
        anc = anc.parentNode;
      }
    }
  }

  function willModifyAttribute(el) {
    var dom = state.dom;
    var sessions = state.cfg && state.cfg.domSessions;
    if (!dom || !sessions || !sessions.length || !el) return;
    bindDomBreakpoints();
    var snap = sessions.slice();
    for (var i = 0; i < snap.length; i++) {
      var ds = snap[i];
      var map = buildSessionNodeMap(ds, dom);
      var entry = map.get(el);
      if (entry && entry.types['attribute-modified']) {
        pauseSession(ds.sid, 'DOM', {
          nodeId: entry.nodeId,
          type: 'attribute-modified'
        });
      }
    }
  }

  function didModifyCharacterData(textNode) {
    var dom = state.dom;
    var sessions = state.cfg && state.cfg.domSessions;
    if (!dom || !sessions || !sessions.length || !textNode) return;
    bindDomBreakpoints();
    var snap = sessions.slice();
    for (var i = 0; i < snap.length; i++) {
      var ds = snap[i];
      var map = buildSessionNodeMap(ds, dom);
      if (!map.size) continue;
      var anc = textNode.parentNode;
      while (anc) {
        var ae = map.get(anc);
        if (ae && ae.types['subtree-modified']) {
          var tid = ensurePublished(ds, dom, textNode);
          pauseSession(ds.sid, 'DOM', {
            nodeId: ae.nodeId,
            targetNodeId: tid,
            type: 'subtree-modified',
            insertion: false
          });
          break;
        }
        anc = anc.parentNode;
      }
    }
  }

  function isActiveDomHook() {
    return !state.inHook
      && !globalThis.__diting_in_parser_mutation
      && state.cfg
      && state.cfg.domSessions
      && state.cfg.domSessions.length > 0;
  }

  function isPlainFragment(n) {
    return !!(n && n.nodeType === 11 && n.nodeName === '#document-fragment' && !n.host);
  }

  function canInsertWithoutCycle(parent, child) {
    if (!parent || !child || typeof child !== 'object' || typeof child.nodeType !== 'number') return false;
    if (child === parent) return false;
    if (typeof child.contains === 'function' && child.contains(parent)) return false;
    return true;
  }

  function ensureDomHooks() {
    if (state.domHooked) return;
    state.domHooked = true;

    if (typeof Node === 'function' && Node.prototype) {
      var np = Node.prototype;
      var origAppendChild = np.appendChild;
      var origInsertBefore = np.insertBefore;
      var origRemoveChild = np.removeChild;
      var origReplaceChild = np.replaceChild;

      np.appendChild = markNative(function appendChild(child) {
        if (!isActiveDomHook() || !canInsertWithoutCycle(this, child)) {
          return origAppendChild.apply(this, arguments);
        }
        state.inHook = true;
        try {
          if (!isPlainFragment(child) && child.parentNode) {
            var oldP = child.parentNode;
            willRemoveNode(child);
            origRemoveChild.call(oldP, child);
            clearSubtreeBreakpoints(child);
          }
          if (!isPlainFragment(child) || (child.childNodes && child.childNodes.length > 0)) {
            willInsertNode(this);
          }
          return origAppendChild.apply(this, arguments);
        } finally {
          state.inHook = false;
        }
      });

      np.insertBefore = markNative(function insertBefore(child, refNode) {
        var refInvalid = refNode !== null && refNode !== undefined && (!refNode || refNode.parentNode !== this);
        if (!isActiveDomHook() || refInvalid || !canInsertWithoutCycle(this, child)) {
          return origInsertBefore.apply(this, arguments);
        }
        state.inHook = true;
        try {
          if (!isPlainFragment(child) && child.parentNode) {
            var oldP = child.parentNode;
            willRemoveNode(child);
            origRemoveChild.call(oldP, child);
            clearSubtreeBreakpoints(child);
            if (refNode === child) refNode = null;
          }
          if (!isPlainFragment(child) || (child.childNodes && child.childNodes.length > 0)) {
            willInsertNode(this);
          }
          var callArgs = Array.prototype.slice.call(arguments);
          callArgs[1] = refNode;
          return origInsertBefore.apply(this, callArgs);
        } finally {
          state.inHook = false;
        }
      });

      np.removeChild = markNative(function removeChild(child) {
        if (!isActiveDomHook() || !child || child.parentNode !== this) {
          var res = origRemoveChild.apply(this, arguments);
          if (child) clearSubtreeBreakpoints(child);
          return res;
        }
        state.inHook = true;
        try {
          willRemoveNode(child);
          var out = origRemoveChild.apply(this, arguments);
          clearSubtreeBreakpoints(child);
          return out;
        } finally {
          state.inHook = false;
        }
      });

      np.replaceChild = markNative(function replaceChild(newChild, oldChild) {
        if (!isActiveDomHook() || !oldChild || oldChild.parentNode !== this || !canInsertWithoutCycle(this, newChild)) {
          var res = origReplaceChild.apply(this, arguments);
          if (oldChild) clearSubtreeBreakpoints(oldChild);
          return res;
        }
        state.inHook = true;
        try {
          if (!isPlainFragment(newChild) && newChild.parentNode && newChild !== oldChild) {
            var oldP = newChild.parentNode;
            willRemoveNode(newChild);
            origRemoveChild.call(oldP, newChild);
            clearSubtreeBreakpoints(newChild);
          }
          willRemoveNode(oldChild);
          if (!isPlainFragment(newChild) || (newChild.childNodes && newChild.childNodes.length > 0)) {
            willInsertNode(this);
          }
          var out = origReplaceChild.apply(this, arguments);
          clearSubtreeBreakpoints(oldChild);
          return out;
        } finally {
          state.inHook = false;
        }
      });

      var nvDesc = Object.getOwnPropertyDescriptor(np, 'nodeValue');
      if (nvDesc && typeof nvDesc.set === 'function') {
        var origNvSet = nvDesc.set;
        Object.defineProperty(np, 'nodeValue', {
          get: nvDesc.get,
          set: markNative(function set(val) {
            if (!isActiveDomHook() || !(this && (this.nodeType === 3 || this.nodeType === 4 || this.nodeType === 7 || this.nodeType === 8))) {
              return origNvSet.call(this, val);
            }
            state.inHook = true;
            try {
              origNvSet.call(this, val);
            } finally {
              state.inHook = false;
            }
            didModifyCharacterData(this);
          }),
          enumerable: nvDesc.enumerable,
          configurable: nvDesc.configurable
        });
      }
    }

    if (typeof Element === 'function' && Element.prototype) {
      var ep = Element.prototype;
      ['setAttribute', 'setAttributeNS', 'removeAttribute', 'removeAttributeNS'].forEach(function(m) {
        var orig = ep[m];
        if (typeof orig !== 'function') return;
        ep[m] = markNative(function() {
          if (!isActiveDomHook()) return orig.apply(this, arguments);
          state.inHook = true;
          try {
            willModifyAttribute(this);
            return orig.apply(this, arguments);
          } finally {
            state.inHook = false;
          }
        });
      });
    }

    if (typeof CharacterData === 'function' && CharacterData.prototype) {
      var cdp = CharacterData.prototype;
      var dDesc = Object.getOwnPropertyDescriptor(cdp, 'data');
      if (dDesc && typeof dDesc.set === 'function') {
        var origDataSet = dDesc.set;
        Object.defineProperty(cdp, 'data', {
          get: dDesc.get,
          set: markNative(function set(val) {
            if (!isActiveDomHook()) return origDataSet.call(this, val);
            state.inHook = true;
            try {
              origDataSet.call(this, val);
            } finally {
              state.inHook = false;
            }
            didModifyCharacterData(this);
          }),
          enumerable: dDesc.enumerable,
          configurable: dDesc.configurable
        });
      }
    }
  }

  var api = {
    applyConfig: function(cfg) {
      claimInspector();
      if (globalThis.__diting_cdp && globalThis.__diting_cdp.dom) {
        state.dom = globalThis.__diting_cdp.dom;
      }
      state.cfg = cfg || { frameId: '', eventSessions: [], xhrSessions: [], domSessions: [] };
      if (state.cfg.eventSessions && state.cfg.eventSessions.length > 0) {
        Object.defineProperty(globalThis, '__diting_before_event_listener', {
          value: beforeEventListener,
          writable: true,
          configurable: true,
          enumerable: false
        });
      } else {
        try { delete globalThis.__diting_before_event_listener; } catch (_) {}
      }
      if (state.cfg.xhrSessions && state.cfg.xhrSessions.length > 0) {
        ensureXhrHooks();
      }
      if (state.cfg.domSessions && state.cfg.domSessions.length > 0) {
        ensureDomHooks();
        bindDomBreakpoints();
      }
    }
  };

  Object.defineProperty(globalThis, '__diting_dom_dbg', {
    value: api,
    writable: true,
    configurable: true,
    enumerable: false
  });
  return api;
})();
