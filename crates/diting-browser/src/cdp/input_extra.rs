//! Enhanced CDP `Input.*` dispatch for transformed/nested iframes, drag events,
//! captured touch routing, hover boundary coordinates, focus without parent
//! scroll, and overflow-container wheel scrolling.

use serde_json::Value;

use super::params::{number, string};
use super::{ack, page_of, page_of_mut, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand, INPUT_HELPERS};

/// Appended after `INPUT_HELPERS` for CDP `Input.*` commands. Upgrades
/// `__diting_hitTarget` and provides affine iframe coordinate transforms,
/// boundary-safe hover transitions, nested iframe focus, inner-scroller wheel
/// scrolling, drag dispatch, and captured touch dispatch.
pub(super) const CDP_INPUT_HELPERS: &str = r#"(function() {
if (globalThis.__diting_cdpInputV2) return;
globalThis.__diting_cdpInputV2 = true;

function __mapIntoIframe(ifr, parentDoc, vx, vy) {
  var nid = ifr && ifr._nid;
  if (nid !== undefined && nid !== null && typeof _domRaw === 'function') {
    var parentArg = '';
    var sx = 0, sy = 0;
    if (parentDoc && parentDoc._iframeEl && typeof _ditingIframeViewport === 'function') {
      var ivp = _ditingIframeViewport(ifr);
      if (ivp && ivp.arg) parentArg = ivp.arg;
      var de = parentDoc.documentElement;
      if (de) { sx = de.scrollLeft || 0; sy = de.scrollTop || 0; }
    } else {
      sx = window.scrollX || 0;
      sy = window.scrollY || 0;
    }
    try {
      var raw = _domRaw('iframe_host_geom', String(nid), parentArg);
      var g = typeof raw === 'string' ? JSON.parse(raw) : raw;
      if (g && g.length >= 15) {
        var bx = g[0], by = g[1], cw = g[2], ch = g[3];
        var a = g[4], b = g[5], c = g[6], d = g[7], ex = g[8], ey = g[9];
        var shx = g[10], shy = g[11], blpl = g[12], btpt = g[13], fixed = g[14];
        var px = vx + (fixed ? 0 : sx) - shx;
        var py = vy + (fixed ? 0 : sy) - shy;
        var det = a * d - b * c;
        if (Math.abs(det) > 1e-9) {
          var lx = (d * (px - ex) - c * (py - ey)) / det;
          var ly = (a * (py - ey) - b * (px - ex)) / det;
          var cx = lx - bx - blpl;
          var cy = ly - by - btpt;
          if (Math.abs(cx - Math.round(cx)) < 1e-3) cx = Math.round(cx);
          if (Math.abs(cy - Math.round(cy)) < 1e-3) cy = Math.round(cy);
          return { x: cx, y: cy, cw: cw, ch: ch };
        }
      }
    } catch (_) {}
  }
  var r = ifr && ifr.getBoundingClientRect ? ifr.getBoundingClientRect() : null;
  if (!r) return null;
  return { x: vx - r.left, y: vy - r.top, cw: r.width, ch: r.height };
}

function __ancestorIframes(el) {
  var frames = [];
  var cur = el;
  for (var guard = 0; cur && guard < 128; guard++) {
    if (cur._isIframeDocRoot) {
      var doc = cur._ownerDoc || null;
      var ifr = doc && doc._iframeEl;
      if (!ifr) break;
      frames.push(ifr);
      cur = ifr;
      continue;
    }
    if (!cur.parentNode && cur.ownerDocument && cur.ownerDocument._iframeEl) {
      var ifr2 = cur.ownerDocument._iframeEl;
      frames.push(ifr2);
      cur = ifr2;
      continue;
    }
    cur = cur.parentNode;
  }
  frames.reverse();
  return frames;
}

function __mapToElFrame(el, rx, ry) {
  var frames = __ancestorIframes(el);
  var cx = rx, cy = ry, doc = document;
  for (var i = 0; i < frames.length; i++) {
    var m = __mapIntoIframe(frames[i], doc, cx, cy);
    if (!m) break;
    cx = m.x;
    cy = m.y;
    doc = frames[i]._iframeDoc || doc;
  }
  return [cx, cy];
}

globalThis.__diting_mapToElFrame = __mapToElFrame;

globalThis.__diting_hitTarget = function(x, y) {
  if (!isFinite(x) || !isFinite(y)) return null;
  globalThis.__diting_lastRootXY = [x, y];
  var doc = document, cx = x, cy = y, el = null;
  for (var depth = 0; depth < 8; depth++) {
    el = (doc && doc.elementFromPoint) ? doc.elementFromPoint(cx, cy) : null;
    if (!el || el.localName !== 'iframe') break;
    var idoc = el._iframeDoc || null;
    if (!idoc || typeof idoc.elementFromPoint !== 'function') break;
    var mapped = __mapIntoIframe(el, doc, cx, cy);
    if (!mapped) break;
    if (mapped.x < 0 || mapped.y < 0 || mapped.x >= mapped.cw || mapped.y >= mapped.ch) break;
    cx = mapped.x;
    cy = mapped.y;
    doc = idoc;
  }
  if (!el) return null;
  return { el: el, x: cx, y: cy };
};

function __htChain(el) {
  var chain = [], n = el;
  while (n) {
    chain.push(n);
    if (n._isIframeDocRoot) break;
    n = n.parentNode;
  }
  if (!n && el.nodeType !== 9) {
    var doc = el.ownerDocument;
    if (doc && chain[chain.length - 1] !== doc) chain.push(doc);
  }
  return chain;
}

function __htSplit(a, b) {
  var shared = 0;
  while (shared < a.length && shared < b.length &&
         a[a.length - 1 - shared] === b[b.length - 1 - shared]) shared++;
  return [a.slice(0, a.length - shared), b.slice(0, b.length - shared)];
}

function __htFireOverOut(kind, el, rt, x, y, win) {
  var ev = globalThis.__diting_markTrusted(kind.indexOf('pointer') === 0
    ? new PointerEvent(kind, {bubbles:true, cancelable:true, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, pointerId:1, pointerType:'mouse', isPrimary:true, pressure:0, width:1, height:1, relatedTarget:rt})
    : new MouseEvent(kind, {bubbles:true, cancelable:true, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, detail:0, relatedTarget:rt}));
  el.dispatchEvent(ev);
}

function __htFireEnterLeave(kind, chain, rt, x, y, enter) {
  var order = enter ? chain.slice().reverse() : chain;
  for (var i = 0; i < order.length; i++) {
    var el = order[i];
    var scope = globalThis.__diting_frameScopeOf(el);
    globalThis.__diting_inFrameScope(scope, function(win) {
      var ev = globalThis.__diting_markTrusted(kind.indexOf('pointer') === 0
        ? new PointerEvent(kind, {bubbles:false, cancelable:false, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, pointerId:1, pointerType:'mouse', isPrimary:true, pressure:0, width:1, height:1, relatedTarget:rt})
        : new MouseEvent(kind, {bubbles:false, cancelable:false, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, detail:0, relatedTarget:rt}));
      el.dispatchEvent(ev);
    });
  }
}

globalThis.__diting_hoverMove = function(nextEl, x, y) {
  var rxy = globalThis.__diting_lastRootXY;
  globalThis.__diting_lastRootXY = null;
  var rootX = rxy ? rxy[0] : x;
  var rootY = rxy ? rxy[1] : y;
  var prev = globalThis.__diting_hoverEl;
  if (nextEl === prev) return;
  var fireable = (prev && prev.isConnected !== false) ? prev : null;
  globalThis.__diting_hoverEl = nextEl;
  if (globalThis.__diting_setHoverTree) globalThis.__diting_setHoverTree(fireable, nextEl);
  var aChain = fireable ? __htChain(fireable) : [];
  var bChain = nextEl ? __htChain(nextEl) : [];
  if (!aChain.length && !bChain.length) return;
  var parts = __htSplit(aChain, bChain);
  var leave = parts[0], enter = parts[1];
  var sameDoc = aChain.length > 0 && bChain.length > 0 &&
    aChain[aChain.length - 1] === bChain[bChain.length - 1];
  var rtLeave = (nextEl && sameDoc) ? nextEl : null;
  var rtEnter = (fireable && sameDoc) ? fireable : null;
  var ac = fireable ? __mapToElFrame(fireable, rootX, rootY) : [rootX, rootY];
  var bc = nextEl ? __mapToElFrame(nextEl, rootX, rootY) : [rootX, rootY];
  for (var fam = 0; fam < 2; fam++) {
    var outKind = fam === 0 ? 'pointerout' : 'mouseout';
    var overKind = fam === 0 ? 'pointerover' : 'mouseover';
    var leaveKind = fam === 0 ? 'pointerleave' : 'mouseleave';
    var enterKind = fam === 0 ? 'pointerenter' : 'mouseenter';
    if (fireable) {
      globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(fireable), function(win) {
        __htFireOverOut(outKind, fireable, rtLeave, ac[0], ac[1], win);
      });
      __htFireEnterLeave(leaveKind, leave, rtLeave, ac[0], ac[1], false);
    }
    if (nextEl) {
      globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(nextEl), function(win) {
        __htFireOverOut(overKind, nextEl, rtEnter, bc[0], bc[1], win);
      });
      __htFireEnterLeave(enterKind, enter, rtEnter, bc[0], bc[1], true);
    }
  }
};

function __isFocusable(el) {
  if (!el || el.nodeType !== 1 || el.disabled) return false;
  var ln = el.localName;
  if (ln === 'button' || ln === 'input' || ln === 'textarea' || ln === 'select' || ln === 'a' || ln === 'area') return true;
  if (el.hasAttribute && el.hasAttribute('tabindex')) return true;
  if (el.isContentEditable) return true;
  return false;
}

var __origFocusTextEntry = globalThis.__diting_focusTextEntry;
globalThis.__diting_focusTextEntry = function(target) {
  var frames = __ancestorIframes(target);
  if (!frames.length) {
    if (__origFocusTextEntry) __origFocusTextEntry(target);
    return;
  }
  var fEl = target;
  while (fEl && !fEl._isIframeDocRoot && !__isFocusable(fEl)) {
    fEl = fEl.parentNode;
  }
  if (!fEl || fEl._isIframeDocRoot) fEl = null;
  globalThis.__diting_focused = frames[0];
  for (var i = 0; i < frames.length; i++) {
    var doc = frames[i]._iframeDoc;
    if (doc) {
      var next = (i + 1 < frames.length) ? frames[i + 1] : fEl;
      doc._activeEl = next;
    }
  }
  if (fEl) {
    globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(fEl), function(win) {
      try { fEl.dispatchEvent(globalThis.__diting_markTrusted(new FocusEvent('focus', { bubbles: false, view: win }))); } catch (_) {
        try { fEl.dispatchEvent(new Event('focus', { bubbles: false })); } catch (_e) {}
      }
      try { fEl.dispatchEvent(globalThis.__diting_markTrusted(new FocusEvent('focusin', { bubbles: true, view: win }))); } catch (_) {}
    });
    if (fEl.localName === 'input' || fEl.localName === 'textarea') {
      var v = fEl.value;
      if (typeof v === 'string' && typeof fEl.setSelectionRange === 'function') {
        try { fEl.setSelectionRange(v.length, v.length); } catch (_) {}
      }
    }
  }
};

function __isScrollableEl(cur, inIframe) {
  if (!cur || cur.nodeType !== 1) return false;
  if (cur.localName === 'html' || cur.localName === 'body') return false;
  var nid = cur._nid;
  if (nid !== undefined && nid !== null && typeof _domRaw === 'function') {
    var a2 = '';
    if (inIframe && typeof _ditingIframeViewport === 'function') {
      var ivp = _ditingIframeViewport(cur);
      if (ivp && ivp.arg) a2 = ivp.arg;
    }
    if (_domRaw('is_scroll_container', String(nid), a2) === '1') return true;
  }
  var ov = (cur.style && (cur.style.overflow || cur.style.overflowY || cur.style.overflowX)) || '';
  if (ov === 'auto' || ov === 'scroll') return true;
  if (!inIframe && typeof getComputedStyle === 'function') {
    var cs = getComputedStyle(cur);
    if (cs && (cs.overflowY === 'auto' || cs.overflowY === 'scroll' || cs.overflowX === 'auto' || cs.overflowX === 'scroll')) return true;
  }
  return false;
}

globalThis.__diting_cdpWheel = function(x, y, dx, dy) {
  var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget(x, y) : null;
  var target = (hit && hit.el) || document.body || document.documentElement;
  if (!target) return;
  var ex = hit ? hit.x : x, ey = hit ? hit.y : y;
  var scope = globalThis.__diting_frameScopeOf ? globalThis.__diting_frameScopeOf(target) : null;
  var inIframe = !!scope;
  var scroller = null;
  var cur = target;
  while (cur && cur.nodeType === 1 && !cur._isIframeDocRoot) {
    if (__isScrollableEl(cur, inIframe)) {
      var mx = Math.max(0, (cur.scrollWidth || 0) - (cur.clientWidth || 0));
      var my = Math.max(0, (cur.scrollHeight || 0) - (cur.clientHeight || 0));
      if ((dx !== 0 && mx > 0) || (dy !== 0 && my > 0)) {
        scroller = cur;
        break;
      }
    }
    cur = cur.parentNode;
  }
  var prevSX = scroller ? (scroller.scrollLeft || 0) : 0;
  var prevSY = scroller ? (scroller.scrollTop || 0) : 0;
  var prevWX = window.scrollX || 0, prevWY = window.scrollY || 0;
  var prevented = false;
  globalThis.__diting_inFrameScope(scope, function(win) {
    var ev = globalThis.__diting_markTrusted(new WheelEvent('wheel', {
      bubbles: true, cancelable: true, view: win,
      clientX: ex, clientY: ey, deltaX: dx, deltaY: dy
    }));
    if (!target.dispatchEvent(ev)) prevented = true;
  });
  if (prevented) return;
  if (scroller) {
    if ((scroller.scrollLeft || 0) === prevSX && (scroller.scrollTop || 0) === prevSY) {
      var maxX = Math.max(0, (scroller.scrollWidth || 0) - (scroller.clientWidth || 0));
      var maxY = Math.max(0, (scroller.scrollHeight || 0) - (scroller.clientHeight || 0));
      if (dx !== 0 && maxX > 0) scroller.scrollLeft = Math.max(0, Math.min(maxX, prevSX + dx));
      if (dy !== 0 && maxY > 0) scroller.scrollTop = Math.max(0, Math.min(maxY, prevSY + dy));
    }
    return;
  }
  if (!inIframe && (window.scrollX || 0) === prevWX && (window.scrollY || 0) === prevWY) {
    var rootEl = document.documentElement;
    var rootCs = rootEl ? getComputedStyle(rootEl) : null;
    var bodyEl = document.body;
    var bodyCs = bodyEl ? getComputedStyle(bodyEl) : null;
    var useBody = rootCs && rootCs.overflowX === 'visible' && rootCs.overflowY === 'visible'
      && bodyCs && bodyCs.display !== 'none' && bodyCs.display !== 'contents';
    var vpOx = useBody ? bodyCs.overflowX : (rootCs ? rootCs.overflowX : 'visible');
    var vpOy = useBody ? bodyCs.overflowY : (rootCs ? rootCs.overflowY : 'visible');
    var canX = vpOx !== 'hidden' && vpOx !== 'clip';
    var canY = vpOy !== 'hidden' && vpOy !== 'clip';
    if ((canX && dx !== 0) || (canY && dy !== 0)) {
      window.scrollBy(canX ? dx : 0, canY ? dy : 0);
    }
  }
};

globalThis.__diting_cdpDrag = function(domType, x, y, items) {
  var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget(x, y) : null;
  var target = (hit && hit.el) || document.body || document.documentElement;
  if (!target) return;
  var ex = hit ? hit.x : x, ey = hit ? hit.y : y;
  var map = Object.create(null);
  var types = [];
  for (var i = 0; items && i < items.length; i++) {
    var it = items[i];
    if (it && it.mimeType) {
      map[it.mimeType] = String(it.data || '');
      types.push(it.mimeType);
    }
  }
  var dt = {
    dropEffect: 'none',
    effectAllowed: 'all',
    types: types,
    files: [],
    items: items || [],
    getData: function(t) { return map[t] || ''; },
    setData: function(t, v) { map[t] = String(v); },
    clearData: function() {}
  };
  var scope = globalThis.__diting_frameScopeOf ? globalThis.__diting_frameScopeOf(target) : null;
  globalThis.__diting_inFrameScope(scope, function(win) {
    var ev;
    try {
      ev = new DragEvent(domType, { bubbles: true, cancelable: true, view: win, clientX: ex, clientY: ey });
    } catch (_) {
      ev = new Event(domType, { bubbles: true, cancelable: true });
      try {
        Object.defineProperty(ev, 'clientX', { value: ex });
        Object.defineProperty(ev, 'clientY', { value: ey });
      } catch (_e) {}
    }
    try { Object.defineProperty(ev, 'dataTransfer', { value: dt, configurable: true }); } catch (_) {}
    target.dispatchEvent(globalThis.__diting_markTrusted(ev));
  });
};

globalThis.__diting_cdpTouch = function(kind, pts) {
  var S = globalThis.__diting_cdpTouchState || (globalThis.__diting_cdpTouchState = { active: Object.create(null) });
  var activeIds = function() { return Object.keys(S.active).map(Number).sort(function(a, b) { return a - b; }); };
  var isEnd = (kind === 'touchEnd' || kind === 'touchCancel');
  var changed = [];
  var remaining = [];

  if (kind === 'touchStart') {
    for (var i = 0; i < pts.length; i++) {
      var p = pts[i];
      var id = (p.id !== undefined && p.id !== null) ? Number(p.id) : i;
      var st = S.active[id];
      if (!st) {
        var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget(p.x, p.y) : null;
        var tgt = (hit && hit.el) || document.body || document.documentElement;
        var xy = tgt ? __mapToElFrame(tgt, p.x, p.y) : [p.x, p.y];
        st = { id: id, target: tgt, rootX: p.x, rootY: p.y, cx: xy[0], cy: xy[1], rx: p.rx || 1, ry: p.ry || 1, rot: p.rot || 0, f: p.f || 0 };
        S.active[id] = st;
        changed.push(st);
      } else {
        st.rootX = p.x; st.rootY = p.y;
        var xy2 = st.target ? __mapToElFrame(st.target, p.x, p.y) : [p.x, p.y];
        st.cx = xy2[0]; st.cy = xy2[1];
        remaining.push(st);
      }
    }
    if (!changed.length && pts.length) {
      var p0 = pts[0];
      var id0 = (p0.id !== undefined && p0.id !== null) ? Number(p0.id) : 0;
      if (S.active[id0]) changed.push(S.active[id0]);
    }
  } else if (kind === 'touchMove') {
    var movedIds = Object.create(null);
    for (var j = 0; j < pts.length; j++) {
      var pm = pts[j];
      var mid = (pm.id !== undefined && pm.id !== null) ? Number(pm.id) : j;
      var sm = S.active[mid];
      if (!sm) {
        var firstKey = activeIds()[0];
        if (firstKey !== undefined) { sm = S.active[firstKey]; mid = firstKey; }
      }
      if (!sm) {
        var hm = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget(pm.x, pm.y) : null;
        var tm = (hm && hm.el) || document.body || document.documentElement;
        sm = { id: mid, target: tm, rootX: pm.x, rootY: pm.y, cx: pm.x, cy: pm.y, rx: pm.rx || 1, ry: pm.ry || 1, rot: pm.rot || 0, f: pm.f || 0 };
        S.active[mid] = sm;
      }
      sm.rootX = pm.x; sm.rootY = pm.y;
      var mxy = sm.target ? __mapToElFrame(sm.target, pm.x, pm.y) : [pm.x, pm.y];
      sm.cx = mxy[0]; sm.cy = mxy[1];
      movedIds[mid] = true;
      changed.push(sm);
    }
    var curIds = activeIds();
    for (var k = 0; k < curIds.length; k++) {
      if (!movedIds[curIds[k]]) remaining.push(S.active[curIds[k]]);
    }
  } else if (isEnd) {
    var allCur = activeIds();
    if (!pts.length) {
      for (var a = 0; a < allCur.length; a++) {
        var se = S.active[allCur[a]];
        var exy = se.target ? __mapToElFrame(se.target, se.rootX, se.rootY) : [se.rootX, se.rootY];
        se.cx = exy[0]; se.cy = exy[1];
        changed.push(se);
        delete S.active[allCur[a]];
      }
    } else {
      var listed = Object.create(null);
      for (var b = 0; b < pts.length; b++) {
        var pe = pts[b];
        var eid = (pe.id !== undefined && pe.id !== null) ? Number(pe.id) : b;
        listed[eid] = pe;
      }
      var omitted = [];
      for (var c = 0; c < allCur.length; c++) {
        if (!listed[allCur[c]]) omitted.push(allCur[c]);
      }
      var toLift = omitted.length ? omitted : allCur.filter(function(id) { return !!listed[id]; });
      var liftSet = Object.create(null);
      for (var l = 0; l < toLift.length; l++) liftSet[toLift[l]] = true;
      for (var d = 0; d < allCur.length; d++) {
        var cid = allCur[d];
        var sc = S.active[cid];
        if (listed[cid]) {
          sc.rootX = listed[cid].x;
          sc.rootY = listed[cid].y;
        }
        var cxy = sc.target ? __mapToElFrame(sc.target, sc.rootX, sc.rootY) : [sc.rootX, sc.rootY];
        sc.cx = cxy[0]; sc.cy = cxy[1];
        if (liftSet[cid]) {
          changed.push(sc);
          delete S.active[cid];
        } else {
          remaining.push(sc);
        }
      }
    }
  }

  if (!changed.length) return;
  var target = changed[0].target || document.body || document.documentElement;
  if (!target) return;
  var tName = kind === 'touchStart' ? 'touchstart' : kind === 'touchMove' ? 'touchmove' : kind === 'touchEnd' ? 'touchend' : 'touchcancel';
  var ptrName = kind === 'touchStart' ? 'pointerdown' : kind === 'touchMove' ? 'pointermove' : kind === 'touchEnd' ? 'pointerup' : 'pointercancel';
  var allList = isEnd ? remaining : remaining.concat(changed);
  var scope = globalThis.__diting_frameScopeOf ? globalThis.__diting_frameScopeOf(target) : null;
  globalThis.__diting_inFrameScope(scope, function(win) {
    var mkTouch = function(st) {
      var t = st.target || target;
      try {
        return new Touch({
          identifier: st.id, target: t,
          clientX: st.cx, clientY: st.cy,
          pageX: st.cx, pageY: st.cy,
          screenX: st.rootX, screenY: st.rootY,
          radiusX: st.rx, radiusY: st.ry, rotationAngle: st.rot, force: st.f
        });
      } catch (_) {
        return {
          identifier: st.id, target: t,
          clientX: st.cx, clientY: st.cy,
          pageX: st.cx, pageY: st.cy,
          screenX: st.rootX, screenY: st.rootY
        };
      }
    };
    for (var n = 0; n < changed.length; n++) {
      var sc2 = changed[n];
      try {
        target.dispatchEvent(globalThis.__diting_markTrusted(new PointerEvent(ptrName, {
          bubbles: true, cancelable: true, composed: true, view: win,
          clientX: sc2.cx, clientY: sc2.cy, button: 0, buttons: isEnd ? 0 : 1,
          pointerId: sc2.id, pointerType: 'touch', isPrimary: n === 0,
          pressure: isEnd ? 0 : (sc2.f || 0.5), width: sc2.rx * 2, height: sc2.ry * 2
        })));
      } catch (_) {}
    }
    var touches = allList.map(mkTouch);
    var changedTouches = changed.map(mkTouch);
    var ev;
    try {
      ev = new TouchEvent(tName, {
        bubbles: true, cancelable: true, composed: true, view: win,
        touches: touches, targetTouches: touches, changedTouches: changedTouches
      });
    } catch (_) {
      ev = new Event(tName, { bubbles: true, cancelable: true });
      try {
        Object.defineProperty(ev, 'touches', { value: touches });
        Object.defineProperty(ev, 'targetTouches', { value: touches });
        Object.defineProperty(ev, 'changedTouches', { value: changedTouches });
      } catch (_e) {}
    }
    target.dispatchEvent(globalThis.__diting_markTrusted(ev));
  });
};
})();
"#;

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "Input.dispatchTouchEvent" | "Input.dispatchDragEvent"
    )
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Input.dispatchTouchEvent" => handle_touch(hub, id, session, params).await,
        "Input.dispatchDragEvent" => handle_drag(hub, id, session, params).await,
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn handle_touch(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let kind = string(params, "type")?;
    if !matches!(
        kind,
        "touchStart" | "touchEnd" | "touchMove" | "touchCancel"
    ) {
        return Err(Failure::Invalid(format!(
            "Invalid touch event type: {kind}"
        )));
    }
    let points = params
        .get("touchPoints")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::Invalid("touchPoints must be an array".to_string()))?;
    let (engine, ignore) = {
        let mut guard = hub.lock().await;
        let page = page_of_mut(&mut guard, session)?;
        match kind {
            "touchStart" => page.touch_active = true,
            "touchEnd" | "touchCancel" => {
                if !page.touch_active {
                    return Err(Failure::Invalid(
                        "Must send a TouchStart first to start a new touch.".to_string(),
                    ));
                }
                if points.is_empty() {
                    page.touch_active = false;
                }
            }
            _ => {}
        }
        (page.engine_session.clone(), page.ignore_input_events)
    };
    if !ignore {
        let mut pts_json = Vec::with_capacity(points.len());
        for (i, p) in points.iter().enumerate() {
            let x = p.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = p.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let pid = p.get("id").and_then(Value::as_i64).unwrap_or(i as i64);
            let rx = p.get("radiusX").and_then(Value::as_f64).unwrap_or(1.0);
            let ry = p.get("radiusY").and_then(Value::as_f64).unwrap_or(1.0);
            let rot = p
                .get("rotationAngle")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let f = p.get("force").and_then(Value::as_f64).unwrap_or(0.0);
            pts_json.push(serde_json::json!({
                "id": pid, "x": x, "y": y, "rx": rx, "ry": ry, "rot": rot, "f": f
            }));
        }
        let pts_lit = serde_json::to_string(&pts_json).unwrap_or_else(|_| "[]".into());
        let kind_lit = serde_json::to_string(kind).unwrap_or_else(|_| "\"touchStart\"".into());
        let script = format!(
            "{INPUT_HELPERS}\n{CDP_INPUT_HELPERS}\nglobalThis.__diting_cdpTouch({kind_lit}, {pts_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: false,
            timeout_ms: None,
            reply,
        })
        .await;
    }
    Ok(ack(id, session))
}

async fn handle_drag(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let kind = string(params, "type")?;
    let dom_type = match kind {
        "dragEnter" => "dragenter",
        "dragOver" => "dragover",
        "drop" => "drop",
        "dragCancel" => "dragleave",
        other => {
            return Err(Failure::Invalid(format!(
                "Invalid drag event type: {other}"
            )))
        }
    };
    let x = number(params, "x")?;
    let y = number(params, "y")?;
    let data = params
        .get("data")
        .filter(|v| v.is_object())
        .ok_or_else(|| Failure::Invalid("data must be an object".to_string()))?;
    let (engine, ignore) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (page.engine_session.clone(), page.ignore_input_events)
    };
    if !ignore {
        let items = data
            .get("items")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let items_lit = serde_json::to_string(&items).unwrap_or_else(|_| "[]".into());
        let script = format!(
            "{INPUT_HELPERS}\n{CDP_INPUT_HELPERS}\nglobalThis.__diting_cdpDrag({dom_type:?}, {x}, {y}, {items_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: false,
            timeout_ms: None,
            reply,
        })
        .await;
    }
    Ok(ack(id, session))
}

pub(super) fn cdp_wheel_script(x: f64, y: f64, dx: f64, dy: f64) -> String {
    format!("globalThis.__diting_cdpWheel({x}, {y}, {dx}, {dy});")
}
