//! CDP-only input synthesis helpers (`Input.dispatchMouseEvent`,
//! `Input.dispatchDragEvent`, `Input.dispatchTouchEvent`).
//!
//! Non-CDP session interactions (`click_xy`, `drag_xy`, `click`, `input`,
//! `set_files`, `state`, `snapshot`) run natively in Rust V8 via `diting_js`
//! and never inject this script (Phase F2).

fn modifier_flags(modifiers: u64) -> (bool, bool, bool, bool) {
    // CDP Input.Modifier: Alt=1, Ctrl=2, Meta=4, Shift=8.
    (
        modifiers & 1 != 0,
        modifiers & 2 != 0,
        modifiers & 4 != 0,
        modifiers & 8 != 0,
    )
}

// Shared mouse-event builders: the CDP bridge and the session commands
// (session_click_xy / session_drag) must synthesize identical event chains,
// so the JS lives here rather than duplicated per layer. `modifiers` is the
// CDP Input.Modifier bitfield (Alt=1, Ctrl=2, Meta=4, Shift=8).

fn js_coord(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "NaN".to_string()
    }
}

pub(in crate::cdp) fn mouse_down_js(
    x: f64,
    y: f64,
    button_code: u8,
    buttons: u64,
    click_count: u64,
    modifiers: u64,
) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            if ({button_code} === 0 && globalThis.__diting_scrollbarMouseDown && globalThis.__diting_scrollbarMouseDown({x},{y})) {{\
                globalThis.__diting_mouse_down = {{scrollbar:true,button:0}};\
                return;\
            }}\
            var hit = (globalThis.__diting_cdp && globalThis.__diting_cdp.hitTarget) ? globalThis.__diting_cdp.hitTarget({x},{y}) : null;\
            var target = (hit && hit.el) || (globalThis.__diting_cdp && globalThis.__diting_cdp.clickTarget) || document.activeElement || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            if (globalThis.__diting_pressActive) globalThis.__diting_pressActive(target);\
            if (globalThis.__diting_cdp) globalThis.__diting_cdp.clickTarget = target;\
            globalThis.__diting_mouse_down = {{target:target,button:{button_code},clickCount:{click_count}}};\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pd = globalThis.__diting_cdp.markTrusted(new PointerEvent('pointerdown', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:{buttons},pointerId:1,pointerType:'mouse',isPrimary:true,pressure:{buttons}!==0?0.5:0,width:1,height:1}}));\
                if (target.dispatchEvent(pd)) {{\
                    var evt = globalThis.__diting_cdp.markTrusted(new MouseEvent('mousedown', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:{buttons},detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    if (target.dispatchEvent(evt)) {{ globalThis.__diting_focusTextEntry(target); if ({button_code} === 0) globalThis.__diting_rangeMouseDown(target, ex, ey); }}\
                }}\
            }});\
        }})()",
        x = x,
        y = y,
        button_code = button_code,
        buttons = buttons,
        click_count = click_count,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

pub(in crate::cdp) fn mouse_move_js(x: f64, y: f64, buttons: u64, modifiers: u64) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            var cap = (globalThis.__diting_cdp && globalThis.__diting_cdp.pointerCaptureFor) ? globalThis.__diting_cdp.pointerCaptureFor(1) : null;\
            var hit = cap ? {{el:cap, x:{x}, y:{y}}} : ((globalThis.__diting_cdp && globalThis.__diting_cdp.hitTarget) ? globalThis.__diting_cdp.hitTarget({x},{y}) : null);\
            var target = (hit && hit.el) || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pm = globalThis.__diting_cdp.markTrusted(new PointerEvent('pointermove', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:0,buttons:{buttons},pointerId:1,pointerType:'mouse',isPrimary:true,pressure:{buttons}!==0?0.5:0,width:1,height:1}}));\
                target.dispatchEvent(pm);\
                var evt = globalThis.__diting_cdp.markTrusted(new MouseEvent('mousemove', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:{buttons},detail:0,altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                target.dispatchEvent(evt);\
            }});\
        }})()",
        x = x,
        y = y,
        buttons = buttons,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

pub(in crate::cdp) fn mouse_up_js(
    x: f64,
    y: f64,
    button_code: u8,
    click_count: u64,
    modifiers: u64,
) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            var cap = (globalThis.__diting_cdp && globalThis.__diting_cdp.pointerCaptureFor) ? globalThis.__diting_cdp.pointerCaptureFor(1) : null;\
            var hit = cap ? {{el:cap, x:{x}, y:{y}}} : ((globalThis.__diting_cdp && globalThis.__diting_cdp.hitTarget) ? globalThis.__diting_cdp.hitTarget({x},{y}) : null);\
            var target = (hit && hit.el) || (globalThis.__diting_cdp && globalThis.__diting_cdp.clickTarget) || document.activeElement || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            var down = globalThis.__diting_mouse_down;\
            globalThis.__diting_mouse_down = null;\
            if (down && down.scrollbar) return;\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            if (globalThis.__diting_pressActive) globalThis.__diting_pressActive(null);\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pu = globalThis.__diting_cdp.markTrusted(new PointerEvent('pointerup', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,pointerId:1,pointerType:'mouse',isPrimary:true,pressure:0,width:1,height:1}}));\
                target.dispatchEvent(pu);\
                var evt = globalThis.__diting_cdp.markTrusted(new MouseEvent('mouseup', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                target.dispatchEvent(evt);\
                var rd = globalThis.__diting_range_down; globalThis.__diting_range_down = null;\
                if (rd && rd.el && String(rd.el.value) !== rd.old) rd.el.dispatchEvent(new Event('change', {{bubbles:true}}));\
                if (!down || down.button !== {button_code}) return;\
                var clickTarget = down.target;\
                while (clickTarget && clickTarget !== target && !(clickTarget.contains && clickTarget.contains(target))) {{\
                    clickTarget = clickTarget.parentElement;\
                }}\
                if (!clickTarget) return;\
                if ({button_code} !== 0) {{\
                    var aux = globalThis.__diting_cdp.markTrusted(new MouseEvent('auxclick', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    clickTarget.dispatchEvent(aux);\
                    return;\
                }}\
                var click = globalThis.__diting_cdp.markTrusted(new MouseEvent('click', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                globalThis.__diting_cdp.dispatchTrustedClick(clickTarget, click, {click_count} >= 3);\
                if ({click_count} === 2) {{\
                    var dbl = globalThis.__diting_cdp.markTrusted(new MouseEvent('dblclick', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:0,detail:2,altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    clickTarget.dispatchEvent(dbl);\
                }}\
            }});\
            if (cap && globalThis.__diting_cdp && globalThis.__diting_cdp.pointerCaptureRelease) globalThis.__diting_cdp.pointerCaptureRelease(1);\
        }})()",
        x = x,
        y = y,
        button_code = button_code,
        click_count = click_count,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

pub(in crate::cdp) const INPUT_HELPERS: &str = r#"(function() {
globalThis.__diting_setFieldValue = globalThis.__diting_setFieldValue || function(el, field, value) {
  try {
    let proto = Object.getPrototypeOf(el);
    let desc;
    while (proto && !((desc = Object.getOwnPropertyDescriptor(proto, field)) && desc.set)) {
      proto = Object.getPrototypeOf(proto);
    }
    if (desc && desc.set) { desc.set.call(el, value); return; }
  } catch (_e) {}
  el[field] = value;
};
// FileList-like object: an array with the DOM's `item(i)` accessor.
function __diting_makeFileList(files) {
  const list = files.slice();
  Object.defineProperty(list, "item", { value: (i) => list[i] || null, enumerable: false });
  return list;
}
// Populate an <input type=file>'s files from the CDP DOM.setFileInputFiles call
// (Puppeteer uploadFile / Playwright setInputFiles, upstream issue #359).
// `specs` is an array of { name, type, b64 } where b64 is the base64-encoded
// file bytes read on the Rust side. Real File objects are created so page code
// can read them via FileReader or upload them via fetch/FormData; then
// input+change fire as a genuine selection would.
globalThis.__diting_setInputFiles = function(el, specs) {
  const files = (specs || []).map((s) => {
    let bytes;
    try {
      const bin = globalThis.atob(s.b64 || "");
      bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    } catch (_e) { bytes = new Uint8Array(0); }
    return new File([bytes], s.name || "", { type: s.type || "" });
  });
  el._files = __diting_makeFileList(files);
  // Native file selection fires trusted input/change (#60).
  try { el.dispatchEvent(globalThis.__diting_cdp.markTrusted(new Event("input", { bubbles: true }))); } catch (_e) {}
  try { el.dispatchEvent(globalThis.__diting_cdp.markTrusted(new Event("change", { bubbles: true }))); } catch (_e) {}
};
// Chrome's mousedown default action for text-entry controls: focus and
// place the caret. A real click hit-tests the text and puts the caret at
// the click point; the engine has no glyph hit-testing, so the caret
// lands at the end of the value — exactly where a click past the last
// glyph would put it, and where typing then appends. Scoped to
// text-entry controls on purpose: the engine historically focused
// nothing on mousedown, and widening this to buttons/links would light
// :focus styles on every navigation click with no focus-ring heuristic
// to gate them.
globalThis.__diting_focusTextEntry = globalThis.__diting_focusTextEntry || function(t) {
  try {
    if (!t || !t.localName) return;
    if (t.localName !== "input" && t.localName !== "textarea") return;
    if (t.localName === "input") {
      const ty = String(t.getAttribute("type") || "text").toLowerCase();
      if (["button","submit","reset","image","checkbox","radio","file","hidden","range","color"].indexOf(ty) >= 0) return;
    }
    if (typeof t.focus === "function") t.focus();
    const v = t.value;
    if (typeof v === "string" && typeof t.setSelectionRange === "function") {
      t.setSelectionRange(v.length, v.length);
    }
  } catch (_e) {}
};
// Chrome's mousedown default action for a range input (blitz#456): the
// thumb snaps to the click position — mapped over the same thumb-inset
// track span the paint uses, stepped per the step attribute, committed
// through the value setter (React tracker + live mirror) — and `input`
// fires. The recorded pre-click value gates `change` on release: a
// gesture that never moved the value commits nothing. `el.click()` never
// reaches this (no coordinates → no snap), which is Chrome-faithful.
globalThis.__diting_rangeMouseDown = globalThis.__diting_rangeMouseDown || function(t, x, y) {
  try {
    if (!t || t.localName !== "input" || t.disabled) return;
    if (String(t.getAttribute("type") || "").toLowerCase() !== "range") return;
    const r = (t.getBoundingClientRect && t.getBoundingClientRect()) || null;
    if (!r || r.width <= 0) return;
    let min = parseFloat(t.min); if (isNaN(min)) min = 0;
    let max = parseFloat(t.max); if (isNaN(max) || max < min) max = min;
    let step = parseFloat(t.step); if (isNaN(step) || step <= 0) step = 1;
    const thumb = 7;
    const span = Math.max(r.width - thumb * 2, 1);
    const frac = Math.max(0, Math.min(1, (x - r.left - thumb) / span));
    const raw = min + frac * (max - min);
    let v = min + Math.round((raw - min) / step) * step;
    v = Math.max(min, Math.min(max, v));
    const old = String(t.value ?? "");
    globalThis.__diting_setFieldValue(t, "value", String(v));
    t.dispatchEvent(globalThis.__diting_cdp.markTrusted(new Event("input", { bubbles: true })));
    globalThis.__diting_range_down = { el: t, old: old };
  } catch (_e) {}
};
// Chrome's Enter default action on a non-textarea control (#194): an
// activation-behavior element (button/link/checkbox…) gets its click — a
// focused type=button must not submit; any other input inside a form runs
// the form's implicit submission, requestSubmit first (validation + the
// cancelable submit event a page listener can veto) with submit() as the
// fallback. Callers gate on the keydown/keypress pair not being
// preventDefault'ed, like Chrome — a chat input that swallows Enter to
// send via XHR stays unsubmitted. The CDP Input.dispatchKeyEvent path
// (cdp/domains/input.rs) carries an inline twin of this logic.
globalThis.__diting_enterDefault = globalThis.__diting_enterDefault || function(t) {
  try {
    if (!t || !t.localName || t.localName === 'textarea') return;
    var ln = t.localName;
    var ty = (ln === 'input') ? String(t.type || 'text').toLowerCase() : '';
    var activatable = ln === 'button' || ln === 'a' || ln === 'area'
      || (ln === 'input' && ['button','submit','reset','image','checkbox','radio','file'].indexOf(ty) >= 0);
    if (activatable) { t.click(); return; }
    var form = t.form || (t.closest && t.closest('form'));
    if (form) { if (typeof form.requestSubmit === 'function') { form.requestSubmit(); } else { form.submit(); } }
  } catch (_e) {}
};
// Real input hit-testing descends into child frames; elementFromPoint stops
// at the iframe element (its spec contract). Returns {el, x, y} with the
// coordinates translated into the deepest frame's own viewport (iframe-doc
// gBCR is iframe-local, no stitching — obscura #976 sub-run semantics).
if (globalThis.__diting_cdp && !globalThis.__diting_cdp.hitTarget) globalThis.__diting_cdp.hitTarget = function(x, y) {
  // Non-finite coordinates (a CDP event missing x/y) are no hit: the public
  // elementFromPoint throws on them like Chrome, the input chain must not.
  if (!isFinite(x) || !isFinite(y)) return null;
  var doc = document, ox = 0, oy = 0, el = null;
  for (var depth = 0; depth < 8; depth++) {
    var lx = x - ox, ly = y - oy;
    var cands = (typeof globalThis.__ditingHitCandidates === "function" && doc)
      ? globalThis.__ditingHitCandidates.call(doc, lx, ly) : null;
    el = (cands && cands.length)
      ? cands[0]
      : ((doc && doc.elementFromPoint) ? doc.elementFromPoint(lx, ly) : null);
    if (!el || el.localName !== "iframe") break;
    var __ih0 = (globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles) ? globalThis.__diting_cdp.iframeHandles(el) : null;
    var idoc = (__ih0 && __ih0.doc) || null;
    if (!idoc || typeof idoc.elementFromPoint !== "function") break;
    var r = el.getBoundingClientRect();
    ox += r.left; oy += r.top;
    doc = idoc;
  }
  if (!el) return null;
  return { el: el, x: x - ox, y: y - oy };
};
// The frame scope an element lives in: [iframeDoc, iframeWin] or null for
// main-document elements. Input events dispatched on a frame element must
// run with the frame's window/document globals — an inline handler doing
// `window.__clicked = true` writes the FRAME's window, which is exactly
// what a frame-scoped Runtime.evaluate reads back (webtop/cua-bench gym).
globalThis.__diting_frameScopeOf = globalThis.__diting_frameScopeOf || function(el) {
  var __ih = function(o) { return (o && globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles) ? globalThis.__diting_cdp.iframeHandles(o) : null; };
  for (var n = el; n; n = n.parentNode) {
    if (n._isIframeDocRoot) {
      var doc = n._ownerDoc || null;
      var dh = __ih(doc);
      var ifr = dh && dh.el;
      var win = (dh && dh.win) || (ifr && ifr.contentWindow);
      return (doc && win) ? [doc, win] : null;
    }
  }
  var od = el && el.ownerDocument;
  if (od && od !== document) {
    var oh = __ih(od);
    var ifr2 = oh && oh.el;
    var w = od.defaultView || (oh && oh.win) || (ifr2 && ifr2.contentWindow);
    if (w) return [od, w];
  }
  return null;
};
globalThis.__diting_inFrameScope = globalThis.__diting_inFrameScope || function(scope, fn) {
  if (!scope) return fn(globalThis);
  var sl = globalThis.__ditingWinSlot;
  var savedSlot = sl ? [sl.document, sl.window, sl.self, sl.frames] : null;
  var saved = [globalThis.document, globalThis.window, globalThis.self, globalThis.frames];
  try {
    if (sl) {
      sl.document = scope[0];
      sl.window = scope[1];
      sl.self = scope[1];
      sl.frames = scope[1];
    }
    globalThis.document = scope[0];
    globalThis.window = scope[1];
    globalThis.self = scope[1];
    globalThis.frames = scope[1];
    return fn(scope[1]);
  } finally {
    if (sl && savedSlot) {
      sl.document = savedSlot[0];
      sl.window = savedSlot[1];
      sl.self = savedSlot[2];
      sl.frames = savedSlot[3];
    }
    globalThis.document = saved[0];
    globalThis.window = saved[1];
    globalThis.self = saved[2];
    globalThis.frames = saved[3];
  }
};
// Hover transitions (#152). The marker is the deepest-frame hit element of
// the last move/press; a hit-target change mirrors the new element into the
// tree FIRST (Chrome's computed styles already answer :hover inside
// mouseover handlers, and the tree side early-returns on an unchanged
// target so per-pixel moves within one element are free), then fires
// Chrome's exact transition sequence:
//   pointerout(prev, rt=next) → pointerleave x leaving-chain (innermost
//   first, non-bubbling) → pointerover(next, rt=prev) → pointerenter x
//   entering-chain (outermost first) → the same four for the mouse family
//   → the move pair itself lands on the new target. Enter/leave walk only
//   the non-common part of the two chains, and the chain includes the
//   Document (cold entry fires pointerenter on it). Pinned against
//   headless Chrome 152 via CDP mouseMoved probes.
globalThis.__diting_hoverEl = globalThis.__diting_hoverEl === undefined ? null : globalThis.__diting_hoverEl;
globalThis.__diting_activeEl = globalThis.__diting_activeEl === undefined ? null : globalThis.__diting_activeEl;
// Chain of `el` plus ancestors, innermost first, stopping at the document
// (nodeType 9) or a frame doc root — hover is per-document in Chrome, and
// frame trees never parent-link back to the iframe element. The bootstrap
// keeps documentElement.parentNode null, so the main-document walk falls
// out past html without the Document — reattach it from ownerDocument:
// Chrome's chain includes the Document itself (cold entry fires enter on
// it; the split's shared tail absorbs it on cousin moves).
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
// Both chains innermost→outermost; returns [leave, enter] with the shared
// outer tail dropped from both.
function __htSplit(a, b) {
  var shared = 0;
  while (shared < a.length && shared < b.length &&
         a[a.length - 1 - shared] === b[b.length - 1 - shared]) shared++;
  return [a.slice(0, a.length - shared), b.slice(0, b.length - shared)];
}
// Viewport coords translated into el's own document (walk out through
// frame doc roots, subtracting each iframe's origin).
function __htLocalXY(el, x, y) {
  var ox = 0, oy = 0, n = el;
  while (n) {
    if (n._isIframeDocRoot) {
      var doc = n._ownerDoc || null;
      var __dh = (doc && globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles) ? globalThis.__diting_cdp.iframeHandles(doc) : null;
      var ifr = __dh && __dh.el;
      if (ifr && ifr.getBoundingClientRect) {
        var r = ifr.getBoundingClientRect();
        ox += r.left; oy += r.top;
      }
    }
    n = n.parentNode;
  }
  return [x - ox, y - oy];
}
// out/over (bubbling, cancelable) and enter/leave chains (non-bubbling;
// leave fires innermost-first going up, enter outermost-first coming down).
function __htFireOverOut(kind, el, rt, x, y, win) {
  var ev = globalThis.__diting_cdp.markTrusted(kind.indexOf('pointer') === 0
    ? new PointerEvent(kind, {bubbles:true, cancelable:true, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, pointerId:1, pointerType:'mouse', isPrimary:true, pressure:0, width:1, height:1, relatedTarget:rt})
    : new MouseEvent(kind, {bubbles:true, cancelable:true, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, detail:0, relatedTarget:rt}));
  el.dispatchEvent(ev);
}
function __htFireEnterLeave(kind, chain, rt, x, y, enter) {
  var order = enter ? chain.slice().reverse() : chain;
  for (var i = 0; i < order.length; i++) {
    var el = order[i];
    var scope = globalThis.__diting_frameScopeOf(el);
    globalThis.__diting_inFrameScope(scope, function (win) {
      var ev = globalThis.__diting_cdp.markTrusted(kind.indexOf('pointer') === 0
        ? new PointerEvent(kind, {bubbles:false, cancelable:false, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, pointerId:1, pointerType:'mouse', isPrimary:true, pressure:0, width:1, height:1, relatedTarget:rt})
        : new MouseEvent(kind, {bubbles:false, cancelable:false, composed:true, view:win, clientX:x, clientY:y, button:0, buttons:0, detail:0, relatedTarget:rt}));
      el.dispatchEvent(ev);
    });
  }
}
globalThis.__diting_hoverMove = globalThis.__diting_hoverMove || function(nextEl, x, y) {
  var rxy = globalThis.__diting_lastRootXY;
  globalThis.__diting_lastRootXY = null;
  var rootX = rxy ? rxy[0] : x;
  var rootY = rxy ? rxy[1] : y;
  var prev = globalThis.__diting_hoverEl;
  if (nextEl === prev) return;
  // A detached previous target gets no events (Chrome silently clears
  // hover when the hovered element is removed; only the tree mirror
  // clears). Event coords are the current move's, in each side's own
  // document viewport.
  var fireable = (prev && prev.isConnected !== false) ? prev : null;
  globalThis.__diting_hoverEl = nextEl;
  if (globalThis.__diting_cdp && globalThis.__diting_cdp.setHoverTree) globalThis.__diting_cdp.setHoverTree(fireable, nextEl);
  var aChain = fireable ? __htChain(fireable) : [];
  var bChain = nextEl ? __htChain(nextEl) : [];
  if (!aChain.length && !bChain.length) return;
  var parts = __htSplit(aChain, bChain);
  var leave = parts[0], enter = parts[1];
  // relatedTarget stays an element only within one document; crossing a
  // frame boundary hands Chrome a null on both sides.
  var sameDoc = aChain.length > 0 && bChain.length > 0 &&
    aChain[aChain.length - 1] === bChain[bChain.length - 1];
  var rtLeave = (nextEl && sameDoc) ? nextEl : null;
  var rtEnter = (fireable && sameDoc) ? fireable : null;
  var mapXY = globalThis.__diting_mapToElFrame || __htLocalXY;
  var ac = fireable ? mapXY(fireable, rootX, rootY) : [rootX, rootY];
  var bc = nextEl ? mapXY(nextEl, rootX, rootY) : [rootX, rootY];
  // One family at a time: Chrome completes the pointer family (out →
  // leave chain → over → enter chain) before starting the mouse one —
  // pinned order from the CDP probes.
  for (var fam = 0; fam < 2; fam++) {
    var outKind = fam === 0 ? 'pointerout' : 'mouseout';
    var overKind = fam === 0 ? 'pointerover' : 'mouseover';
    var leaveKind = fam === 0 ? 'pointerleave' : 'mouseleave';
    var enterKind = fam === 0 ? 'pointerenter' : 'mouseenter';
    if (fireable) {
      globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(fireable), function (win) {
        __htFireOverOut(outKind, fireable, rtLeave, ac[0], ac[1], win);
      });
      __htFireEnterLeave(leaveKind, leave, rtLeave, ac[0], ac[1], false);
    }
    if (nextEl) {
      globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(nextEl), function (win) {
        __htFireOverOut(overKind, nextEl, rtEnter, bc[0], bc[1], win);
      });
      __htFireEnterLeave(enterKind, enter, rtEnter, bc[0], bc[1], true);
    }
  }
};
// Press/release active bookkeeping (#152): :active matches from before the
// pointerdown dispatch until just before pointerup (Chrome's gCS inside a
// pointerup handler already shows the un-active style).
globalThis.__diting_pressActive = globalThis.__diting_pressActive || function(el) {
  var prev = globalThis.__diting_activeEl;
  globalThis.__diting_activeEl = el || null;
  if (globalThis.__diting_cdp && globalThis.__diting_cdp.setActiveTree) globalThis.__diting_cdp.setActiveTree(prev, el || null);
};
// Touch synthesis (CDP Input.dispatchTouchEvent, #156): Chrome drives the
// pointer family per point (pointerType 'touch', pointerId = the point's
// CDP id, isPrimary on the smallest active id) and then ONE TouchEvent for
// the whole command — touches = every active point (already without the
// released ones on touchEnd), changedTouches = the listed points. A
// single-finger tap that never left the touch slop radius ends with the
// compatibility mouse events + trusted click, so tap handlers and click
// handlers agree. State: __diting_touch.active maps id → {x, y, sx, sy, p};
// multi latches once a gesture ever holds 2+ fingers and kills the tap
// click (a pinch release must not click). All points share the first
// listed point's hit target — per-point targets are future polish.
globalThis.__diting_scrollbarMouseDown = globalThis.__diting_scrollbarMouseDown || function(x, y) {
  try {
    var hitFn = globalThis.__diting_cdp && globalThis.__diting_cdp.scrollbarHit;
    if (!isFinite(x) || !isFinite(y) || typeof hitFn !== "function") return false;
    var doc = document, win = globalThis, lx = x, ly = y, ivpArg = "";
    var applyHit = function(el, isRoot, winRef, h) {
      if (!h || h.length < 2) return false;
      if (h[0] === 0) {
        if (isRoot && winRef && typeof winRef.scrollTo === "function") {
          winRef.scrollTo(h[1], winRef.scrollY || 0);
        } else {
          el.scrollLeft = h[1];
        }
      } else if (h[0] === 1) {
        if (isRoot && winRef && typeof winRef.scrollTo === "function") {
          winRef.scrollTo(winRef.scrollX || 0, h[1]);
        } else {
          el.scrollTop = h[1];
        }
      }
      return true;
    };
    for (var depth = 0; depth < 8; depth++) {
      var de = doc && doc.documentElement;
      if (de) {
        var r0 = hitFn(de, lx, ly, ivpArg);
        if (applyHit(de, true, win, r0)) return true;
      }
      var el = (doc && doc.elementFromPoint) ? doc.elementFromPoint(lx, ly) : null;
      for (var cur = el; cur && cur !== de; cur = cur.parentElement) {
        var r1 = hitFn(cur, lx, ly, ivpArg);
        if (applyHit(cur, false, win, r1)) return true;
      }
      if (!el || el.localName !== "iframe") break;
      var __eh = (globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles) ? globalThis.__diting_cdp.iframeHandles(el) : null;
      var idoc = (__eh && __eh.doc) || null;
      if (!idoc || !idoc.documentElement) break;
      var ivp = (typeof _ditingIframeViewport === "function") ? _ditingIframeViewport(idoc.documentElement) : null;
      var rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
      if (!rect) break;
      var cs = (typeof getComputedStyle === "function") ? getComputedStyle(el) : null;
      var bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0;
      var bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0;
      var pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0;
      var pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0;
      lx -= rect.left + bl + pl;
      ly -= rect.top + bt + pt;
      ivpArg = (ivp && ivp.arg) ? String(ivp.arg) : (Math.round(rect.width) + "x" + Math.round(rect.height));
      win = (__eh && __eh.win) || null;
      doc = idoc;
    }
  } catch (_e) {}
  return false;
};
globalThis.__diting_touchDispatch = globalThis.__diting_touchDispatch || function(kind, pts) {
  if (!pts || !pts.length) return;
  var S = globalThis.__diting_touch || (globalThis.__diting_touch = {active:{}, multi:false});
  var ids = function() { return Object.keys(S.active).map(Number).sort(function(a,b){return a-b;}); };
  // Merge the listed points first — touchEnd lists carry final coordinates.
  for (var i = 0; i < pts.length; i++) {
    var p = pts[i];
    var st = S.active[p.id] || (S.active[p.id] = {sx:p.x, sy:p.y});
    st.x = p.x; st.y = p.y; st.p = p;
  }
  var preIds = ids();
  if (preIds.length > 1) S.multi = true;
  var primaryId = preIds.length ? preIds[0] : null;
  var listed = {};
  for (var j = 0; j < pts.length; j++) listed[pts[j].id] = true;
  var remaining = [], changed = [];
  for (var k = 0; k < preIds.length; k++) {
    (listed[preIds[k]] ? changed : remaining).push(S.active[preIds[k]]);
  }
  var isEnd = kind === 'touchEnd' || kind === 'touchCancel';
  var tapEligible = false;
  if (isEnd) {
    tapEligible = remaining.length === 0 && changed.length === 1 && !S.multi;
    for (var m = 0; m < changed.length; m++) delete S.active[changed[m].p.id];
    if (!ids().length) S.multi = false;
  }
  var p0 = changed.length ? changed[0] : pts[0];
  var hit = (globalThis.__diting_cdp && globalThis.__diting_cdp.hitTarget) ? globalThis.__diting_cdp.hitTarget(p0.x, p0.y) : null;
  var target = (hit && hit.el) || document.body;
  if (!target) return;
  var ptrName = kind === 'touchStart' ? 'pointerdown' : kind === 'touchMove' ? 'pointermove' : kind === 'touchEnd' ? 'pointerup' : 'pointercancel';
  var tName = kind === 'touchStart' ? 'touchstart' : kind === 'touchMove' ? 'touchmove' : kind === 'touchEnd' ? 'touchend' : 'touchcancel';
  if (kind === 'touchStart' && globalThis.__diting_pressActive) globalThis.__diting_pressActive(target);
  globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {
    var mk = function(st) {
      var p = st.p;
      return new Touch({identifier: p.id, target: target, clientX: st.x, clientY: st.y,
        radiusX: p.rx || 1, radiusY: p.ry || 1, rotationAngle: p.rot || 0, force: p.f || 0});
    };
    var all = isEnd ? remaining : remaining.concat(changed);
    // Pointer family first — Chrome fires pointerdown before touchstart.
    for (var n = 0; n < changed.length; n++) {
      var st = changed[n];
      target.dispatchEvent(globalThis.__diting_cdp.markTrusted(new PointerEvent(ptrName, {bubbles:true, cancelable:true, composed:true, view:win,
        clientX:st.x, clientY:st.y, button:0, buttons:isEnd?0:1,
        pointerId:st.p.id, pointerType:'touch', isPrimary:st.p.id === primaryId,
        pressure:isEnd?0:(st.p.f || 0.5), width:(st.p.rx || 1)*2, height:(st.p.ry || 1)*2})));
    }
    target.dispatchEvent(globalThis.__diting_cdp.markTrusted(new TouchEvent(tName, {bubbles:true, cancelable:true, composed:true, view:win,
      touches: all.map(mk), targetTouches: all.map(mk), changedTouches: changed.map(mk)})));
    if (isEnd && globalThis.__diting_pressActive) globalThis.__diting_pressActive(null);
    // Tap: one finger, never left the slop radius (kTouchSlop = 8), none
    // remaining — Chrome's compat mouse events + click.
    if (kind === 'touchEnd' && tapEligible) {
      var g = changed[0];
      var dx = g.x - g.sx, dy = g.y - g.sy;
      if (dx*dx + dy*dy <= 64) {
        globalThis.__diting_focusTextEntry(target);
        target.dispatchEvent(globalThis.__diting_cdp.markTrusted(new MouseEvent('mousedown', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:1, detail:1})));
        target.dispatchEvent(globalThis.__diting_cdp.markTrusted(new MouseEvent('mouseup', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:0, detail:1})));
        var click = globalThis.__diting_cdp.markTrusted(new MouseEvent('click', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:0, detail:1}));
        globalThis.__diting_cdp.dispatchTrustedClick(target, click, false);
      }
    }
  });
};
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round33_mouse_js_never_emits_bare_inf() {
        for js in [
            mouse_down_js(f64::INFINITY, f64::NEG_INFINITY, 0, 1, 1, 0),
            mouse_move_js(f64::NAN, f64::INFINITY, 1, 0),
            mouse_up_js(f64::NEG_INFINITY, 0.0, 0, 1, 0),
        ] {
            assert!(!js.contains("inf"), "must not emit bare Rust inf: {js}");
            assert!(js.contains("NaN"), "non-finite coord maps to NaN: {js}");
        }
    }
}
