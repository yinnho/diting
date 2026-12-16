//! Per-iframe CSP enforcement helpers and iframe script lexical hoisting
//! (`class` / `const` / `let` -> `__win` bindings across sibling `<script>`s).

#[derive(Clone, Copy, PartialEq, Eq)]
enum IframeLexDeclKind {
    Class,
    Const,
    Let,
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_js_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_iframe_hoist_reserved(s: &str) -> bool {
    matches!(
        s,
        "window"
            | "document"
            | "self"
            | "location"
            | "frames"
            | "parent"
            | "top"
            | "frameElement"
            | "globalThis"
            | "history"
            | "__scope"
            | "__win"
            | "eval"
            | "arguments"
            | "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "let"
            | "new"
            | "null"
            | "of"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
    )
}

/// Extract top-level `class` / `const` / `let` bindings from an iframe script
/// wrapped by `exec_script_in_iframe_window` and emit `__win` bindings before
/// the `with (__scope)` block closes so subsequent `<script>` blocks in the
/// same iframe realm (e.g. `remote-executor.html` + `dispatcher.js`,
/// `url-hashes/tentative/support/frame.js`) see them instead of leaking to `top`.
pub(crate) fn hoist_iframe_lexical_decls(body: &str) -> Option<String> {
    let (code_start, insert_pos) = if body.starts_with("with (__scope) { (function() {\n") {
        let start = "with (__scope) { (function() {\n".len();
        let end = body.rfind("\n}).call(this); }")?;
        (start, end)
    } else if body.starts_with("with (__scope) {\n") {
        let start = "with (__scope) {\n".len();
        let marker = "\n}\n;";
        let mut found = None;
        let mut search_from = start;
        while let Some(rel) = body[search_from..].find(marker) {
            let pos = search_from + rel;
            let tail = &body[pos + marker.len()..];
            if tail.is_empty() || tail.starts_with("try{if(typeof ") {
                found = Some(pos);
            }
            search_from = pos + marker.len();
        }
        (start, found?)
    } else {
        return None;
    };
    if insert_pos <= code_start {
        return None;
    }
    let src = &body[code_start..insert_pos];
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut tpl_expr_braces: Vec<usize> = Vec::new();
    let mut prev_was_dot = false;
    let mut decls: Vec<(IframeLexDeclKind, String)> = Vec::new();

    let skip_ws_and_comments = |idx: &mut usize| {
        while *idx < len {
            if bytes[*idx].is_ascii_whitespace() {
                *idx += 1;
            } else if *idx + 1 < len && bytes[*idx] == b'/' && bytes[*idx + 1] == b'/' {
                *idx += 2;
                while *idx < len && bytes[*idx] != b'\n' {
                    *idx += 1;
                }
            } else if *idx + 1 < len && bytes[*idx] == b'/' && bytes[*idx + 1] == b'*' {
                *idx += 2;
                while *idx + 1 < len && !(bytes[*idx] == b'*' && bytes[*idx + 1] == b'/') {
                    *idx += 1;
                }
                if *idx + 1 < len {
                    *idx += 2;
                }
            } else {
                break;
            }
        }
    };

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                if i + 1 < len {
                    i += 2;
                }
                continue;
            }
        }
        if b == b'\'' || b == b'"' {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            prev_was_dot = false;
            continue;
        }
        if b == b'`' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                    tpl_expr_braces.push(brace_depth);
                    brace_depth += 1;
                    i += 2;
                    break;
                } else if bytes[i] == b'`' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            prev_was_dot = false;
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            i += 1;
            if tpl_expr_braces.last().copied() == Some(brace_depth) {
                tpl_expr_braces.pop();
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                        tpl_expr_braces.push(brace_depth);
                        brace_depth += 1;
                        i += 2;
                        break;
                    } else if bytes[i] == b'`' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            prev_was_dot = false;
            continue;
        }
        match b {
            b'{' => {
                brace_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
                prev_was_dot = false;
                continue;
            }
            b'.' => {
                prev_was_dot = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        if is_js_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_js_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];
            if !prev_was_dot && brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                let kind_opt = match ident {
                    "class" => Some(IframeLexDeclKind::Class),
                    "const" => Some(IframeLexDeclKind::Const),
                    "let" => Some(IframeLexDeclKind::Let),
                    _ => None,
                };
                if let Some(kind) = kind_opt {
                    let mut j = i;
                    skip_ws_and_comments(&mut j);
                    if j < len && is_js_ident_start(bytes[j]) {
                        let ns = j;
                        j += 1;
                        while j < len && is_js_ident_cont(bytes[j]) {
                            j += 1;
                        }
                        let name = &src[ns..j];
                        if !is_iframe_hoist_reserved(name)
                            && !decls.iter().any(|(_, existing)| existing == name)
                        {
                            decls.push((kind, name.to_string()));
                        }
                    }
                } else if ident == "async" || ident == "function" {
                    let mut j = i;
                    let ok_fn = if ident == "async" {
                        skip_ws_and_comments(&mut j);
                        if j + 8 <= len
                            && &src[j..j + 8] == "function"
                            && (j + 8 == len || !is_js_ident_cont(bytes[j + 8]))
                        {
                            j += 8;
                            skip_ws_and_comments(&mut j);
                            if j < len && bytes[j] == b'*' {
                                j += 1;
                                skip_ws_and_comments(&mut j);
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        skip_ws_and_comments(&mut j);
                        if j < len && bytes[j] == b'*' {
                            j += 1;
                            skip_ws_and_comments(&mut j);
                            true
                        } else {
                            false
                        }
                    };
                    if ok_fn && j < len && is_js_ident_start(bytes[j]) {
                        let ns = j;
                        j += 1;
                        while j < len && is_js_ident_cont(bytes[j]) {
                            j += 1;
                        }
                        let name = &src[ns..j];
                        if !is_iframe_hoist_reserved(name)
                            && !decls.iter().any(|(_, existing)| existing == name)
                        {
                            decls.push((IframeLexDeclKind::Class, name.to_string()));
                        }
                    }
                }
            }
            prev_was_dot = false;
            continue;
        }
        prev_was_dot = false;
        i += 1;
    }

    if decls.is_empty() {
        return None;
    }
    let mut patch = String::with_capacity(decls.len() * 96 + 8);
    patch.push_str("\n;");
    for (kind, name) in decls {
        match kind {
            IframeLexDeclKind::Class => {
                patch.push_str("try{if(typeof ");
                patch.push_str(&name);
                patch.push_str("==='function')__win.");
                patch.push_str(&name);
                patch.push('=');
                patch.push_str(&name);
                patch.push_str(";}catch(_){}");
            }
            IframeLexDeclKind::Const => {
                patch.push_str("try{if(!Object.prototype.hasOwnProperty.call(__win,'");
                patch.push_str(&name);
                patch.push_str("')){Object.defineProperty(__win,'");
                patch.push_str(&name);
                patch.push_str("',{configurable:true,enumerable:true,get:function(){return ");
                patch.push_str(&name);
                patch.push_str(";}});}}catch(_){}");
            }
            IframeLexDeclKind::Let => {
                patch.push_str("try{if(!Object.prototype.hasOwnProperty.call(__win,'");
                patch.push_str(&name);
                patch.push_str("')){Object.defineProperty(__win,'");
                patch.push_str(&name);
                patch.push_str("',{configurable:true,enumerable:true,get:function(){return ");
                patch.push_str(&name);
                patch.push_str(";},set:function(v){");
                patch.push_str(&name);
                patch.push_str("=v;}});}}catch(_){}");
            }
        }
    }
    let mut out = String::with_capacity(body.len() + patch.len());
    out.push_str(&body[..insert_pos]);
    out.push_str(&patch);
    out.push_str(&body[insert_pos..]);
    Some(out)
}

/// Additional per-page CSP3 DOM & style/redirect hooks installed alongside
/// `OPS_FETCH_HOOK_JS` in `ensure_ops_fetch_hooked`:
/// - Raw-HTML `<meta http-equiv="Content-Security-Policy">` parser for iframes
/// - `_elementSheet` hiding for CSP-blocked `<style>` elements
/// - `op_csp_allows_inline` style targeting + exact HTML line/col propagation
/// - `Element.prototype.setAttribute` target propagation for `on*` and `style`
/// - Adopted/parser `[style]`, `<link rel="stylesheet">`, `<object>`/`<embed>` enforcement
/// - `op_fetch_url_sync` post-redirect `connect-src` enforcement
pub(super) const EXTRA_CSP_DOM_HOOK_JS: &str = r#"
const ops = globalThis._OPS;
if (!ops || globalThis.__ditingExtraCspDomHooked) return;
Object.defineProperty(globalThis, '__ditingExtraCspDomHooked', { value: true, configurable: true });

function decodeHtmlAttrEntities(s) {
  return String(s || '')
    .replace(/&#x([0-9a-fA-F]+);/g, (_, h) => String.fromCodePoint(parseInt(h, 16)))
    .replace(/&#([0-9]+);/g, (_, d) => String.fromCodePoint(parseInt(d, 10)))
    .replace(/&apos;/gi, "'")
    .replace(/&quot;/gi, '"')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&amp;/gi, '&');
}

function extractRawMetaCsp(html) {
  const out = [];
  if (!html || typeof html !== 'string') return out;
  const cleaned = html.replace(/<!--[\s\S]*?-->/g, '');
  const tagRe = /<meta\b([^>]*?)\/?>/gi;
  let m;
  while ((m = tagRe.exec(cleaned)) !== null) {
    const attrs = m[1] || '';
    const heMatch = /\bhttp-equiv\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/i.exec(attrs);
    if (!heMatch) continue;
    const he = decodeHtmlAttrEntities(heMatch[1] ?? heMatch[2] ?? heMatch[3] ?? '').trim().toLowerCase();
    if (he !== 'content-security-policy') continue;
    const cMatch = /\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/i.exec(attrs);
    if (!cMatch) continue;
    const content = decodeHtmlAttrEntities(cMatch[1] ?? cMatch[2] ?? cMatch[3] ?? '').trim();
    if (content) out.push(content);
  }
  return out;
}
Object.defineProperty(globalThis, '__diting_parseRawMetaCsp', { value: extractRawMetaCsp, configurable: true });

function hasDocCsp() {
  if (typeof ops.op_csp_get_serialized === 'function' && ops.op_csp_get_serialized()) return true;
  return false;
}

// 1. Hide CSP-blocked inline `<style>` elements from `document.styleSheets`.
if (typeof globalThis._elementSheet === 'function' && !globalThis._elementSheet.__ditingCspWrapped) {
  const origElemSheet = globalThis._elementSheet;
  const wrappedElemSheet = function _elementSheet(el) {
    if (el && el._ditingCspBlockedStyle) return null;
    return origElemSheet.apply(this, arguments);
  };
  wrappedElemSheet.__ditingCspWrapped = true;
  globalThis._elementSheet = wrappedElemSheet;
}

// 2. Wrap `ops.op_csp_allows_inline` so `<style>` / `<script>` checks from
//    `cb_style_load_timer` / `script_prep_d1l` propagate target element, exact HTML
//    line/col, and mark blocked `<style>` sheets (without double-reporting swept styles).
let origAllowsInlineRef = null;
const sweptStyleResults = new Map();
if (typeof ops.op_csp_allows_inline === 'function' && !ops.op_csp_allows_inline.__ditingCspWrapped) {
  const origAllowsInline = ops.op_csp_allows_inline.bind(ops);
  origAllowsInlineRef = origAllowsInline;
  const wrappedAllowsInline = function op_csp_allows_inline(kind, nonce, source) {
    if (kind === 'style') {
      const srcStr = String(source || '');
      const q = sweptStyleResults.get(srcStr);
      if (q && q.length > 0) {
        const prevOk = q.shift();
        if (q.length === 0) sweptStyleResults.delete(srcStr);
        return prevOk;
      }
    }
    let matched = null;
    const srcStr = String(source || '');
    if ((kind === 'style' || kind === 'script') && globalThis.document && typeof document.querySelectorAll === 'function') {
      try {
        const flag = kind === 'style' ? '_ditingStyleCspChecked' : '_ditingInlineScriptCspChecked';
        const els = document.querySelectorAll(kind);
        for (let i = 0; i < els.length; i++) {
          const el = els[i];
          if (el[flag]) continue;
          if (String(el.textContent || '') === srcStr) { matched = el; break; }
        }
        if (!matched && kind === 'style') {
          for (let i = 0; i < els.length; i++) {
            if (!els[i][flag]) { matched = els[i]; break; }
          }
        }
      } catch (_) {}
    }
    const effKind = (kind === 'script' && matched && matched._ditingNonParserScript)
      ? 'script-dynamic-inline'
      : kind;
    const ok = origAllowsInline(effKind, nonce, source);
    if (matched) {
      try {
        const flag = kind === 'style' ? '_ditingStyleCspChecked' : '_ditingInlineScriptCspChecked';
        matched[flag] = true;
        if (kind === 'style' && !ok) matched._ditingCspBlockedStyle = true;
        globalThis.__diting_nextSpvTarget = matched;
        if (kind === 'style') {
          const posMap = globalThis.__diting_parserStylePos;
          if (posMap && matched._nid && posMap[matched._nid]) {
            globalThis.__diting_nextSpvLoc = posMap[matched._nid];
          }
        }
      } catch (_) {}
    }
    return ok;
  };
  wrappedAllowsInline.__ditingCspWrapped = true;
  ops.op_csp_allows_inline = wrappedAllowsInline;
}

const checkedStyleUrls = new Set();
if (typeof ops.op_csp_allows_url === 'function' && !ops.op_csp_allows_url.__ditingCspWrapped) {
  const origAllowsUrl = ops.op_csp_allows_url.bind(ops);
  const wrappedAllowsUrl = function op_csp_allows_url(kind, url, extra) {
    if (kind === 'style' && url) checkedStyleUrls.add(String(url));
    return origAllowsUrl(kind, url, extra);
  };
  wrappedAllowsUrl.__ditingCspWrapped = true;
  ops.op_csp_allows_url = wrappedAllowsUrl;
}

// 3. Track `style-attr` denials & suppress duplicate `script-attr` checks on click
//    after `setAttribute("on*", ...)` already enforced CSP at the exact setAttribute callsite.
//    Also track CSSOM style mutations (`cssText`/`setProperty`/`removeProperty`) which must
//    NOT trigger `style-attr` CSP violations.
let cssomStyleDepth = 0;
const cssDeclProto = globalThis.CSSStyleDeclaration && CSSStyleDeclaration.prototype;
if (cssDeclProto && !cssDeclProto.__ditingCspCssomWrapped) {
  Object.defineProperty(cssDeclProto, '__ditingCspCssomWrapped', { value: true, configurable: true });
  const ctDesc = Object.getOwnPropertyDescriptor(cssDeclProto, 'cssText');
  if (ctDesc && typeof ctDesc.set === 'function') {
    const origSet = ctDesc.set;
    Object.defineProperty(cssDeclProto, 'cssText', {
      get: ctDesc.get,
      set(v) { cssomStyleDepth++; try { return origSet.call(this, v); } finally { cssomStyleDepth--; } },
      enumerable: ctDesc.enumerable, configurable: ctDesc.configurable,
    });
  }
  for (const m of ['setProperty', 'removeProperty']) {
    if (typeof cssDeclProto[m] === 'function') {
      const om = cssDeclProto[m];
      const wm = function() { cssomStyleDepth++; try { return om.apply(this, arguments); } finally { cssomStyleDepth--; } };
      try { Object.defineProperty(wm, 'name', { value: m, configurable: true }); } catch (_) {}
      cssDeclProto[m] = wm;
    }
  }
}
let styleAttrCheckDepth = 0;
let lastStyleAttrBlocked = false;
let inSetAttrHandlerCheck = false;
const checkedHandlerSamples = new Map();
if (typeof ops.op_csp_check_element === 'function' && !ops.op_csp_check_element.__ditingCspWrapped) {
  const origCheckEl = ops.op_csp_check_element.bind(ops);
  const wrappedCheckEl = function op_csp_check_element(kind, url, extra) {
    if (kind === 'style-attr' && cssomStyleDepth > 0) return true;
    if (kind === 'script-attr' && !inSetAttrHandlerCheck) {
      let sample = String(extra || '');
      if (sample.startsWith('\0')) {
        const parts = sample.split('\0');
        if (parts.length >= 5) sample = parts.slice(4).join('\0');
      }
      const prev = checkedHandlerSamples.get(sample);
      if (prev !== undefined) return prev;
    }
    const ok = origCheckEl(kind, url, extra);
    if (kind === 'style-attr' && styleAttrCheckDepth > 0 && !ok) {
      lastStyleAttrBlocked = true;
    }
    return ok;
  };
  wrappedCheckEl.__ditingCspWrapped = true;
  ops.op_csp_check_element = wrappedCheckEl;
}

const origSetAttr = globalThis.Element && Element.prototype && Element.prototype.setAttribute;
if (typeof origSetAttr === 'function' && !origSetAttr.__ditingCspWrapped) {
  const wrappedSetAttr = function setAttribute(name, value) {
    const low = String(name || '').toLowerCase();
    const isStyle = low === 'style';
    if (isStyle && cssomStyleDepth > 0) return origSetAttr.apply(this, arguments);
    const isHandler = low.length > 2 && low.startsWith('on') && this && (low in this);
    if ((isStyle || isHandler) && this && typeof this === 'object') {
      const prevTgt = globalThis.__diting_nextSpvTarget;
      globalThis.__diting_nextSpvTarget = this;
      if (isHandler && hasDocCsp() && (!this.ownerDocument || this.ownerDocument === globalThis.document)) {
        const valStr = String(value);
        inSetAttrHandlerCheck = true;
        try {
          if (typeof globalThis.__diting_checkElementCsp === 'function') {
            const ok = !!globalThis.__diting_checkElementCsp('script-attr', '', valStr);
            if (!ok) checkedHandlerSamples.set(valStr, false);
          } else if (typeof ops.op_csp_check_element === 'function') {
            const ok = !!ops.op_csp_check_element('script-attr', '', valStr);
            if (!ok) checkedHandlerSamples.set(valStr, false);
            if (typeof globalThis.__diting_flushCspViolations === 'function') {
              globalThis.__diting_flushCspViolations(this);
            }
          }
        } catch (_) {} finally {
          inSetAttrHandlerCheck = false;
        }
      }
      if (isStyle) {
        styleAttrCheckDepth++;
        lastStyleAttrBlocked = false;
      }
      try {
        const res = origSetAttr.apply(this, arguments);
        if (isStyle) {
          this._ditingStyleAttrChecked = true;
          if (lastStyleAttrBlocked) {
            try { origSetAttr.call(this, 'style', ''); } catch (_) {}
          }
        }
        return res;
      } finally {
        if (isStyle) {
          styleAttrCheckDepth--;
          lastStyleAttrBlocked = false;
        }
        globalThis.__diting_nextSpvTarget = prevTgt;
      }
    }
    return origSetAttr.apply(this, arguments);
  };
  wrappedSetAttr.__ditingCspWrapped = true;
  try { Element.prototype.setAttribute = wrappedSetAttr; } catch (_) {}
}

function checkStyleAttrOnEl(el, fromParser) {
  if (!el || el._ditingStyleAttrChecked || !hasDocCsp()) return;
  if (el.ownerDocument && el.ownerDocument !== globalThis.document) return;
  if (fromParser) {
    const parserSet = globalThis.__diting_parserStyledNids;
    if (parserSet && typeof el._nid === 'number' && !parserSet.has(el._nid)) return;
    if (el === globalThis.document.documentElement) {
      const metas = document.querySelectorAll('meta[http-equiv]');
      let mc = '';
      for (let i = 0; i < metas.length; i++) {
        const he = String(metas[i].getAttribute('http-equiv') || '').trim().toLowerCase();
        if (he === 'content-security-policy') {
          const c = String(metas[i].getAttribute('content') || '').trim();
          if (c) mc = mc ? (mc + ', ' + c) : c;
        }
      }
      let serCsp = '';
      if (typeof ops.op_csp_get_serialized === 'function') {
        const rawSer = String(ops.op_csp_get_serialized() || '').trim();
        if (rawSer) {
          try { serCsp = String(JSON.parse(rawSer).csp || '').trim(); } catch (_) { serCsp = rawSer; }
        }
      }
      if (mc && serCsp === mc) {
        el._ditingStyleAttrChecked = true;
        return;
      }
    }
  }
  const sv = el.getAttribute && el.getAttribute('style');
  if (!sv) return;
  el._ditingStyleAttrChecked = true;
  globalThis.__diting_nextSpvTarget = el;
  let ok = true;
  try {
    ok = !!ops.op_csp_check_element('style-attr', '', sv);
    if (typeof globalThis.__diting_flushCspViolations === 'function') {
      globalThis.__diting_flushCspViolations(el);
    }
  } catch (_) {}
  globalThis.__diting_nextSpvTarget = undefined;
  if (!ok && typeof origSetAttr === 'function') {
    try { origSetAttr.call(el, 'style', ''); } catch (_) {}
  }
}

function checkObjectOrEmbedEl(el) {
  if (!el || el._ditingObjCspChecked || !hasDocCsp()) return;
  if (el.ownerDocument && el.ownerDocument !== globalThis.document) return;
  const tag = String(el.localName || el.tagName || '').toLowerCase();
  if (tag !== 'object' && tag !== 'embed') return;
  el._ditingObjCspChecked = true;
  const raw = String((el.getAttribute && el.getAttribute(tag === 'object' ? 'data' : 'src')) || '').trim();
  if (!raw) {
    try {
      ops.op_csp_check_element('object-no-url', '', '');
      if (typeof globalThis.__diting_flushCspViolations === 'function') {
        globalThis.__diting_flushCspViolations(el);
      }
    } catch (_) {}
    return;
  }
  let absUrl = raw;
  try { absUrl = new URL(raw, (document && document.baseURI) || location.href).href; } catch (_) {}
  if (!/^https?:/i.test(absUrl)) return;
  el._ditingRtBooted = true;
  let ok = true;
  try {
    ok = !!ops.op_csp_check_element('object', absUrl, '');
    if (typeof globalThis.__diting_flushCspViolations === 'function') {
      globalThis.__diting_flushCspViolations(el);
    }
  } catch (_) {}
  if (!ok) return;
  const origOp = globalThis.__diting_origOpFetch;
  if (typeof origOp === 'function') {
    const orig = (globalThis.location && globalThis.location.origin) || '';
    Promise.resolve(origOp(absUrl, 'GET', '{}', '', orig, 'no-cors', 'same-origin', '\0about:client')).then(rawResp => {
      if (typeof rawResp !== 'string' || !rawResp) return;
      try {
        const parsed = JSON.parse(rawResp);
        const fin = (parsed && (parsed.final_url || parsed.url)) || '';
        if (parsed && parsed.redirected && fin && fin !== absUrl) {
          ops.op_csp_check_element('object:redirect', fin, '__orig_url__' + absUrl);
          if (typeof globalThis.__diting_flushCspViolations === 'function') {
            globalThis.__diting_flushCspViolations(el);
          }
        }
      } catch (_) {}
    }).catch(() => {});
  }
}

function scanInsertedSubtreeForCsp(node) {
  if (!node || typeof node !== 'object' || !hasDocCsp()) return;
  const nt = node.nodeType;
  if (nt !== 1 && nt !== 11) return;
  if (nt === 1) {
    if (node.ownerDocument && node.ownerDocument !== globalThis.document) return;
    if (node._ditingClonedCssom) {
      node._ditingStyleAttrChecked = true;
    } else if (node.hasAttribute && node.hasAttribute('style')) {
      checkStyleAttrOnEl(node, false);
    }
    const tag = String(node.localName || node.tagName || '').toLowerCase();
    if (tag === 'object' || tag === 'embed') checkObjectOrEmbedEl(node);
  }
  if (typeof node.querySelectorAll === 'function') {
    const styled = node.querySelectorAll('[style]');
    for (let i = 0; i < styled.length; i++) {
      if (!styled[i]._ditingClonedCssom) checkStyleAttrOnEl(styled[i], false);
    }
    const objs = node.querySelectorAll('object, embed');
    for (let i = 0; i < objs.length; i++) checkObjectOrEmbedEl(objs[i]);
  }
}

const origCloneNode = globalThis.Node && Node.prototype && Node.prototype.cloneNode;
if (typeof origCloneNode === 'function' && !origCloneNode.__ditingCspCloneWrapped) {
  const wrappedCloneNode = function cloneNode(deep) {
    const cloned = origCloneNode.apply(this, arguments);
    try {
      if (cloned && cloned.nodeType === 1 && this && this._ditingStyleAttrChecked) {
        cloned._ditingClonedCssom = true;
        cloned._ditingStyleAttrChecked = true;
      } else if (cloned && cloned.nodeType === 1 && this && this.ownerDocument === globalThis.document) {
        const ps = globalThis.__diting_parserStyledNids;
        if (ps && typeof this._nid === 'number' && !ps.has(this._nid)) {
          cloned._ditingClonedCssom = true;
          cloned._ditingStyleAttrChecked = true;
        }
      }
    } catch (_) {}
    return cloned;
  };
  wrappedCloneNode.__ditingCspCloneWrapped = true;
  try { Node.prototype.cloneNode = wrappedCloneNode; } catch (_) {}
}

function handlePrefetchLinkEl(el) {
  if (!el || el._ditingPrefetchHandled) return;
  if (el.ownerDocument && el.ownerDocument !== globalThis.document) return;
  const tag = String(el.localName || el.tagName || '').toLowerCase();
  if (tag !== 'link') return;
  const rel = String((el.getAttribute && el.getAttribute('rel')) || '').toLowerCase().split(/\s+/);
  if (!rel.includes('prefetch')) return;
  const href = String((el.getAttribute && el.getAttribute('href')) || '').trim();
  if (!href) return;
  el._ditingPrefetchHandled = true;
  let absUrl = href;
  try { absUrl = new URL(href, (document && document.baseURI) || location.href).href; } catch (_) {}
  if (!/^https?:/i.test(absUrl)) return;
  const t0 = Math.max((globalThis.performance && typeof performance.now === 'function') ? performance.now() : 1, 1);
  let allowed = true;
  if (hasDocCsp() && typeof ops.op_csp_check_element === 'function') {
    try {
      allowed = !!ops.op_csp_check_element('prefetch', absUrl, '');
      if (typeof globalThis.__diting_flushCspViolations === 'function') {
        globalThis.__diting_flushCspViolations(el);
      }
    } catch (_) {}
  }
  if (!allowed) {
    queueMicrotask(() => {
      if (typeof globalThis.__recordFetchTiming === 'function') {
        try { globalThis.__recordFetchTiming(t0, absUrl, 'link', null, { requestStart: 0 }); } catch (_) {}
      }
      try { el.dispatchEvent(new Event('error')); } catch (_) {}
    });
    return;
  }
  const origOp = globalThis.__diting_origOpFetch || (ops && ops.op_fetch_url && ops.op_fetch_url.bind(ops));
  if (typeof origOp === 'function') {
    const orig = (globalThis.location && globalThis.location.origin) || '';
    const mode = el.hasAttribute && el.hasAttribute('crossorigin') ? 'cors' : 'no-cors';
    Promise.resolve(origOp(absUrl, 'GET', '{}', '', orig, mode, 'same-origin', '\0about:client')).then(rawResp => {
      let parsed = null;
      try { parsed = typeof rawResp === 'string' && rawResp ? JSON.parse(rawResp) : null; } catch (_) {}
      const ok = parsed && !parsed.blocked && !parsed.corsBlocked && parsed.status >= 200 && parsed.status < 400;
      if (typeof globalThis.__recordFetchTiming === 'function') {
        try { globalThis.__recordFetchTiming(t0, absUrl, 'link', ok ? parsed : null, { requestStart: ok ? t0 : 0 }); } catch (_) {}
      }
      try { el.dispatchEvent(new Event(ok ? 'load' : 'error')); } catch (_) {}
    }).catch(() => {
      if (typeof globalThis.__recordFetchTiming === 'function') {
        try { globalThis.__recordFetchTiming(t0, absUrl, 'link', null, { requestStart: 0 }); } catch (_) {}
      }
      try { el.dispatchEvent(new Event('error')); } catch (_) {}
    });
  }
}

function walkSubtreeForTag(node, lo, hi, fn) {
  if (!node || typeof node !== 'object') return;
  const nt = node.nodeType;
  if (nt !== 1 && nt !== 11) return;
  if (nt === 1) {
    const ln = node.localName || node.tagName;
    if (ln === lo || ln === hi) fn(node);
  }
  let ch = node.firstElementChild;
  if (!ch) return;
  const stack = [ch];
  while (stack.length) {
    const el = stack.pop();
    const ln = el.localName || el.tagName;
    if (ln === lo || ln === hi) fn(el);
    const sib = el.nextElementSibling;
    if (sib) stack.push(sib);
    const fc = el.firstElementChild;
    if (fc) stack.push(fc);
  }
}

function scanPrefetchSubtree(node) {
  walkSubtreeForTag(node, 'link', 'LINK', handlePrefetchLinkEl);
}

function markNonParserScripts(node) {
  walkSubtreeForTag(node, 'script', 'SCRIPT', (el) => {
    el._ditingNonParserScript = true;
  });
}

const tagCache = new WeakMap();

for (const [proto, meth] of [
  [globalThis.Node && Node.prototype, 'appendChild'],
  [globalThis.Node && Node.prototype, 'insertBefore'],
  [globalThis.Element && Element.prototype, 'append'],
  [globalThis.Element && Element.prototype, 'prepend'],
]) {
  if (proto && typeof proto[meth] === 'function' && !proto[meth].__ditingCspScanWrapped) {
    const orig = proto[meth];
    const isSingle = meth === 'appendChild' || meth === 'insertBefore';
    const wrapped = function() {
      const a0 = arguments[0];
      let nt = 0;
      let tag = '';
      let hasKids = false;
      try {
        if (isSingle) {
          if (a0 && typeof a0 === 'object') {
            const cachedTag = tagCache.get(a0);
            if (cachedTag !== undefined) {
              nt = 1;
              tag = cachedTag;
            } else {
              nt = a0.nodeType;
              if (nt === 1) {
                tag = a0.localName || a0.tagName || '';
                tagCache.set(a0, tag);
              }
            }
            if (nt === 1) {
              if (tag === 'script' || tag === 'SCRIPT') a0._ditingNonParserScript = true;
              hasKids = a0.firstElementChild !== null;
              if (hasKids) markNonParserScripts(a0);
            } else if (nt === 11) {
              markNonParserScripts(a0);
            }
          }
        } else {
          for (let i = 0; i < arguments.length; i++) markNonParserScripts(arguments[i]);
        }
      } catch (_) {}
      const res = orig.apply(this, arguments);
      try {
        if (isSingle) {
          if (nt === 1) {
            const isLink = tag === 'link' || tag === 'LINK';
            const csp = hasDocCsp();
            if ((csp || isLink || hasKids) && this && (this === globalThis.document || this.isConnected)) {
              if (isLink) handlePrefetchLinkEl(a0);
              if (hasKids) scanPrefetchSubtree(a0);
              if (csp) scanInsertedSubtreeForCsp(a0);
            }
          } else if (nt === 11 && this && (this === globalThis.document || this.isConnected)) {
            scanPrefetchSubtree(a0);
            if (hasDocCsp()) scanInsertedSubtreeForCsp(a0);
          }
        } else if (this && (this === globalThis.document || this.isConnected)) {
          const csp = hasDocCsp();
          for (let i = 0; i < arguments.length; i++) {
            scanPrefetchSubtree(arguments[i]);
            if (csp) scanInsertedSubtreeForCsp(arguments[i]);
          }
        }
      } catch (_) {}
      return res;
    };
    try {
      Object.defineProperty(wrapped, 'length', { value: orig.length, configurable: true });
      Object.defineProperty(wrapped, 'name', { value: orig.name || meth, configurable: true });
    } catch (_) {}
    wrapped.__ditingCspScanWrapped = true;
    try { proto[meth] = wrapped; } catch (_) {}
  }
}

// 4. Sync XHR post-redirect `connect-src` enforcement.
if (typeof ops.op_fetch_url_sync === 'function' && !ops.op_fetch_url_sync.__ditingCspWrapped) {
  const origSyncFetch = ops.op_fetch_url_sync.bind(ops);
  const wrappedSyncFetch = function op_fetch_url_sync(url) {
    const raw = origSyncFetch.apply(null, arguments);
    if (typeof raw === 'string' && raw.includes('"redirected":true') && hasDocCsp()) {
      try {
        const parsed = JSON.parse(raw);
        const urlStr = String(url || '');
        const fin = (parsed && (parsed.final_url || parsed.url)) || '';
        if (parsed && parsed.redirected && fin && fin !== urlStr) {
          const ok = ops.op_csp_check_element('connect:redirect', fin, '__orig_url__' + urlStr);
          if (typeof globalThis.__diting_flushCspViolations === 'function') {
            globalThis.__diting_flushCspViolations();
          }
          if (!ok) {
            return JSON.stringify({ blocked: true, status: 0, error: 'Blocked by CSP redirect' });
          }
        }
      } catch (_) {}
    }
    return raw;
  };
  wrappedSyncFetch.__ditingCspWrapped = true;
  ops.op_fetch_url_sync = wrappedSyncFetch;
}

// 5. Parser CSP sweep for `<style>`, `[style]`, `<link rel="stylesheet">`,
//    inline `on*` handlers in markup, and no-URL `<object>`/`<embed>` elements.
function sweepParserCsp(ceiling) {
  if (!hasDocCsp() || !globalThis.document || typeof document.querySelectorAll !== 'function') return;
  const hasCeiling = typeof ceiling === 'number' && ceiling > 0;
  try {
    if (hasCeiling) {
      const styles = document.querySelectorAll('style');
      for (let i = 0; i < styles.length; i++) {
        const st = styles[i];
        if (st._ditingStyleCspChecked) continue;
        if (typeof st._nid === 'number' && st._nid >= ceiling) continue;
        st._ditingStyleCspChecked = true;
        const txt = String(st.textContent || '');
        const nonce = String(st.nonce || (st.getAttribute && st.getAttribute('nonce')) || '');
        const ok = origAllowsInlineRef ? !!origAllowsInlineRef('style', nonce, txt) : true;
        if (!ok) st._ditingCspBlockedStyle = true;
        const q = sweptStyleResults.get(txt) || [];
        q.push(ok);
        sweptStyleResults.set(txt, q);
        const pos = globalThis.__diting_parserStylePos && st._nid && globalThis.__diting_parserStylePos[st._nid];
        if (typeof globalThis.__diting_flushCspViolations === 'function') {
          globalThis.__diting_flushCspViolations(st, pos ? pos[0] : 0, pos ? pos[1] : 0);
        }
      }
      const all = document.querySelectorAll('*');
      for (let i = 0; i < all.length; i++) {
        const el = all[i];
        if (typeof el._nid === 'number' && el._nid >= ceiling) continue;
        if (el._ditingMarkupHandlerChecked) continue;
        const attrs = el.attributes;
        if (!attrs || !attrs.length) continue;
        for (let j = 0; j < attrs.length; j++) {
          const an = String(attrs[j].name || '').toLowerCase();
          if (an.length > 2 && an.startsWith('on') && (an in el)) {
            el._ditingMarkupHandlerChecked = true;
            const av = String(attrs[j].value || '');
            ops.op_csp_check_element('script-attr', '', av);
            if (typeof globalThis.__diting_flushCspViolations === 'function') {
              globalThis.__diting_flushCspViolations(el);
            }
          }
        }
      }
    }
    const styled = document.querySelectorAll('[style]');
    for (let i = 0; i < styled.length; i++) {
      if (hasCeiling && typeof styled[i]._nid === 'number' && styled[i]._nid >= ceiling) continue;
      checkStyleAttrOnEl(styled[i], true);
    }
    const links = document.querySelectorAll('link[rel]');
    for (let i = 0; i < links.length; i++) {
      const lk = links[i];
      if (lk._ditingLinkCspChecked) continue;
      if (hasCeiling && typeof lk._nid === 'number' && lk._nid >= ceiling) continue;
      const rel = String(lk.getAttribute('rel') || '').toLowerCase().split(/\s+/);
      if (!rel.includes('stylesheet')) continue;
      const href = String(lk.getAttribute('href') || '').trim();
      if (!href) continue;
      lk._ditingLinkCspChecked = true;
      let abs = href;
      try { abs = new URL(href, document.baseURI || location.href).href; } catch (_) {}
      if (checkedStyleUrls.has(abs)) continue;
      checkedStyleUrls.add(abs);
      const nonce = String(lk.nonce || lk.getAttribute('nonce') || '');
      ops.op_csp_check_element('style', abs, nonce);
      if (typeof globalThis.__diting_flushCspViolations === 'function') {
        globalThis.__diting_flushCspViolations(lk);
      }
    }
    if (!hasCeiling) {
      const objs = document.querySelectorAll('object, embed');
      for (let i = 0; i < objs.length; i++) {
        const el = objs[i];
        const tag = String(el.localName || el.tagName || '').toLowerCase();
        const raw = String((el.getAttribute && el.getAttribute(tag === 'object' ? 'data' : 'src')) || '').trim();
        if (!raw) checkObjectOrEmbedEl(el);
      }
    }
  } catch (_) {}
}
Object.defineProperty(globalThis, '__diting_sweepParserCsp', { value: sweepParserCsp, configurable: true });

if (globalThis.document && typeof document.addEventListener === 'function') {
  document.addEventListener('DOMContentLoaded', () => sweepParserCsp(0), { capture: true, once: true });
}
"#;
