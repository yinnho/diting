(function (global) {
  "use strict";
  if (!global.test_driver_internal) {
    global.test_driver_internal = {};
  }
  const internal = global.test_driver_internal;
  internal.in_automation = true;

  // ---------------------------------------------------------------------------
  // Optional CDP bridge (registered by diting-wpt-runner via Runtime.addBinding)
  // ---------------------------------------------------------------------------
  function getBridgeHost() {
    try {
      if (global.top && typeof global.top.__ditingWptBridge === "function") {
        return global.top;
      }
    } catch (_) {}
    if (typeof global.__ditingWptBridge === "function") {
      return global;
    }
    return null;
  }

  function ensureBridgeState(host) {
    if (!host.__ditingWptBridgeState) {
      host.__ditingWptBridgeState = {
        nextId: 1,
        pending: new Map(),
      };
      host.__ditingWptBridgeResolve = function (id, err, value) {
        const entry = host.__ditingWptBridgeState.pending.get(id);
        if (!entry) return;
        host.__ditingWptBridgeState.pending.delete(id);
        if (entry.timer) clearTimeout(entry.timer);
        if (err) {
          entry.reject(new Error(String(err)));
        } else {
          entry.resolve(value);
        }
      };
    }
    return host.__ditingWptBridgeState;
  }

  function callCdpBridge(cmd, payload) {
    const host = getBridgeHost();
    if (!host) {
      return Promise.reject(new Error("no-cdp-bridge"));
    }
    const st = ensureBridgeState(host);
    const id = st.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        st.pending.delete(id);
        reject(new Error("cdp-bridge-timeout"));
      }, 3000);
      st.pending.set(id, { resolve, reject, timer });
      try {
        host.__ditingWptBridge(JSON.stringify(Object.assign({}, payload || {}, { id, cmd })));
      } catch (e) {
        clearTimeout(timer);
        st.pending.delete(id);
        reject(e);
      }
    });
  }

  // ---------------------------------------------------------------------------
  // Context & window/document helpers
  // ---------------------------------------------------------------------------
  function resolveContextWin(context, fallbackEl) {
    if (context) {
      try {
        if (context.document) return context;
      } catch (_) {}
    }
    if (fallbackEl && fallbackEl.ownerDocument && fallbackEl.ownerDocument.defaultView) {
      return fallbackEl.ownerDocument.defaultView;
    }
    return global;
  }

  function winCtor(win, name) {
    try {
      if (win && typeof win[name] === "function") return win[name];
    } catch (_) {}
    return typeof global[name] === "function" ? global[name] : null;
  }

  function nextTick(ms) {
    const delay = typeof ms === "number" && ms > 16 ? Math.min(ms, 500) : 0;
    return new Promise((resolve) => setTimeout(resolve, delay));
  }

  function triggerUserActivation(win) {
    let cur = win || global;
    for (let depth = 0; cur && depth < 16; depth++) {
      try {
        const ua = cur.navigator && cur.navigator.userActivation;
        if (ua) {
          ua._hasBeenActive = true;
          ua._isActive = true;
        }
      } catch (_) {}
      let next = null;
      try {
        if (cur.parent && cur.parent !== cur) next = cur.parent;
      } catch (_) {}
      cur = next;
    }
  }

  function topMostModalDialog(doc) {
    if (!doc) return null;
    try {
      const stack = global.__diting_modalDialogs;
      if (Array.isArray(stack)) {
        for (let i = stack.length - 1; i >= 0; i--) {
          const d = stack[i];
          if (d && d.isConnected && d.ownerDocument === doc && d.hasAttribute && d.hasAttribute("open")) {
            return d;
          }
        }
      }
    } catch (_) {}
    try {
      if (typeof doc.querySelectorAll === "function") {
        const dlgs = doc.querySelectorAll("dialog[open]");
        for (let i = dlgs.length - 1; i >= 0; i--) {
          const d = dlgs[i];
          if (d && ((typeof d.matches === "function" && d.matches(":modal")) || d._dialogModal)) {
            return d;
          }
        }
      }
    } catch (_) {}
    return null;
  }

  function isElementInertForHit(doc, el) {
    if (!el || el.nodeType !== 1) return false;
    try {
      let cur = el;
      while (cur && cur.nodeType === 1) {
        if (cur.hasAttribute && cur.hasAttribute("inert")) return true;
        cur = cur.parentElement || (cur.parentNode && cur.parentNode.host) || null;
      }
    } catch (_) {}
    const topModal = topMostModalDialog(doc);
    if (topModal && el !== topModal) {
      try {
        let cur = el;
        let inside = false;
        while (cur) {
          if (cur === topModal) {
            inside = true;
            break;
          }
          cur = cur.parentNode || cur.host || null;
        }
        if (!inside) return true;
      } catch (_) {}
    }
    return false;
  }

  // ---------------------------------------------------------------------------
  // Cookie helpers (CDP Network.* primary, document.cookie JS fallback)
  // ---------------------------------------------------------------------------
  function expireDocCookies(doc) {
    if (!doc) return;
    let raw = "";
    try {
      raw = String(doc.cookie || "");
    } catch (_) {
      return;
    }
    if (!raw) return;
    let pathname = "/";
    let host = "";
    let secure = false;
    try {
      const loc = doc.location || (doc.defaultView && doc.defaultView.location);
      if (loc) {
        pathname = String(loc.pathname || "/");
        host = String(loc.hostname || "");
        secure =
          loc.protocol === "https:" ||
          host === "localhost" ||
          host.endsWith(".localhost") ||
          host === "127.0.0.1";
      }
    } catch (_) {}
    const paths = new Set(["/"]);
    const segs = pathname.split("/");
    for (let i = 1; i < segs.length; i++) {
      const p = "/" + segs.slice(1, i + 1).join("/");
      paths.add(p);
      if (p.length > 1 && p.endsWith("/")) paths.add(p.slice(0, -1));
    }
    const domains = [""];
    if (host) {
      domains.push("; Domain=" + host);
      const parts = host.split(".");
      if (parts.length > 1) {
        for (let i = 1; i < parts.length; i++) {
          domains.push("; Domain=" + parts.slice(i).join("."));
        }
      }
    }
    const items = raw.split(";");
    for (const item of items) {
      const trimmed = item.trim();
      if (!trimmed) continue;
      const eq = trimmed.indexOf("=");
      const prefix = eq >= 0 ? trimmed.slice(0, eq).trim() + "=" : "=x";
      const prefixes = eq >= 0 ? [prefix, "=x"] : [prefix];
      for (const pf of prefixes) {
        for (const p of paths) {
          for (const d of domains) {
            try {
              doc.cookie =
                pf + "; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=" + p + d;
              if (secure) {
                doc.cookie =
                  pf + "; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=" + p + d + "; Secure";
              }
            } catch (_) {}
          }
        }
      }
    }
  }

  function parseDocCookiesFallback(doc) {
    if (!doc) return [];
    let raw = "";
    try {
      raw = String(doc.cookie || "");
    } catch (_) {
      return [];
    }
    if (!raw) return [];
    let host = "";
    let secure = false;
    try {
      const loc = doc.location || (doc.defaultView && doc.defaultView.location);
      if (loc) {
        host = String(loc.hostname || "");
        secure = loc.protocol === "https:";
      }
    } catch (_) {}
    const out = [];
    for (const item of raw.split(";")) {
      const trimmed = item.trim();
      if (!trimmed) continue;
      const eq = trimmed.indexOf("=");
      const name = eq >= 0 ? trimmed.slice(0, eq).trim() : "";
      const value = eq >= 0 ? trimmed.slice(eq + 1).trim() : trimmed;
      out.push({
        name,
        value,
        path: "/",
        domain: host,
        secure,
        httpOnly: false,
        sameSite: "Lax",
      });
    }
    return out;
  }

  internal.delete_all_cookies = async function (context) {
    try {
      await callCdpBridge("delete_all_cookies", {});
    } catch (_) {}
    const wins = [];
    if (context && context.document) wins.push(context);
    if (global && global.document && wins.indexOf(global) < 0) wins.push(global);
    try {
      const topWin = global.top;
      if (topWin && topWin.document && wins.indexOf(topWin) < 0) wins.push(topWin);
    } catch (_) {}
    for (const w of wins) {
      try {
        expireDocCookies(w.document);
      } catch (_) {}
      try {
        const frames =
          w.document && w.document.querySelectorAll ? w.document.querySelectorAll("iframe") : [];
        for (const f of frames) {
          try {
            if (f.contentDocument) expireDocCookies(f.contentDocument);
          } catch (_) {}
        }
      } catch (_) {}
    }
    return undefined;
  };

  internal.get_all_cookies = async function (context) {
    const win = resolveContextWin(context, null);
    let url = "";
    try {
      url = String((win.location && win.location.href) || "");
    } catch (_) {}
    try {
      const res = await callCdpBridge("get_all_cookies", { url });
      if (Array.isArray(res)) return res;
    } catch (_) {}
    return parseDocCookiesFallback(win.document);
  };

  internal.get_named_cookie = async function (name, context) {
    const win = resolveContextWin(context, null);
    let url = "";
    try {
      url = String((win.location && win.location.href) || "");
    } catch (_) {}
    try {
      const res = await callCdpBridge("get_named_cookie", { name: String(name), url });
      return res || null;
    } catch (_) {}
    const list = parseDocCookiesFallback(win.document);
    return list.find((c) => c.name === String(name)) || null;
  };

  // ---------------------------------------------------------------------------
  // W3C WebDriver Key mapping (https://w3c.github.io/webdriver/#keyboard-actions)
  // ---------------------------------------------------------------------------
  const WEBDRIVER_PUA_KEYS = {
    "\uE000": { key: "Unidentified", code: "", keyCode: 0, location: 0 },
    "\uE001": { key: "Cancel", code: "Cancel", keyCode: 3, location: 0 },
    "\uE002": { key: "Help", code: "Help", keyCode: 6, location: 0 },
    "\uE003": { key: "Backspace", code: "Backspace", keyCode: 8, location: 0 },
    "\uE004": { key: "Tab", code: "Tab", keyCode: 9, location: 0 },
    "\uE005": { key: "Clear", code: "Numpad5", keyCode: 12, location: 0 },
    "\uE006": { key: "Enter", code: "Enter", keyCode: 13, location: 0, printable: "\r" },
    "\uE007": { key: "Enter", code: "NumpadEnter", keyCode: 13, location: 3, printable: "\r" },
    "\uE008": { key: "Shift", code: "ShiftLeft", keyCode: 16, location: 1, modifier: "shiftKey" },
    "\uE009": { key: "Control", code: "ControlLeft", keyCode: 17, location: 1, modifier: "ctrlKey" },
    "\uE00A": { key: "Alt", code: "AltLeft", keyCode: 18, location: 1, modifier: "altKey" },
    "\uE00B": { key: "Pause", code: "Pause", keyCode: 19, location: 0 },
    "\uE00C": { key: "Escape", code: "Escape", keyCode: 27, location: 0 },
    "\uE00D": { key: " ", code: "Space", keyCode: 32, location: 0, printable: " " },
    "\uE00E": { key: "PageUp", code: "PageUp", keyCode: 33, location: 0 },
    "\uE00F": { key: "PageDown", code: "PageDown", keyCode: 34, location: 0 },
    "\uE010": { key: "End", code: "End", keyCode: 35, location: 0 },
    "\uE011": { key: "Home", code: "Home", keyCode: 36, location: 0 },
    "\uE012": { key: "ArrowLeft", code: "ArrowLeft", keyCode: 37, location: 0 },
    "\uE013": { key: "ArrowUp", code: "ArrowUp", keyCode: 38, location: 0 },
    "\uE014": { key: "ArrowRight", code: "ArrowRight", keyCode: 39, location: 0 },
    "\uE015": { key: "ArrowDown", code: "ArrowDown", keyCode: 40, location: 0 },
    "\uE016": { key: "Insert", code: "Insert", keyCode: 45, location: 0 },
    "\uE017": { key: "Delete", code: "Delete", keyCode: 46, location: 0 },
    "\uE018": { key: ";", code: "Semicolon", keyCode: 186, location: 0, printable: ";" },
    "\uE019": { key: "=", code: "Equal", keyCode: 187, location: 0, printable: "=" },
    "\uE01A": { key: "0", code: "Numpad0", keyCode: 96, location: 3, printable: "0" },
    "\uE01B": { key: "1", code: "Numpad1", keyCode: 97, location: 3, printable: "1" },
    "\uE01C": { key: "2", code: "Numpad2", keyCode: 98, location: 3, printable: "2" },
    "\uE01D": { key: "3", code: "Numpad3", keyCode: 99, location: 3, printable: "3" },
    "\uE01E": { key: "4", code: "Numpad4", keyCode: 100, location: 3, printable: "4" },
    "\uE01F": { key: "5", code: "Numpad5", keyCode: 101, location: 3, printable: "5" },
    "\uE020": { key: "6", code: "Numpad6", keyCode: 102, location: 3, printable: "6" },
    "\uE021": { key: "7", code: "Numpad7", keyCode: 103, location: 3, printable: "7" },
    "\uE022": { key: "8", code: "Numpad8", keyCode: 104, location: 3, printable: "8" },
    "\uE023": { key: "9", code: "Numpad9", keyCode: 105, location: 3, printable: "9" },
    "\uE024": { key: "*", code: "NumpadMultiply", keyCode: 106, location: 3, printable: "*" },
    "\uE025": { key: "+", code: "NumpadAdd", keyCode: 107, location: 3, printable: "+" },
    "\uE026": { key: ",", code: "NumpadComma", keyCode: 108, location: 3, printable: "," },
    "\uE027": { key: "-", code: "NumpadSubtract", keyCode: 109, location: 3, printable: "-" },
    "\uE028": { key: ".", code: "NumpadDecimal", keyCode: 110, location: 3, printable: "." },
    "\uE029": { key: "/", code: "NumpadDivide", keyCode: 111, location: 3, printable: "/" },
    "\uE031": { key: "F1", code: "F1", keyCode: 112, location: 0 },
    "\uE032": { key: "F2", code: "F2", keyCode: 113, location: 0 },
    "\uE033": { key: "F3", code: "F3", keyCode: 114, location: 0 },
    "\uE034": { key: "F4", code: "F4", keyCode: 115, location: 0 },
    "\uE035": { key: "F5", code: "F5", keyCode: 116, location: 0 },
    "\uE036": { key: "F6", code: "F6", keyCode: 117, location: 0 },
    "\uE037": { key: "F7", code: "F7", keyCode: 118, location: 0 },
    "\uE038": { key: "F8", code: "F8", keyCode: 119, location: 0 },
    "\uE039": { key: "F9", code: "F9", keyCode: 120, location: 0 },
    "\uE03A": { key: "F10", code: "F10", keyCode: 121, location: 0 },
    "\uE03B": { key: "F11", code: "F11", keyCode: 122, location: 0 },
    "\uE03C": { key: "F12", code: "F12", keyCode: 123, location: 0 },
    "\uE03D": { key: "Meta", code: "MetaLeft", keyCode: 91, location: 1, modifier: "metaKey" },
    "\uE050": { key: "Shift", code: "ShiftRight", keyCode: 16, location: 2, modifier: "shiftKey" },
    "\uE051": { key: "Control", code: "ControlRight", keyCode: 17, location: 2, modifier: "ctrlKey" },
    "\uE052": { key: "Alt", code: "AltRight", keyCode: 18, location: 2, modifier: "altKey" },
    "\uE053": { key: "Meta", code: "MetaRight", keyCode: 93, location: 2, modifier: "metaKey" },
    "\uE054": { key: "PageUp", code: "Numpad9", keyCode: 33, location: 3 },
    "\uE055": { key: "PageDown", code: "Numpad3", keyCode: 34, location: 3 },
    "\uE056": { key: "End", code: "Numpad1", keyCode: 35, location: 3 },
    "\uE057": { key: "Home", code: "Numpad7", keyCode: 36, location: 3 },
    "\uE058": { key: "ArrowLeft", code: "Numpad4", keyCode: 37, location: 3 },
    "\uE059": { key: "ArrowUp", code: "Numpad8", keyCode: 38, location: 3 },
    "\uE05A": { key: "ArrowRight", code: "Numpad6", keyCode: 39, location: 3 },
    "\uE05B": { key: "ArrowDown", code: "Numpad2", keyCode: 40, location: 3 },
    "\uE05C": { key: "Insert", code: "Numpad0", keyCode: 45, location: 3 },
    "\uE05D": { key: "Delete", code: "NumpadDecimal", keyCode: 46, location: 3 },
  };

  function mapWebDriverKey(rawValue) {
    const val = String(rawValue == null ? "" : rawValue);
    if (Object.prototype.hasOwnProperty.call(WEBDRIVER_PUA_KEYS, val)) {
      return WEBDRIVER_PUA_KEYS[val];
    }
    if (val === "\n" || val === "\r") {
      return { key: "Enter", code: "Enter", keyCode: 13, location: 0, printable: "\r" };
    }
    if (val === "\t") {
      return { key: "Tab", code: "Tab", keyCode: 9, location: 0 };
    }
    if (val === " ") {
      return { key: " ", code: "Space", keyCode: 32, location: 0, printable: " " };
    }
    if (val.length === 1) {
      const ch = val;
      const cp = ch.charCodeAt(0);
      if (ch >= "a" && ch <= "z") {
        return { key: ch, code: "Key" + ch.toUpperCase(), keyCode: cp - 32, location: 0, printable: ch };
      }
      if (ch >= "A" && ch <= "Z") {
        return { key: ch, code: "Key" + ch, keyCode: cp, location: 0, printable: ch };
      }
      if (ch >= "0" && ch <= "9") {
        return { key: ch, code: "Digit" + ch, keyCode: cp, location: 0, printable: ch };
      }
      return { key: ch, code: "", keyCode: cp, location: 0, printable: ch };
    }
    return { key: val || "Unidentified", code: val || "", keyCode: 0, location: 0 };
  }

  // ---------------------------------------------------------------------------
  // Persistent per-window input state for W3C WebDriver action_sequence()
  // ---------------------------------------------------------------------------
  const STATE_KEY = "__ditingWptInputState";
  function getInputState(win) {
    let st = null;
    try {
      st = win[STATE_KEY];
    } catch (_) {}
    if (!st) {
      st = {
        pointers: new Map(),
        activeNativeTouches: new Map(),
        nextPointerId: 1,
        keysPressed: new Set(),
        modifiers: { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false },
        _queue: Promise.resolve(),
      };
      try {
        win[STATE_KEY] = st;
      } catch (_) {}
    }
    if (!st.activeNativeTouches) st.activeNativeTouches = new Map();
    return st;
  }

  function enqueueInput(win, fn) {
    const st = getInputState(win);
    const prev = st._queue || Promise.resolve();
    const next = prev.then(fn, fn);
    st._queue = next.then(() => {}, () => {});
    return next;
  }

  function getPointerState(inputState, id, pointerType) {
    const pt = pointerType || "mouse";
    const raw = String(id || "default-pointer");
    const isDefaultMouse =
      pt === "mouse" &&
      (raw === "default-pointer" || raw === "click-pointer" || /^pointer\d+$/.test(raw));
    const key = isDefaultMouse ? "mouse" : raw;
    let ps = inputState.pointers.get(key);
    if (!ps) {
      ps = {
        id: key,
        pointerId: inputState.nextPointerId++,
        pointerType: pt,
        x: 0,
        y: 0,
        pressedButtons: new Set(),
        lastTarget: null,
        downTarget: null,
        originHint: null,
        lastClickTime: 0,
        lastClickX: 0,
        lastClickY: 0,
        clickCount: 0,
      };
      inputState.pointers.set(key, ps);
    } else if (pointerType) {
      ps.pointerType = pointerType;
    }
    return ps;
  }

  function buttonsMask(pressedSet) {
    let mask = 0;
    if (pressedSet.has(0)) mask |= 1;
    if (pressedSet.has(2)) mask |= 2;
    if (pressedSet.has(1)) mask |= 4;
    if (pressedSet.has(3)) mask |= 8;
    if (pressedSet.has(4)) mask |= 16;
    return mask;
  }

  function ancestorsOf(node) {
    const list = [];
    let cur = node;
    while (cur) {
      list.push(cur);
      cur = cur.parentNode || (cur.host ? cur.host : null);
    }
    return list;
  }

  function commonAncestor(a, b) {
    if (!a) return b || null;
    if (!b) return a;
    if (a === b) return a;
    const set = new Set(ancestorsOf(a));
    let cur = b;
    while (cur) {
      if (set.has(cur)) return cur;
      cur = cur.parentNode || (cur.host ? cur.host : null);
    }
    return null;
  }

  function isFocusableElement(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.disabled) return false;
    const tag = String(el.tagName || "").toUpperCase();
    if (tag === "INPUT" && String(el.type || "").toLowerCase() === "hidden") return false;
    if (
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      tag === "BUTTON" ||
      tag === "SUMMARY"
    ) {
      return true;
    }
    if ((tag === "A" || tag === "AREA") && el.hasAttribute("href")) return true;
    if (el.hasAttribute("tabindex") && !Number.isNaN(parseInt(el.getAttribute("tabindex"), 10))) {
      return true;
    }
    if (el.isContentEditable) return true;
    return false;
  }

  function findFocusableTarget(node) {
    let cur = node;
    while (cur && cur.nodeType === 1) {
      if (isFocusableElement(cur)) return cur;
      cur = cur.parentElement;
    }
    return null;
  }

  function getActiveTarget(doc) {
    let el = doc.activeElement;
    let guard = 0;
    while (el && ++guard < 32) {
      if (el.shadowRoot && el.shadowRoot.activeElement) {
        el = el.shadowRoot.activeElement;
      } else {
        break;
      }
    }
    return el || doc.body || doc.documentElement;
  }

  function isTextControl(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toUpperCase();
    if (tag === "TEXTAREA") return !el.disabled && !el.readOnly;
    if (tag === "INPUT") {
      if (el.disabled || el.readOnly) return false;
      const t = String(el.type || "text").toLowerCase();
      return !["button", "submit", "reset", "checkbox", "radio", "file", "image", "hidden", "range", "color"].includes(t);
    }
    return false;
  }

  function moveFocusByTab(doc, reverse) {
    const all = Array.from(doc.querySelectorAll("*")).filter((el) => {
      if (!isFocusableElement(el)) return false;
      const ti = el.getAttribute("tabindex");
      if (ti !== null && parseInt(ti, 10) < 0) return false;
      return true;
    });
    if (all.length === 0) return;
    const cur = doc.activeElement;
    const idx = all.indexOf(cur);
    let nextIdx;
    if (idx < 0) {
      nextIdx = reverse ? all.length - 1 : 0;
    } else {
      nextIdx = (idx + (reverse ? -1 : 1) + all.length) % all.length;
    }
    const next = all[nextIdx];
    if (next && typeof next.focus === "function") {
      next.focus();
    }
  }

  function resolveOriginPoint(win, doc, ps, act) {
    const ox = Number(act.x || 0);
    const oy = Number(act.y || 0);
    const origin = act.origin === undefined ? "viewport" : act.origin;
    if (origin === "viewport") {
      return { x: ox, y: oy, originEl: null, win, doc };
    }
    if (origin === "pointer") {
      return { x: ps.x + ox, y: ps.y + oy, originEl: ps.originHint, win, doc };
    }
    if (origin && typeof origin === "object" && typeof origin.getBoundingClientRect === "function") {
      const elDoc = origin.ownerDocument || doc;
      const elWin = (elDoc && elDoc.defaultView) || win;
      let rect = origin.getBoundingClientRect();
      const vw = elWin.innerWidth || 800;
      const vh = elWin.innerHeight || 600;
      if (
        (rect.width > 0 || rect.height > 0) &&
        (rect.bottom <= 0 || rect.top >= vh || rect.right <= 0 || rect.left >= vw) &&
        typeof origin.scrollIntoView === "function"
      ) {
        try {
          origin.scrollIntoView({ block: "nearest", inline: "nearest" });
          rect = origin.getBoundingClientRect();
        } catch (_) {}
      }
      // W3C WebDriver §15.4.1 in-view center point: intersect the element's
      // rectangle with the viewport and any clipping scroll ancestors so tall
      // elements inside scroll containers target their visible region.
      let visLeft = Math.max(0, rect.left);
      let visTop = Math.max(0, rect.top);
      let visRight = Math.min(vw, rect.right);
      let visBottom = Math.min(vh, rect.bottom);
      try {
        let anc = origin.parentElement;
        for (let d = 0; anc && anc.nodeType === 1 && d < 32; d++) {
          const cs = elWin && typeof elWin.getComputedStyle === "function"
            ? elWin.getComputedStyle(anc)
            : null;
          if (cs && (cs.overflowX !== "visible" || cs.overflowY !== "visible")) {
            const ar = anc.getBoundingClientRect();
            const al = ar.left + (anc.clientLeft || 0);
            const at = ar.top + (anc.clientTop || 0);
            const aright = anc.clientWidth > 0 ? al + anc.clientWidth : ar.right;
            const abottom = anc.clientHeight > 0 ? at + anc.clientHeight : ar.bottom;
            if (cs.overflowX !== "visible") {
              visLeft = Math.max(visLeft, al);
              visRight = Math.min(visRight, aright);
            }
            if (cs.overflowY !== "visible") {
              visTop = Math.max(visTop, at);
              visBottom = Math.min(visBottom, abottom);
            }
          }
          anc = anc.parentElement;
        }
      } catch (_) {}
      const cx =
        visRight > visLeft ? (visLeft + visRight) / 2 : rect.left + rect.width / 2;
      const cy =
        visBottom > visTop ? (visTop + visBottom) / 2 : rect.top + rect.height / 2;
      return { x: cx + ox, y: cy + oy, originEl: origin, win: elWin, doc: elDoc };
    }
    return { x: ox, y: oy, originEl: null, win, doc };
  }

  function hitTestElement(doc, x, y, originEl) {
    let hit = null;
    if (typeof doc.elementFromPoint === "function") {
      try {
        hit = doc.elementFromPoint(x, y);
        let guard = 0;
        while (
          hit &&
          hit.shadowRoot &&
          typeof hit.shadowRoot.elementFromPoint === "function" &&
          ++guard < 16
        ) {
          const inner = hit.shadowRoot.elementFromPoint(x, y);
          if (!inner || inner === hit) break;
          hit = inner;
        }
      } catch (_) {}
    }
    let resolved = hit;
    if (originEl && originEl.isConnected && originEl.ownerDocument === doc) {
      const hitIsSvgAncestor =
        hit &&
        String(hit.localName || "").toLowerCase() === "svg" &&
        typeof hit.contains === "function" &&
        hit.contains(originEl);
      if (!hit || hit === doc.documentElement || hit === doc.body || hitIsSvgAncestor) {
        try {
          const r = originEl.getBoundingClientRect();
          const noLayout = r.width === 0 && r.height === 0;
          const inside = x >= r.left - 1 && x <= r.right + 1 && y >= r.top - 1 && y <= r.bottom + 1;
          if (noLayout || inside) {
            resolved = originEl;
          }
        } catch (_) {
          resolved = originEl;
        }
      }
    }
    const candidate = resolved || originEl || doc.body || doc.documentElement;
    if (candidate && isElementInertForHit(doc, candidate)) {
      return doc;
    }
    return candidate;
  }

  function makePointerInit(win, ps, mods, act, extra) {
    const init = Object.assign(
      {
        bubbles: true,
        cancelable: true,
        composed: true,
        view: win,
        clientX: ps.x,
        clientY: ps.y,
        screenX: ps.x,
        screenY: ps.y,
        button: act && act.button !== undefined ? Number(act.button) : 0,
        buttons: buttonsMask(ps.pressedButtons),
        pointerId: ps.pointerId,
        pointerType: ps.pointerType,
        isPrimary: true,
        width: (act && act.width) || 1,
        height: (act && act.height) || 1,
        pressure:
          act && act.pressure !== undefined
            ? act.pressure
            : ps.pressedButtons.size > 0
              ? 0.5
              : 0,
        tangentialPressure: (act && act.tangentialPressure) || 0,
        tiltX: (act && act.tiltX) || 0,
        tiltY: (act && act.tiltY) || 0,
        twist: (act && act.twist) || 0,
        ctrlKey: !!mods.ctrlKey,
        shiftKey: !!mods.shiftKey,
        altKey: !!mods.altKey,
        metaKey: !!mods.metaKey,
      },
      extra || {}
    );
    return init;
  }

  function dispatchPointerOrMouse(win, target, pointerTypeName, mouseTypeName, init) {
    if (!target) return true;
    const PE = winCtor(win, "PointerEvent");
    const ME = winCtor(win, "MouseEvent");
    let ok = true;
    if (pointerTypeName && PE) {
      try {
        ok = target.dispatchEvent(new PE(pointerTypeName, init)) && ok;
      } catch (_) {}
    }
    if (mouseTypeName && ME) {
      try {
        ok = target.dispatchEvent(new ME(mouseTypeName, init)) && ok;
      } catch (_) {}
    }
    return ok;
  }

  function dispatchHoverTransition(win, ps, mods, oldTarget, newTarget) {
    if (oldTarget === newTarget) return;
    const baseOut = makePointerInit(win, ps, mods, null, {
      button: 0,
      relatedTarget: newTarget || null,
    });
    if (oldTarget && oldTarget.isConnected) {
      dispatchPointerOrMouse(win, oldTarget, "pointerout", "mouseout", baseOut);
      const newAncs = new Set(ancestorsOf(newTarget));
      for (const anc of ancestorsOf(oldTarget)) {
        if (anc.nodeType !== 1 || newAncs.has(anc)) break;
        const leaveInit = Object.assign({}, baseOut, { bubbles: false, cancelable: false });
        dispatchPointerOrMouse(win, anc, "pointerleave", "mouseleave", leaveInit);
      }
    }
    const baseOver = makePointerInit(win, ps, mods, null, {
      button: 0,
      relatedTarget: oldTarget || null,
    });
    if (newTarget && newTarget.isConnected) {
      dispatchPointerOrMouse(win, newTarget, "pointerover", "mouseover", baseOver);
      const oldAncs = new Set(ancestorsOf(oldTarget));
      const entering = [];
      for (const anc of ancestorsOf(newTarget)) {
        if (anc.nodeType !== 1 || oldAncs.has(anc)) break;
        entering.push(anc);
      }
      entering.reverse();
      for (const anc of entering) {
        const enterInit = Object.assign({}, baseOver, { bubbles: false, cancelable: false });
        dispatchPointerOrMouse(win, anc, "pointerenter", "mouseenter", enterInit);
      }
    }
  }

  function hasNonPassive(win, target, type) {
    const fn =
      (win && typeof win.__diting_hasNonPassiveListener === "function" && win.__diting_hasNonPassiveListener) ||
      (typeof global.__diting_hasNonPassiveListener === "function" && global.__diting_hasNonPassiveListener);
    if (fn) {
      try {
        return !!fn(target, type);
      } catch (_) {}
    }
    return true;
  }

  async function hasNonPassiveAsync(win, target, type) {
    const fn =
      (win && typeof win.__diting_hasNonPassiveListener === "function" && win.__diting_hasNonPassiveListener) ||
      (typeof global.__diting_hasNonPassiveListener === "function" && global.__diting_hasNonPassiveListener);
    if (fn) {
      try {
        return !!fn(target, type);
      } catch (_) {}
    }
    const host = getBridgeHost();
    if (host) {
      const prev = host.__ditingWptHnpTarget;
      host.__ditingWptHnpTarget = target;
      try {
        const res = await callCdpBridge("has_non_passive_listener", { type });
        if (typeof res === "boolean") return res;
      } catch (_) {
      } finally {
        if (prev === undefined) {
          delete host.__ditingWptHnpTarget;
        } else {
          host.__ditingWptHnpTarget = prev;
        }
      }
    }
    return true;
  }

  function isDisabledFormControl(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toUpperCase();
    if (
      tag === "BUTTON" ||
      tag === "INPUT" ||
      tag === "SELECT" ||
      tag === "TEXTAREA" ||
      tag === "OPTION" ||
      tag === "OPTGROUP" ||
      tag === "FIELDSET"
    ) {
      return !!el.disabled;
    }
    return false;
  }

  async function dispatchTouch(win, target, type, ps, mods) {
    const TE = winCtor(win, "TouchEvent");
    const Ev = winCtor(win, "Event");
    if (!target) return true;
    let cancelable = type !== "touchcancel";
    if (type === "touchstart" || type === "touchmove") {
      cancelable = await hasNonPassiveAsync(win, target, type);
    }
    try {
      if (TE) {
        return target.dispatchEvent(
          new TE(type, {
            bubbles: true,
            cancelable,
            composed: true,
            view: win,
            ctrlKey: !!mods.ctrlKey,
            shiftKey: !!mods.shiftKey,
            altKey: !!mods.altKey,
            metaKey: !!mods.metaKey,
          })
        );
      }
    } catch (_) {}
    if (Ev) {
      try {
        return target.dispatchEvent(
          new Ev(type, { bubbles: true, cancelable, composed: true })
        );
      } catch (_) {}
    }
    return true;
  }

  function applyTextEdit(win, el, kind, data) {
    const val = String(el.value || "");
    const start = typeof el.selectionStart === "number" ? el.selectionStart : val.length;
    const end = typeof el.selectionEnd === "number" ? el.selectionEnd : val.length;
    const IE = winCtor(win, "InputEvent");
    const Ev = winCtor(win, "Event");
    const fireInput = (evType, inputType, evData, cancelable) => {
      if (IE) {
        try {
          return el.dispatchEvent(
            new IE(evType, {
              bubbles: true,
              cancelable: !!cancelable,
              composed: true,
              inputType,
              data: evData === undefined ? null : evData,
            })
          );
        } catch (_) {}
      }
      if (Ev) {
        return el.dispatchEvent(new Ev(evType, { bubbles: true, cancelable: !!cancelable }));
      }
      return true;
    };

    if (kind === "insert") {
      if (!fireInput("beforeinput", "insertText", data, true)) return;
      const nextVal = val.slice(0, start) + data + val.slice(end);
      const nextPos = start + data.length;
      el.value = nextVal;
      try {
        el.setSelectionRange(nextPos, nextPos);
      } catch (_) {}
      fireInput("input", "insertText", data, false);
    } else if (kind === "backspace") {
      if (start === 0 && end === 0) return;
      if (!fireInput("beforeinput", "deleteContentBackward", null, true)) return;
      const delStart = start === end ? Math.max(0, start - 1) : start;
      el.value = val.slice(0, delStart) + val.slice(end);
      try {
        el.setSelectionRange(delStart, delStart);
      } catch (_) {}
      fireInput("input", "deleteContentBackward", null, false);
    } else if (kind === "delete") {
      if (start === val.length && end === val.length) return;
      if (!fireInput("beforeinput", "deleteContentForward", null, true)) return;
      const delEnd = start === end ? Math.min(val.length, end + 1) : end;
      el.value = val.slice(0, start) + val.slice(delEnd);
      try {
        el.setSelectionRange(start, start);
      } catch (_) {}
      fireInput("input", "deleteContentForward", null, false);
    }
  }

  function applyCaretMoveOnTextControl(el, key, shiftKey) {
    const val = String(el.value || "");
    const start = typeof el.selectionStart === "number" ? el.selectionStart : val.length;
    const end = typeof el.selectionEnd === "number" ? el.selectionEnd : val.length;
    let nextStart = start;
    let nextEnd = end;
    if (key === "ArrowLeft") {
      if (shiftKey) {
        nextEnd = Math.max(0, end - 1);
      } else {
        nextStart = nextEnd = start === end ? Math.max(0, start - 1) : start;
      }
    } else if (key === "ArrowRight") {
      if (shiftKey) {
        nextEnd = Math.min(val.length, end + 1);
      } else {
        nextStart = nextEnd = start === end ? Math.min(val.length, end + 1) : end;
      }
    } else if (key === "Home") {
      nextStart = 0;
      if (!shiftKey) nextEnd = 0;
    } else if (key === "End") {
      nextEnd = val.length;
      if (!shiftKey) nextStart = val.length;
    }
    try {
      el.setSelectionRange(Math.min(nextStart, nextEnd), Math.max(nextStart, nextEnd));
    } catch (_) {}
  }

  function applySelectionArrowKey(win, key, shiftKey) {
    const sel = typeof win.getSelection === "function" ? win.getSelection() : null;
    if (!sel || sel.rangeCount === 0) return;
    if (typeof sel.modify === "function") {
      const alter = shiftKey ? "extend" : "move";
      const dir = key === "ArrowLeft" || key === "ArrowUp" ? "backward" : "forward";
      const gran = key === "ArrowUp" || key === "ArrowDown" ? "line" : "character";
      try {
        sel.modify(alter, dir, gran);
        return;
      } catch (_) {}
    }
    // Simple text-node caret fallback when Selection.modify is unavailable
    const node = sel.focusNode;
    const off = sel.focusOffset;
    if (node && node.nodeType === 3) {
      const len = node.data ? node.data.length : 0;
      if (key === "ArrowLeft" && off > 0) {
        if (shiftKey && typeof sel.extend === "function") sel.extend(node, off - 1);
        else sel.collapse(node, off - 1);
      } else if (key === "ArrowRight" && off < len) {
        if (shiftKey && typeof sel.extend === "function") sel.extend(node, off + 1);
        else sel.collapse(node, off + 1);
      }
    }
  }

  function toTopViewportPoint(win, x, y) {
    let tx = Number(x) || 0;
    let ty = Number(y) || 0;
    let cur = win;
    for (let d = 0; cur && d < 16; d++) {
      let fe = null;
      try {
        if (cur === cur.parent || cur === global.top) break;
        fe = cur.frameElement;
      } catch (_) {
        break;
      }
      if (!fe || typeof fe.getBoundingClientRect !== "function") break;
      try {
        const r = fe.getBoundingClientRect();
        tx += r.left + (fe.clientLeft || 0);
        ty += r.top + (fe.clientTop || 0);
        cur = cur.parent;
      } catch (_) {
        break;
      }
    }
    return { x: tx, y: ty };
  }

  function isScrollOrCaretKey(key) {
    return (
      key === "ArrowDown" ||
      key === "ArrowUp" ||
      key === "ArrowLeft" ||
      key === "ArrowRight" ||
      key === "PageDown" ||
      key === "PageUp" ||
      key === "Home" ||
      key === "End" ||
      key === " " ||
      key === "Escape" ||
      key === "Backspace" ||
      key === "Delete"
    );
  }

  function modsBitmask(m) {
    if (!m) return 0;
    return (
      (m.altKey ? 1 : 0) |
      (m.ctrlKey ? 2 : 0) |
      (m.metaKey ? 4 : 0) |
      (m.shiftKey ? 8 : 0)
    );
  }

  function isPointOnScrollbar(doc, x, y) {
    if (!doc) return false;
    try {
      const win = doc.defaultView || global;
      const de = doc.documentElement;
      if (de) {
        const vw = win.innerWidth || 0;
        const vh = win.innerHeight || 0;
        const cw = de.clientWidth || 0;
        const ch = de.clientHeight || 0;
        if (vw - cw > 1 && x >= cw && x <= vw && y >= 0 && y <= vh) return true;
        if (vh - ch > 1 && y >= ch && y <= vh && x >= 0 && x <= vw) return true;
      }
      let el = typeof doc.elementFromPoint === "function" ? doc.elementFromPoint(x, y) : null;
      for (let d = 0; el && el.nodeType === 1 && d < 32; d++) {
        const sbw = (el.offsetWidth || 0) - (el.clientWidth || 0);
        const sbh = (el.offsetHeight || 0) - (el.clientHeight || 0);
        if (sbw > 1 || sbh > 1) {
          const r = el.getBoundingClientRect();
          const cl = el.clientLeft || 0;
          const ct = el.clientTop || 0;
          if (
            sbw > 1 &&
            x >= r.left + cl + el.clientWidth &&
            x <= r.right &&
            y >= r.top &&
            y <= r.bottom
          ) {
            return true;
          }
          if (
            sbh > 1 &&
            y >= r.top + ct + el.clientHeight &&
            y <= r.bottom &&
            x >= r.left &&
            x <= r.right
          ) {
            return true;
          }
        }
        el = el.parentElement;
      }
    } catch (_) {}
    return false;
  }

  async function performKeyDown(win, doc, inputState, rawValue) {
    const info = mapWebDriverKey(rawValue);
    const repeat = inputState.keysPressed.has(info.key);
    inputState.keysPressed.add(info.key);
    if (info.modifier) {
      inputState.modifiers[info.modifier] = true;
    }
    const target = getActiveTarget(doc);
    if (!target) return;
    if (info.key !== "Escape") {
      triggerUserActivation(win);
    }
    if (getBridgeHost() && doc === global.document) {
      const hasPrintable =
        info.printable &&
        !inputState.modifiers.ctrlKey &&
        !inputState.modifiers.metaKey &&
        !inputState.modifiers.altKey;
      try {
        await callCdpBridge("dispatch_key_down", {
          key: info.key,
          code: info.code,
          keyCode: info.keyCode,
          text: hasPrintable ? info.printable : "",
          modifiers: modsBitmask(inputState.modifiers),
        });
        return;
      } catch (_) {}
    }
    const KE = winCtor(win, "KeyboardEvent");
    const evInit = {
      key: info.key,
      code: info.code,
      keyCode: info.keyCode,
      which: info.keyCode,
      location: info.location || 0,
      repeat,
      bubbles: true,
      cancelable: true,
      composed: true,
      view: win,
      ctrlKey: inputState.modifiers.ctrlKey,
      shiftKey: inputState.modifiers.shiftKey,
      altKey: inputState.modifiers.altKey,
      metaKey: inputState.modifiers.metaKey,
    };
    const kdOk = KE ? target.dispatchEvent(new KE("keydown", evInit)) : true;
    if (info.key === " ") {
      inputState.spaceDownTarget = kdOk ? target : null;
    }
    if (!kdOk) return;

    if (info.printable && KE) {
      target.dispatchEvent(
        new KE(
          "keypress",
          Object.assign({}, evInit, {
            charCode: info.printable.charCodeAt(0),
          })
        )
      );
    }

    if (info.key === "Tab") {
      moveFocusByTab(doc, inputState.modifiers.shiftKey);
      return;
    }

    if (isTextControl(target)) {
      if (info.key === "Backspace") {
        applyTextEdit(win, target, "backspace", null);
      } else if (info.key === "Delete") {
        applyTextEdit(win, target, "delete", null);
      } else if (
        info.key === "ArrowLeft" ||
        info.key === "ArrowRight" ||
        info.key === "Home" ||
        info.key === "End"
      ) {
        applyCaretMoveOnTextControl(target, info.key, inputState.modifiers.shiftKey);
      } else if (info.key === "Enter") {
        if (String(target.tagName || "").toUpperCase() === "TEXTAREA") {
          applyTextEdit(win, target, "insert", "\n");
        } else if (target.form && typeof target.form.requestSubmit === "function") {
          try {
            target.form.requestSubmit();
          } catch (_) {}
        }
      } else if (
        info.printable &&
        !inputState.modifiers.ctrlKey &&
        !inputState.modifiers.metaKey &&
        !inputState.modifiers.altKey
      ) {
        applyTextEdit(win, target, "insert", info.printable);
      }
      return;
    }

    if (
      info.key === "ArrowLeft" ||
      info.key === "ArrowRight" ||
      info.key === "ArrowUp" ||
      info.key === "ArrowDown"
    ) {
      applySelectionArrowKey(win, info.key, inputState.modifiers.shiftKey);
      return;
    }

    if (info.key === "Enter") {
      const tag = String(target.tagName || "").toUpperCase();
      if ((tag === "BUTTON" || tag === "A" || tag === "SUMMARY") && typeof target.click === "function") {
        target.click();
      }
    }
  }

  async function performKeyUp(win, doc, inputState, rawValue) {
    const info = mapWebDriverKey(rawValue);
    inputState.keysPressed.delete(info.key);
    if (info.modifier) {
      inputState.modifiers[info.modifier] = false;
    }
    const target = getActiveTarget(doc);
    if (!target) return;
    if (getBridgeHost() && doc === global.document) {
      try {
        await callCdpBridge("dispatch_key_up", {
          key: info.key,
          code: info.code,
          keyCode: info.keyCode,
          modifiers: modsBitmask(inputState.modifiers),
        });
        return;
      } catch (_) {}
    }
    const KE = winCtor(win, "KeyboardEvent");
    let kuOk = true;
    if (KE) {
      kuOk = target.dispatchEvent(
        new KE("keyup", {
          key: info.key,
          code: info.code,
          keyCode: info.keyCode,
          which: info.keyCode,
          location: info.location || 0,
          bubbles: true,
          cancelable: true,
          composed: true,
          view: win,
          ctrlKey: inputState.modifiers.ctrlKey,
          shiftKey: inputState.modifiers.shiftKey,
          altKey: inputState.modifiers.altKey,
          metaKey: inputState.modifiers.metaKey,
        })
      );
    }
    if (info.key === " ") {
      const armed = inputState.spaceDownTarget;
      inputState.spaceDownTarget = null;
      if (kuOk && armed === target && !isTextControl(target)) {
        const tag = String(target.tagName || "").toUpperCase();
        if ((tag === "BUTTON" || tag === "SUMMARY") && typeof target.click === "function") {
          target.click();
        }
      }
    }
  }

  async function performPointerAction(win, doc, inputState, source, act) {
    const pointerType =
      (source.parameters && source.parameters.pointerType) || "mouse";
    const ps = getPointerState(inputState, source.id, pointerType);
    const mods = inputState.modifiers;

    if (act.type === "pointerMove") {
      const resolved = resolveOriginPoint(win, doc, ps, act);
      const activeWin = resolved.win;
      const activeDoc = resolved.doc;
      ps.x = resolved.x;
      ps.y = resolved.y;
      ps.originHint = resolved.originEl || null;
      if (getBridgeHost() && activeDoc === global.document) {
        const pt = toTopViewportPoint(activeWin, ps.x, ps.y);
        if (ps.pointerType === "touch") {
          if (ps.nativeTouchActive && ps.pressedButtons.size > 0) {
            const pid = ps.pointerId || 1;
            inputState.activeNativeTouches.set(pid, { x: pt.x, y: pt.y, id: pid });
            try {
              await callCdpBridge("dispatch_touch", {
                type: "touchMove",
                points: [{ x: pt.x, y: pt.y, id: pid }],
              });
              ps.lastTarget = hitTestElement(activeDoc, ps.x, ps.y, ps.originHint);
              return;
            } catch (_) {}
          }
        } else {
          try {
            await callCdpBridge("dispatch_mouse_move", {
              x: pt.x,
              y: pt.y,
              buttons: ps.pressedButtons.has(0) ? 1 : 0,
            });
            ps.lastTarget = hitTestElement(activeDoc, ps.x, ps.y, ps.originHint);
            return;
          } catch (_) {}
        }
      }
      const newTarget = hitTestElement(activeDoc, ps.x, ps.y, ps.originHint);
      dispatchHoverTransition(activeWin, ps, mods, ps.lastTarget, newTarget);
      ps.lastTarget = newTarget;
      const init = makePointerInit(activeWin, ps, mods, act, { button: -1 });
      if (ps.pointerType === "touch") {
        dispatchPointerOrMouse(activeWin, newTarget, "pointermove", null, init);
        if (ps.pressedButtons.size > 0) {
          await dispatchTouch(activeWin, newTarget, "touchmove", ps, mods);
        }
      } else {
        dispatchPointerOrMouse(activeWin, newTarget, "pointermove", "mousemove", init);
      }
      return;
    }

    if (act.type === "pointerDown") {
      const btn = act.button !== undefined ? Number(act.button) : 0;
      const now = Date.now();
      if (
        now - ps.lastClickTime <= 500 &&
        Math.abs(ps.x - ps.lastClickX) <= 5 &&
        Math.abs(ps.y - ps.lastClickY) <= 5
      ) {
        ps.clickCount += 1;
      } else {
        ps.clickCount = 1;
      }
      ps.lastClickTime = now;
      ps.lastClickX = ps.x;
      ps.lastClickY = ps.y;
      ps.pressedButtons.add(btn);

      const targetDoc =
        (ps.originHint && ps.originHint.isConnected && ps.originHint.ownerDocument) || doc;
      const targetWin = (targetDoc && targetDoc.defaultView) || win;
      triggerUserActivation(targetWin);
      if (getBridgeHost() && targetDoc === global.document) {
        const pt = toTopViewportPoint(targetWin, ps.x, ps.y);
        if (ps.pointerType === "touch") {
          const pid = ps.pointerId || 1;
          try {
            ps.nativeTouchActive = true;
            inputState.nativeTouchActive = { x: pt.x, y: pt.y, id: pid };
            inputState.activeNativeTouches.set(pid, { x: pt.x, y: pt.y, id: pid });
            await callCdpBridge("dispatch_touch", {
              type: "touchStart",
              points: [{ x: pt.x, y: pt.y, id: pid }],
            });
            return;
          } catch (_) {
            ps.nativeTouchActive = false;
            inputState.nativeTouchActive = null;
            inputState.activeNativeTouches.delete(pid);
          }
        } else {
          try {
            ps.nativeScrollbarActive = true;
            inputState.nativeMouseActive = { x: pt.x, y: pt.y, button: btn, clickCount: ps.clickCount };
            await callCdpBridge("dispatch_mouse_down", {
              x: pt.x,
              y: pt.y,
              button: btn,
              clickCount: ps.clickCount,
              modifiers: modsBitmask(mods),
            });
            return;
          } catch (_) {
            ps.nativeScrollbarActive = false;
            inputState.nativeMouseActive = null;
          }
        }
      }
      const target = hitTestElement(targetDoc, ps.x, ps.y, ps.originHint);
      if (target !== ps.lastTarget) {
        dispatchHoverTransition(targetWin, ps, mods, ps.lastTarget, target);
        ps.lastTarget = target;
      }
      ps.downTarget = target;

      const init = makePointerInit(targetWin, ps, mods, act, {
        button: btn,
        detail: ps.clickCount,
      });
      let defaultAllowed = true;
      if (ps.pointerType === "touch") {
        defaultAllowed = dispatchPointerOrMouse(targetWin, target, "pointerdown", null, init);
        defaultAllowed = (await dispatchTouch(targetWin, target, "touchstart", ps, mods)) && defaultAllowed;
      } else {
        defaultAllowed = dispatchPointerOrMouse(
          targetWin,
          target,
          "pointerdown",
          "mousedown",
          init
        );
      }
      if (defaultAllowed && target && target.isConnected) {
        const focusable = findFocusableTarget(target);
        if (focusable && typeof focusable.focus === "function") {
          try {
            focusable.focus();
          } catch (_) {}
        } else if (
          targetDoc.activeElement &&
          targetDoc.activeElement !== targetDoc.body &&
          typeof targetDoc.activeElement.blur === "function"
        ) {
          try {
            targetDoc.activeElement.blur();
          } catch (_) {}
        }
      }
      return;
    }

    if (act.type === "pointerUp") {
      const btn = act.button !== undefined ? Number(act.button) : 0;
      ps.pressedButtons.delete(btn);
      const targetDoc =
        (ps.originHint && ps.originHint.isConnected && ps.originHint.ownerDocument) || doc;
      const targetWin = (targetDoc && targetDoc.defaultView) || win;
      triggerUserActivation(targetWin);
      if (ps.pointerType === "touch" && (ps.nativeTouchActive || inputState.nativeTouchActive) && getBridgeHost()) {
        const usePs = !!ps.nativeTouchActive;
        const saved = inputState.nativeTouchActive;
        const pid = usePs ? (ps.pointerId || 1) : (saved.id || 1);
        ps.nativeTouchActive = false;
        inputState.activeNativeTouches.delete(pid);
        if (inputState.activeNativeTouches.size === 0) {
          inputState.nativeTouchActive = null;
        }
        const remaining = Array.from(inputState.activeNativeTouches.values());
        try {
          await callCdpBridge("dispatch_touch", {
            type: "touchEnd",
            points: remaining,
          });
          return;
        } catch (_) {}
      }
      if (ps.pointerType !== "touch" && (ps.nativeScrollbarActive || inputState.nativeMouseActive) && getBridgeHost()) {
        const usePs = !!ps.nativeScrollbarActive;
        const saved = inputState.nativeMouseActive;
        ps.nativeScrollbarActive = false;
        inputState.nativeMouseActive = null;
        const pt = usePs ? toTopViewportPoint(targetWin, ps.x, ps.y) : { x: saved.x, y: saved.y };
        try {
          await callCdpBridge("dispatch_mouse_up", {
            x: pt.x,
            y: pt.y,
            button: btn,
            clickCount: (usePs ? ps.clickCount : saved.clickCount) || 1,
            modifiers: modsBitmask(mods),
          });
          return;
        } catch (_) {}
      }
      const target = hitTestElement(targetDoc, ps.x, ps.y, ps.originHint);
      const init = makePointerInit(targetWin, ps, mods, act, {
        button: btn,
        detail: ps.clickCount || 1,
      });
      if (ps.pointerType === "touch") {
        dispatchPointerOrMouse(targetWin, target, "pointerup", null, init);
        await dispatchTouch(targetWin, target, "touchend", ps, mods);
      } else {
        dispatchPointerOrMouse(targetWin, target, "pointerup", "mouseup", init);
      }

      const downTarget = ps.downTarget;
      ps.downTarget = null;
      const clickTarget =
        downTarget && downTarget.isConnected && target && target.isConnected
          ? commonAncestor(downTarget, target) || target
          : target;
      const ME = winCtor(targetWin, "MouseEvent");
      if (clickTarget && clickTarget.isConnected && ME && !isDisabledFormControl(clickTarget)) {
        if (btn === 0) {
          clickTarget.dispatchEvent(new ME("click", init));
          if (ps.clickCount === 2) {
            clickTarget.dispatchEvent(new ME("dblclick", init));
          }
        } else if (btn === 2) {
          clickTarget.dispatchEvent(new ME("auxclick", init));
          clickTarget.dispatchEvent(new ME("contextmenu", init));
        } else {
          clickTarget.dispatchEvent(new ME("auxclick", init));
        }
      }
    }
  }

  async function performWheelAction(win, doc, inputState, source, act) {
    if (act.type !== "scroll") return;
    const ps = getPointerState(inputState, source.id || "wheel", "mouse");
    const resolved = resolveOriginPoint(win, doc, ps, act);
    const activeWin = resolved.win;
    const activeDoc = resolved.doc;
    const dx = Number(act.deltaX || 0);
    const dy = Number(act.deltaY || 0);
    if (getBridgeHost()) {
      const pt = toTopViewportPoint(activeWin, resolved.x, resolved.y);
      try {
        await callCdpBridge("dispatch_wheel", {
          x: pt.x,
          y: pt.y,
          deltaX: dx,
          deltaY: dy,
        });
        return;
      } catch (_) {}
    }
    const target = hitTestElement(activeDoc, resolved.x, resolved.y, resolved.originEl);
    if (!target) return;
    const WE = winCtor(activeWin, "WheelEvent");
    const Ev = winCtor(activeWin, "Event");
    let ok = true;
    const wheelCancelable = await hasNonPassiveAsync(activeWin, target, "wheel");
    if (WE) {
      ok = target.dispatchEvent(
        new WE("wheel", {
          bubbles: true,
          cancelable: wheelCancelable,
          composed: true,
          view: activeWin,
          clientX: resolved.x,
          clientY: resolved.y,
          deltaX: dx,
          deltaY: dy,
          deltaMode: 0,
          ctrlKey: inputState.modifiers.ctrlKey,
          shiftKey: inputState.modifiers.shiftKey,
          altKey: inputState.modifiers.altKey,
          metaKey: inputState.modifiers.metaKey,
        })
      );
    }
    if (ok && WE) {
      const mwCancelable = await hasNonPassiveAsync(activeWin, target, "mousewheel");
      const mw = new WE("mousewheel", {
        bubbles: true,
        cancelable: mwCancelable,
        composed: true,
        view: activeWin,
        clientX: resolved.x,
        clientY: resolved.y,
        deltaX: dx,
        deltaY: dy,
        deltaMode: 0,
        ctrlKey: inputState.modifiers.ctrlKey,
        shiftKey: inputState.modifiers.shiftKey,
        altKey: inputState.modifiers.altKey,
        metaKey: inputState.modifiers.metaKey,
      });
      const wdY = Math.round(-dy * 3);
      const wdX = Math.round(-dx * 3);
      const wd = wdY !== 0 ? wdY : wdX;
      try {
        if (!("wheelDelta" in mw)) Object.defineProperty(mw, "wheelDelta", { value: wd, configurable: true });
        if (!("wheelDeltaX" in mw)) Object.defineProperty(mw, "wheelDeltaX", { value: wdX, configurable: true });
        if (!("wheelDeltaY" in mw)) Object.defineProperty(mw, "wheelDeltaY", { value: wdY, configurable: true });
      } catch (_) {}
      ok = target.dispatchEvent(mw) && ok;
    }
    if (!ok) return;
    let scroller = target;
    while (scroller && scroller.nodeType === 1) {
      const canScrollY = dy !== 0 && scroller.scrollHeight > scroller.clientHeight;
      const canScrollX = dx !== 0 && scroller.scrollWidth > scroller.clientWidth;
      if (canScrollY || canScrollX) break;
      scroller = scroller.parentElement;
    }
    const scrollTarget =
      scroller && scroller.nodeType === 1
        ? scroller
        : activeDoc.scrollingElement || activeDoc.documentElement || activeDoc.body;
    if (scrollTarget) {
      const prevTop = scrollTarget.scrollTop || 0;
      const prevLeft = scrollTarget.scrollLeft || 0;
      try {
        scrollTarget.scrollTop = prevTop + dy;
        scrollTarget.scrollLeft = prevLeft + dx;
      } catch (_) {}
      const eventReceiver =
        scrollTarget === activeDoc.scrollingElement ||
        scrollTarget === activeDoc.documentElement ||
        scrollTarget === activeDoc.body
          ? activeDoc
          : scrollTarget;
      if (Ev && (scrollTarget.scrollTop !== prevTop || scrollTarget.scrollLeft !== prevLeft)) {
        eventReceiver.dispatchEvent(new Ev("scroll", { bubbles: eventReceiver === activeDoc }));
        eventReceiver.dispatchEvent(new Ev("scrollend", { bubbles: eventReceiver === activeDoc }));
      }
    }
  }

  internal.action_sequence = function (actions, context) {
    if (!Array.isArray(actions) || actions.length === 0) {
      return Promise.resolve(undefined);
    }
    const win = resolveContextWin(context, null);
    return enqueueInput(win, async () => {
      const doc = win.document || global.document;
      const inputState = getInputState(win);

      let maxTicks = 0;
      for (const src of actions) {
        if (src && Array.isArray(src.actions) && src.actions.length > maxTicks) {
          maxTicks = src.actions.length;
        }
      }

      for (let tick = 0; tick < maxTicks; tick++) {
        let maxDuration = 0;
        for (const src of actions) {
          if (!src || !Array.isArray(src.actions)) continue;
          const act = src.actions[tick];
          if (!act || typeof act !== "object") continue;
          if (typeof act.duration === "number" && act.duration > maxDuration) {
            maxDuration = act.duration;
          }
          if (act.type === "pause") continue;
          if (src.type === "key") {
            if (act.type === "keyDown") {
              await performKeyDown(win, doc, inputState, act.value);
            } else if (act.type === "keyUp") {
              await performKeyUp(win, doc, inputState, act.value);
            }
          } else if (src.type === "pointer") {
            await performPointerAction(win, doc, inputState, src, act);
          } else if (src.type === "wheel") {
            await performWheelAction(win, doc, inputState, src, act);
          }
        }
        if (maxDuration > 0 || tick + 1 < maxTicks) {
          await nextTick(maxDuration);
        }
      }
      return undefined;
    });
  };

  // ---------------------------------------------------------------------------
  // Convenience primitives: click, send_keys, bless, set_permission
  // ---------------------------------------------------------------------------
  internal.click = function (element) {
    if (!element) {
      return Promise.reject(new Error("test_driver.click: missing element"));
    }
    const win = resolveContextWin(null, element);
    return enqueueInput(win, async () => {
      const doc = element.ownerDocument || win.document;
      triggerUserActivation(win);
      if (typeof element.scrollIntoView === "function") {
        try {
          element.scrollIntoView({ block: "center", inline: "center" });
        } catch (_) {}
      }
      if (doc === global.document && getBridgeHost() && typeof element.getBoundingClientRect === "function") {
        try {
          const rect = element.getBoundingClientRect();
          if (rect && rect.width > 0 && rect.height > 0) {
            const cx = rect.left + rect.width / 2;
            const cy = rect.top + rect.height / 2;
            const hit = typeof doc.elementFromPoint === "function" ? doc.elementFromPoint(cx, cy) : null;
            if (hit && (hit === element || element.contains(hit))) {
              await callCdpBridge("dispatch_mouse_down", { x: cx, y: cy });
              await callCdpBridge("dispatch_mouse_up", { x: cx, y: cy });
              return;
            }
          }
        } catch (_) {}
      }
      const inputState = getInputState(win);
      const src = { id: "click-pointer", type: "pointer", parameters: { pointerType: "mouse" } };
      await performPointerAction(win, doc, inputState, src, {
        type: "pointerMove",
        x: 0,
        y: 0,
        origin: element,
      });
      await performPointerAction(win, doc, inputState, src, { type: "pointerDown", button: 0 });
      await performPointerAction(win, doc, inputState, src, { type: "pointerUp", button: 0 });
    });
  };

  internal.send_keys = function (element, keys) {
    if (!element) {
      return Promise.reject(new Error("test_driver.send_keys: missing element"));
    }
    const win = resolveContextWin(null, element);
    return enqueueInput(win, async () => {
      const doc = element.ownerDocument || win.document;
      const text = String(keys == null ? "" : keys);
      if (
        String(element.tagName || "").toUpperCase() === "INPUT" &&
        String(element.type || "").toLowerCase() === "file" &&
        getBridgeHost()
      ) {
        const paths = text.split("\n").filter((p) => p.length > 0);
        if (paths.length > 0) {
          try {
            const entries = await callCdpBridge("read_file_inputs", { paths });
            if (Array.isArray(entries) && entries.length > 0) {
              const DT = winCtor(win, "DataTransfer");
              const FileCtor = winCtor(win, "File");
              const Ev = winCtor(win, "Event");
              if (DT && FileCtor) {
                const dt = new DT();
                for (const entry of entries) {
                  const bin = atob(entry.b64 || "");
                  const bytes = new Uint8Array(bin.length);
                  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
                  const f = new FileCtor([bytes], entry.name || "file", {
                    type: entry.type || "",
                    lastModified: entry.lastModified || Date.now(),
                  });
                  dt.items.add(f);
                }
                element.files = dt.files;
                if (Ev) {
                  element.dispatchEvent(new Ev("input", { bubbles: true, composed: true }));
                  element.dispatchEvent(new Ev("change", { bubbles: true }));
                }
                return;
              }
            }
          } catch (_) {}
        }
      }
      if (doc.activeElement !== element && typeof element.focus === "function") {
        element.focus();
      }
      const inputState = getInputState(win);
      for (const ch of text) {
        await performKeyDown(win, doc, inputState, ch);
        await performKeyUp(win, doc, inputState, ch);
      }
    });
  };

  internal.bless = async function (_intent, action) {
    const ua = global.navigator && global.navigator.userActivation;
    if (ua) {
      ua._hasBeenActive = true;
      ua._isActive = true;
    }
    if (global.document && global.document.body) {
      global.document.body.dispatchEvent(
        new MouseEvent("click", { bubbles: true, cancelable: true })
      );
    }
    if (typeof action === "function") {
      return await action();
    }
    return undefined;
  };

  internal.set_permission = async function () {
    return undefined;
  };
})(typeof window !== "undefined" ? window : globalThis);
