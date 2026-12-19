//! Page interaction: the injected state/media scripts, the indexed-state
//! extractor, and the click/input/drag executors (humanized trajectories
//! included). Split from the session module root (ARCHITECTURE.md P2);
//! behavior unchanged.
use std::collections::HashMap;

use serde_json::Value;

use crate::page::Page;

/// Collect playback-relevant sources the engine never fetches (media
/// elements, player iframes), as a JSON array of `{url, tag}`. Relative URLs
/// resolve against the page location; duplicates collapse.
pub(crate) const DOM_MEDIA_SCRIPT: &str = r#"(function(){
    var out = [];
    var seen = {};
    function add(u, tag) {
        if (!u) return;
        try { u = new URL(String(u), location.href).href; } catch (e) { return; }
        if (!seen[u]) { seen[u] = 1; out.push({ url: u, tag: tag }); }
    }
    var els = document.querySelectorAll('video,audio,source,iframe');
    for (var i = 0; i < els.length; i++) {
        var e = els[i];
        add(e.getAttribute('src'), e.tagName.toLowerCase());
    }
    return JSON.stringify(out);
})()"#;

/// Merge DOM-observed candidates into the network-derived media list. A
/// candidate the network log already confirms (same URL ignoring query —
/// players append auth/expiry tokens the markup never carries) is dropped;
/// iframes surface as kind "iframe" (player pages to navigate or sniff
/// inside, not playable URLs themselves); the rest must classify as media
/// or they are dropped. These are candidates, not confirmations — `via`
/// says which side produced each entry.
pub(crate) fn merge_dom_candidates(media: &mut Vec<Value>, dom_json: &str) {
    let dom: Vec<Value> = match serde_json::from_str(dom_json) {
        Ok(v) => v,
        Err(_) => return,
    };
    let bare = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase();
    let confirmed: std::collections::HashSet<String> = media
        .iter()
        .filter_map(|m| m["url"].as_str())
        .map(bare)
        .collect();
    for cand in dom {
        let Some(url) = cand["url"].as_str().map(str::to_string) else {
            continue;
        };
        let tag = cand["tag"].as_str().unwrap_or("").to_string();
        if confirmed.contains(&bare(&url)) {
            continue;
        }
        let kind = if tag == "iframe" {
            "iframe".to_string()
        } else {
            match crate::har::media_kind(&url, None) {
                Some(k) => k.to_string(),
                None => continue,
            }
        };
        media.push(serde_json::json!({
            "url": url,
            "kind": kind,
            "via": "dom",
            "tag": tag,
        }));
    }
}

// ---------------------------------------------------------------------------
// Indexed state extraction
// ---------------------------------------------------------------------------

/// Stable metadata recorded per interactive element ref (`eN`) when `/state`
/// or `/snapshot` runs, used to validate ref integrity and produce actionable
/// stale-ref errors on subsequent clicks/inputs.
#[derive(Clone, Debug)]
pub(crate) struct ElementRefMeta {
    pub nid: u64,
    pub tag: String,
    pub role: String,
    pub name: String,
    pub shadow_path: Vec<String>,
    pub frame_path: Vec<String>,
}

/// JS script that walks the composed DOM (open Shadow DOM + `<slot>` +
/// same-origin `<iframe>`), filters invisible/`inert`/`aria-hidden` elements,
/// redacts password values, assigns sequential indexes, and returns JSON
/// element descriptors plus `_nid` ref metadata.
const STATE_SCRIPT: &str = r#"
(function() {
    var SELECTOR = 'a, button, input, select, textarea, [role="button"], [role="link"], [role="checkbox"], [role="radio"], [role="switch"], [role="tab"], [role="menuitem"], [role="combobox"], [role="textbox"], [onclick], [tabindex]';
    var MAX_STATE_ELEMENTS = 2000;
    var MAX_NEST_DEPTH = 16;

    var clickNids = Object.create(null);
    try {
        var reg = (typeof _eventRegistry === 'undefined') ? null : _eventRegistry;
        if (reg) {
            for (var knid in reg) {
                var rec = reg[knid];
                if (rec && rec.click && rec.click.length) clickNids[knid] = true;
            }
        }
    } catch (e) {}

    function nodeDesc(el) {
        var tag = String(el.tagName || '').toLowerCase();
        if (el.id) return tag + '#' + el.id;
        var nm = el.getAttribute && el.getAttribute('name');
        if (nm) return tag + '[name="' + nm.substring(0, 32) + '"]';
        return tag;
    }

    function getStyle(el) {
        try {
            var doc = el.ownerDocument || document;
            var fn = (doc && doc.defaultView && doc.defaultView.getComputedStyle) || window.getComputedStyle;
            return fn ? fn(el) : null;
        } catch (e) { return null; }
    }

    function isSameOriginFrame(iframeEl, idoc) {
        if (!idoc) return false;
        if (iframeEl.hasAttribute && iframeEl.hasAttribute('srcdoc')) return true;
        var rawSrc = (iframeEl.getAttribute && iframeEl.getAttribute('src') || '').trim();
        if (!rawSrc || rawSrc === 'about:blank' || rawSrc === 'about:srcdoc') return true;
        var childHref = '';
        try { childHref = String(idoc._url || idoc.URL || ''); } catch (e) {}
        if (!childHref || childHref === 'about:blank' || childHref === 'about:srcdoc') {
            try { childHref = new URL(rawSrc, location.href).href; } catch (e) { return false; }
        }
        try {
            var childOrigin = new URL(childHref, location.href).origin;
            var topOrigin = location.origin;
            if (childOrigin === topOrigin && topOrigin !== 'null') return true;
            if (topOrigin === 'null' && (childHref === 'about:blank' || childHref === 'about:srcdoc')) return true;
            return false;
        } catch (e) { return false; }
    }

    function subtreeSuppressed(el, cs) {
        var tag = String(el.tagName || '').toLowerCase();
        if (tag === 'script' || tag === 'style' || tag === 'template' || tag === 'noscript' || tag === 'head') return true;
        if (el.hasAttribute && el.hasAttribute('inert')) return true;
        if (el.hasAttribute && el.hasAttribute('hidden')) {
            var hv = (el.getAttribute('hidden') || '').trim().toLowerCase();
            if (hv !== 'until-found') return true;
        }
        if (tag === 'dialog' && !(el.hasAttribute && el.hasAttribute('open'))) return true;
        if (el.getAttribute) {
            var ah = (el.getAttribute('aria-hidden') || '').trim().toLowerCase();
            if (ah === 'true') return true;
        }
        if (cs && cs.display === 'none') return true;
        return false;
    }

    function isInteractiveEl(el) {
        var tag = String(el.tagName || '').toLowerCase();
        if (tag === 'input' && (el.getAttribute('type') || '').toLowerCase() === 'hidden') return false;
        try {
            if (el.matches && el.matches(SELECTOR)) return true;
        } catch (e) {}
        if (el._nid !== undefined && clickNids[String(el._nid)]) return true;
        return false;
    }

    function isVisiblyInteractive(el, cs, box) {
        if (cs) {
            if (cs.visibility === 'hidden' || cs.visibility === 'collapse') return false;
            if (parseFloat(cs.opacity) === 0 && cs.pointerEvents === 'none') return false;
        }
        if (el.offsetWidth === 0 && el.offsetHeight === 0 && box.width <= 0 && box.height <= 0) return false;
        // Skip visually-clipped 1x1 sr-only decorative traps (not focusable controls).
        if (cs && box.width <= 1 && box.height <= 1) {
            var clipped = cs.overflow === 'hidden'
                || (cs.clipPath && cs.clipPath.indexOf('inset(50%') !== -1)
                || (cs.clip && cs.clip.indexOf('0') !== -1);
            var tag = String(el.tagName || '').toLowerCase();
            if (clipped && (el.getAttribute('tabindex') === '-1' || tag === 'span' || tag === 'div')) {
                return false;
            }
        }
        return true;
    }

    var collected = [];
    var seenEls = new Set();
    var seenRoots = new Set();

    function walkChildren(parent, framePath, shadowPath, ox, oy, depth) {
        if (!parent || collected.length >= MAX_STATE_ELEMENTS) return;
        var kids = parent.children;
        if (!kids) return;
        for (var i = 0; i < kids.length && collected.length < MAX_STATE_ELEMENTS; i++) {
            walkElement(kids[i], framePath, shadowPath, ox, oy, depth);
        }
    }

    function walkRoot(root, framePath, shadowPath, ox, oy, depth) {
        if (!root || depth > MAX_NEST_DEPTH || seenRoots.has(root) || collected.length >= MAX_STATE_ELEMENTS) return;
        seenRoots.add(root);
        if (root.nodeType === 9) {
            var start = root.body || root.documentElement;
            if (start) walkElement(start, framePath, shadowPath, ox, oy, depth);
            return;
        }
        walkChildren(root, framePath, shadowPath, ox, oy, depth);
    }

    function walkElement(el, framePath, shadowPath, ox, oy, depth) {
        if (!el || el.nodeType !== 1 || collected.length >= MAX_STATE_ELEMENTS) return;
        var cs = getStyle(el);
        if (subtreeSuppressed(el, cs)) return;

        var tag = String(el.tagName || '').toLowerCase();
        if (!seenEls.has(el) && isInteractiveEl(el)) {
            var box = el.getBoundingClientRect ? el.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
            if (isVisiblyInteractive(el, cs, box)) {
                seenEls.add(el);
                collected.push({
                    el: el,
                    box: { x: box.x + ox, y: box.y + oy, width: box.width, height: box.height },
                    framePath: framePath,
                    shadowPath: shadowPath
                });
            }
        }

        if (tag === 'iframe' || tag === 'frame') {
            var idoc = null;
            try { idoc = el.contentDocument || el._iframeDoc || null; } catch (e) {}
            if (idoc && isSameOriginFrame(el, idoc) && depth < MAX_NEST_DEPTH) {
                var ir = el.getBoundingClientRect ? el.getBoundingClientRect() : { left: 0, top: 0 };
                var bl = cs ? (parseFloat(cs.borderLeftWidth) || 0) : 0;
                var bt = cs ? (parseFloat(cs.borderTopWidth) || 0) : 0;
                var pl = cs ? (parseFloat(cs.paddingLeft) || 0) : 0;
                var pt = cs ? (parseFloat(cs.paddingTop) || 0) : 0;
                walkRoot(
                    idoc,
                    framePath.concat([nodeDesc(el)]),
                    shadowPath,
                    ox + ir.left + bl + pl,
                    oy + ir.top + bt + pt,
                    depth + 1
                );
            }
            return;
        }

        var sr = null;
        try { sr = el.shadowRoot || null; } catch (e) {}
        if (sr && depth < MAX_NEST_DEPTH) {
            walkRoot(sr, framePath, shadowPath.concat([nodeDesc(el)]), ox, oy, depth + 1);
            return;
        }

        if (tag === 'slot') {
            var assigned = [];
            try {
                if (typeof el.assignedNodes === 'function') {
                    assigned = el.assignedNodes({ flatten: true }) || [];
                }
            } catch (e) {}
            var hasAssignedEl = false;
            for (var s = 0; s < assigned.length && collected.length < MAX_STATE_ELEMENTS; s++) {
                if (assigned[s] && assigned[s].nodeType === 1) {
                    hasAssignedEl = true;
                    walkElement(assigned[s], framePath, shadowPath, ox, oy, depth);
                }
            }
            if (!hasAssignedEl) {
                walkChildren(el, framePath, shadowPath, ox, oy, depth);
            }
            return;
        }

        walkChildren(el, framePath, shadowPath, ox, oy, depth);
    }

    walkRoot(document, [], [], 0, 0, 0);

    function computeRole(el) {
        var explicit = el.getAttribute('role');
        if (explicit) return explicit;
        var tag = el.tagName.toLowerCase();
        if (tag === 'a') return 'link';
        if (tag === 'button') return 'button';
        if (tag === 'select') return 'combobox';
        if (tag === 'textarea') return 'textbox';
        if (tag === 'input') {
            var t = (el.getAttribute('type') || 'text').toLowerCase();
            if (t === 'checkbox') return 'checkbox';
            if (t === 'radio') return 'radio';
            if (t === 'submit' || t === 'button' || t === 'reset' || t === 'image') return 'button';
            if (t === 'file') return 'button';
            if (t === 'range') return 'slider';
            if (t === 'number') return 'spinbutton';
            return 'textbox';
        }
        return 'generic';
    }

    function labelTextFor(el) {
        try {
            var root = (el.getRootNode && el.getRootNode()) || el.ownerDocument || document;
            var labelledBy = el.getAttribute('aria-labelledby');
            if (labelledBy && root && root.getElementById) {
                var parts = labelledBy.trim().split(/\s+/);
                var acc = [];
                for (var i = 0; i < parts.length; i++) {
                    var target = root.getElementById(parts[i]);
                    if (target) {
                        var t = (target.innerText || target.textContent || '').trim();
                        if (t) acc.push(t);
                    }
                }
                if (acc.length) return acc.join(' ').trim();
            }
            if (el.id && root && root.querySelector) {
                var esc = el.id.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
                var lbl = root.querySelector('label[for="' + esc + '"]');
                if (lbl) {
                    var lt = (lbl.innerText || lbl.textContent || '').trim();
                    if (lt) return lt;
                }
            }
            if (el.closest) {
                var wrap = el.closest('label');
                if (wrap) {
                    var wt = (wrap.innerText || wrap.textContent || '').trim();
                    if (wt) return wt;
                }
            }
        } catch (e) {}
        return '';
    }

    function computeName(el, text) {
        var al = el.getAttribute('aria-label');
        if (al) return al.trim().substring(0, 100);
        var lbl = labelTextFor(el);
        if (lbl) return lbl.substring(0, 100);
        var tag = el.tagName.toLowerCase();
        var ph = el.getAttribute('placeholder') || '';
        var title = el.getAttribute('title') || '';
        var alt = el.getAttribute('alt') || '';
        if (tag === 'input') {
            var t = (el.getAttribute('type') || 'text').toLowerCase();
            if (t === 'submit' || t === 'button' || t === 'reset') {
                return (el.getAttribute('value') || text || '').trim().substring(0, 100);
            }
            return (ph || title || el.getAttribute('name') || '').trim().substring(0, 100);
        }
        if (tag === 'img') return (alt || title || '').trim().substring(0, 100);
        return (text || ph || title || '').trim().substring(0, 100);
    }

    var elements = [];
    var indexMap = {};
    var idx = 0;
    for (var i = 0; i < collected.length && idx < MAX_STATE_ELEMENTS; i++) {
        var item = collected[i];
        var el = item.el;
        var box = item.box;
        var text = (el.innerText || '').trim().substring(0, 100);
        var tagLow = el.tagName.toLowerCase();
        var elType = tagLow === 'input' ? (el.getAttribute('type') || 'text').toLowerCase() : '';
        var isPassword = tagLow === 'input' && elType === 'password';
        var role = computeRole(el);
        var name = computeName(el, text);
        var info = {
            index: idx,
            tag: tagLow,
            text: text,
            role: role,
            name: name,
            x: Math.round(box.x), y: Math.round(box.y),
            w: Math.round(box.width), h: Math.round(box.height),
            attrs: {}
        };
        if (item.shadowPath.length > 0) info.shadowPath = item.shadowPath;
        if (item.framePath.length > 0) info.framePath = item.framePath;
        var attrNames = ['id', 'class', 'href', 'type', 'name', 'value',
                         'placeholder', 'aria-label', 'title', 'src', 'alt', 'role'];
        for (var j = 0; j < attrNames.length; j++) {
            var an = attrNames[j];
            if (isPassword && an === 'value') continue;
            var v = el.getAttribute(an);
            if (v !== null) info.attrs[an] = v.length > 512 ? v.substring(0, 512) : v;
        }
        try {
            if (tagLow === 'input' && (elType === 'checkbox' || elType === 'radio')) {
                var isChecked = Boolean(el.checked);
                info.checked = isChecked;
                if (isChecked) info.attrs.checked = 'checked';
            }
            var isDisabled = Boolean(el.disabled)
                || (el.matches && el.matches(':disabled'))
                || (el.getAttribute && el.getAttribute('aria-disabled') === 'true');
            if (isDisabled) {
                info.attrs.disabled = 'disabled';
                info.disabled = true;
            }
            if (tagLow === 'select' && el.selectedIndex >= 0 && el.options && el.options[el.selectedIndex]) {
                var opt = el.options[el.selectedIndex];
                var optVal = opt.getAttribute('value') !== null ? opt.getAttribute('value') : (opt.textContent || '');
                var optText = (opt.label || opt.textContent || optVal || '').trim().substring(0, 80);
                info.attrs.selected = optVal.trim().substring(0, 40);
                if (optText) info.selectedText = optText;
            }
            if (tagLow === 'input' || tagLow === 'textarea' || tagLow === 'select') {
                if (isPassword) {
                    var rawPw = String(el.value || '');
                    info.value = rawPw.length > 0 ? '[redacted]' : '';
                } else {
                    info.value = String(el.value || '').substring(0, 200);
                }
            }
        } catch (e) {}
        if (el._nid !== undefined) {
            indexMap[idx] = el._nid;
        }
        elements.push(info);
        idx++;
    }
    return JSON.stringify({url: location.href, title: document.title,
                           viewport: {w: window.innerWidth, h: window.innerHeight},
                           elements: elements,
                           index_map: indexMap});
})()
"#;

/// Run [`STATE_SCRIPT`], rebuild `element_map` directly from the returned JSON
/// (avoiding page-tamperable `window.__session_element_map` round-trips), and
/// return the parsed JSON. Shared by compact `/state` text and `/snapshot` JSON.
pub(super) fn collect_interactive_raw(
    page: &mut Page,
    element_map: &mut HashMap<usize, ElementRefMeta>,
) -> Result<Value, String> {
    let val = page.evaluate_with_timeout(STATE_SCRIPT, crate::page::INTERACTION_EVAL_TIMEOUT);
    let json_str = match val.as_str() {
        Some(s) => s.to_string(),
        None => return Err("state extraction returned non-string".into()),
    };

    let mut parsed: Value =
        serde_json::from_str(&json_str).map_err(|e| format!("state parse error: {}", e))?;

    element_map.clear();
    let mut nids: HashMap<usize, u64> = HashMap::new();
    if let Some(map_val) = parsed
        .as_object_mut()
        .and_then(|obj| obj.remove("index_map"))
    {
        if let Some(map_obj) = map_val.as_object() {
            for (k, v) in map_obj {
                if let (Ok(idx), Some(nid)) = (k.parse::<usize>(), v.as_u64()) {
                    nids.insert(idx, nid);
                }
            }
        }
    }
    if let Some(elements) = parsed.get("elements").and_then(Value::as_array) {
        for el in elements {
            let Some(idx) = el.get("index").and_then(Value::as_u64).map(|v| v as usize) else {
                continue;
            };
            let Some(&nid) = nids.get(&idx) else {
                continue;
            };
            let str_vec = |key: &str| -> Vec<String> {
                el.get(key)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            element_map.insert(
                idx,
                ElementRefMeta {
                    nid,
                    tag: el
                        .get("tag")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    role: el
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("generic")
                        .to_string(),
                    name: el
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    shadow_path: str_vec("shadowPath"),
                    frame_path: str_vec("framePath"),
                },
            );
        }
    }

    Ok(parsed)
}

fn sanitize_state_inline(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

fn sanitize_state_attr(s: &str) -> String {
    s.replace(['\r', '\n'], " ").replace('"', "&quot;")
}

pub(crate) fn extract_indexed_state(
    page: &mut Page,
    element_map: &mut HashMap<usize, ElementRefMeta>,
) -> Result<String, String> {
    let parsed = collect_interactive_raw(page, element_map)?;

    // Format compact text output.
    let url = sanitize_state_inline(parsed.get("url").and_then(|v| v.as_str()).unwrap_or(""));
    let title = sanitize_state_inline(parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""));
    let mut out = String::new();
    out.push_str(&format!("url={}\n", url));
    out.push_str(&format!("title={}\n", title));
    // Viewport size so the agent can tell which rects are on-screen
    // (scroll down / scroll to element before clicking off-viewport ones).
    if let Some(vp) = parsed.get("viewport") {
        out.push_str(&format!(
            "viewport={}x{}\n\n",
            vp.get("w").and_then(|v| v.as_i64()).unwrap_or(0),
            vp.get("h").and_then(|v| v.as_i64()).unwrap_or(0)
        ));
    } else {
        out.push('\n');
    }

    if let Some(elements) = parsed.get("elements").and_then(|v| v.as_array()) {
        for el in elements {
            let idx = el.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
            let tag = el.get("tag").and_then(|v| v.as_str()).unwrap_or("");
            let text = el.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let attrs = el.get("attrs").and_then(|v| v.as_object());

            let mut attr_parts = Vec::new();
            if let Some(attrs) = attrs {
                for (k, v) in attrs {
                    let vs = sanitize_state_attr(v.as_str().unwrap_or(""));
                    // Truncate long class values. Slice by chars, not bytes —
                    // multi-byte UTF-8 (—, CJK) panics on byte indexing.
                    if k == "class" && vs.chars().count() > 50 {
                        let t: String = vs.chars().take(50).collect();
                        attr_parts.push(format!("{}=\"{}…\"", k, t));
                    } else {
                        attr_parts.push(format!("{}=\"{}\"", k, vs));
                    }
                }
            }
            let attr_str = if attr_parts.is_empty() {
                String::new()
            } else {
                format!(" {}", attr_parts.join(" "))
            };
            // Page-relative rect (viewport coords: y is relative to the
            // current scroll position) — lets the agent "see where it is"
            // before clicking or scrolling.
            let rect = format!(
                " rect=[{},{},{}x{}]",
                el.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("w").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("h").and_then(|v| v.as_i64()).unwrap_or(0)
            );

            if text.is_empty() {
                out.push_str(&format!("[{}] <{}{}{} />\n", idx, tag, attr_str, rect));
            } else {
                let clean_text = sanitize_state_inline(text);
                let display_text = if clean_text.chars().count() > 80 {
                    let t: String = clean_text.chars().take(80).collect();
                    format!("{}…", t)
                } else {
                    clean_text
                };
                out.push_str(&format!(
                    "[{}] <{}{}{}>{}</{}>\n",
                    idx, tag, attr_str, rect, display_text, tag
                ));
            }
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Click / Input by index
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Mouse-event synthesis — the shared builders (moved down from the CDP
// Input face, issue #47): the CDP bridge and session click_xy/drag must
// synthesize identical event chains, so this JS lives in core and the
// face imports it downward (ARCHITECTURE.md §2 R1's allowed direction).
// ---------------------------------------------------------------------------

/// Input-synthesis helpers injected idempotently before the first synthesized
/// event. Upstream obscura-js defines these in bootstrap.rs (#303 isTrusted
/// WeakSet, #324 React value-tracker bypass); diting's bootstrap has not
/// absorbed those yet, so the CDP bridge ships them as a self-contained
/// preload until they land in the engine proper.
///
/// `markTrusted` is the engine's real marker since #60 (event_facade.js
/// publishes it over the lexical _eventState writer): engine-originated
/// input — clicks, hovers, set_files, slider drags — carries
/// isTrusted=true like Chrome's native input pipeline, while page-JS
/// events stay false. The `||` fallback below only arms when this preload
/// somehow runs without the engine bundle (bare harness tests).
/// Wrapped in an IIFE: `Page.evaluate` treats its argument as a single
/// expression unless it starts with var/let/const/if/for/while/return, so the
/// bare multi-statement form parsed as `return (a; b; c)` — a SyntaxError —
/// and every helper stayed undefined, silently killing all mouse input.
pub(crate) const INPUT_HELPERS: &str = r#"(function() {
globalThis.__diting_markTrusted = globalThis.__diting_markTrusted || function(ev) { return ev; };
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
  try { el.dispatchEvent(globalThis.__diting_markTrusted(new Event("input", { bubbles: true }))); } catch (_e) {}
  try { el.dispatchEvent(globalThis.__diting_markTrusted(new Event("change", { bubbles: true }))); } catch (_e) {}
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
    t.dispatchEvent(globalThis.__diting_markTrusted(new Event("input", { bubbles: true })));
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
globalThis.__diting_hitTarget = globalThis.__diting_hitTarget || function(x, y) {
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
    var idoc = el._iframeDoc || null;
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
  for (var n = el; n; n = n.parentNode) {
    if (n._isIframeDocRoot) {
      var doc = n._ownerDoc || null;
      var ifr = doc && doc._iframeEl;
      var win = ifr && (ifr._iframeWin || ifr.contentWindow);
      return (doc && win) ? [doc, win] : null;
    }
  }
  var od = el && el.ownerDocument;
  if (od && od !== document) {
    var ifr2 = od._iframeEl;
    var w = od.defaultView || (ifr2 && (ifr2._iframeWin || ifr2.contentWindow));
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
      var ifr = doc && doc._iframeEl;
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
    globalThis.__diting_inFrameScope(scope, function (win) {
      var ev = globalThis.__diting_markTrusted(kind.indexOf('pointer') === 0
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
  if (globalThis.__diting_setHoverTree) globalThis.__diting_setHoverTree(fireable, nextEl);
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
  if (globalThis.__diting_setActiveTree) globalThis.__diting_setActiveTree(prev, el || null);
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
    var rawFn = globalThis._domRaw || globalThis.__diting_domRaw;
    if (!isFinite(x) || !isFinite(y) || typeof rawFn !== "function") return false;
    var doc = document, win = globalThis, lx = x, ly = y, ivpArg = "";
    var applyHit = function(el, isRoot, winRef, raw) {
      if (!raw || raw === "null") return false;
      var h = typeof raw === "string" ? JSON.parse(raw) : raw;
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
      if (de && de._nid != null) {
        var r0 = rawFn("scrollbar_hit", String(de._nid), lx + "," + ly + "@" + ivpArg);
        if (applyHit(de, true, win, r0)) return true;
      }
      var el = (doc && doc.elementFromPoint) ? doc.elementFromPoint(lx, ly) : null;
      for (var cur = el; cur && cur !== de; cur = cur.parentElement) {
        if (cur._nid != null) {
          var r1 = rawFn("scrollbar_hit", String(cur._nid), lx + "," + ly + "@" + ivpArg);
          if (applyHit(cur, false, win, r1)) return true;
        }
      }
      if (!el || el.localName !== "iframe") break;
      var idoc = el._iframeDoc || null;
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
      win = el._iframeWin || null;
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
  var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget(p0.x, p0.y) : null;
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
      target.dispatchEvent(globalThis.__diting_markTrusted(new PointerEvent(ptrName, {bubbles:true, cancelable:true, composed:true, view:win,
        clientX:st.x, clientY:st.y, button:0, buttons:isEnd?0:1,
        pointerId:st.p.id, pointerType:'touch', isPrimary:st.p.id === primaryId,
        pressure:isEnd?0:(st.p.f || 0.5), width:(st.p.rx || 1)*2, height:(st.p.ry || 1)*2})));
    }
    target.dispatchEvent(globalThis.__diting_markTrusted(new TouchEvent(tName, {bubbles:true, cancelable:true, composed:true, view:win,
      touches: all.map(mk), targetTouches: all.map(mk), changedTouches: changed.map(mk)})));
    if (isEnd && globalThis.__diting_pressActive) globalThis.__diting_pressActive(null);
    // Tap: one finger, never left the slop radius (kTouchSlop = 8), none
    // remaining — Chrome's compat mouse events + click.
    if (kind === 'touchEnd' && tapEligible) {
      var g = changed[0];
      var dx = g.x - g.sx, dy = g.y - g.sy;
      if (dx*dx + dy*dy <= 64) {
        globalThis.__diting_focusTextEntry(target);
        target.dispatchEvent(globalThis.__diting_markTrusted(new MouseEvent('mousedown', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:1, detail:1})));
        target.dispatchEvent(globalThis.__diting_markTrusted(new MouseEvent('mouseup', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:0, detail:1})));
        var click = globalThis.__diting_markTrusted(new MouseEvent('click', {bubbles:true, cancelable:true, view:win, clientX:g.x, clientY:g.y, button:0, buttons:0, detail:1}));
        globalThis.__diting_dispatchTrustedClick(target, click, false);
      }
    }
  });
};
})();
"#;

pub(super) use super::interact_actions::wait;
pub(crate) use super::interact_actions::{
    click_by_index, click_xy, drag_xy, input_by_index, mouse_button_code, mouse_button_mask,
    mouse_down_js, mouse_move_js, mouse_up_js, set_files_by_selector,
};
#[cfg(test)]
pub(super) use super::interact_actions::{humanized_drag_plan, XorShift64};
