//! `Accessibility.*` CDP domain (`enable`, `disable`, `getFullAXTree`,
//! `getRootAXNode`, `getPartialAXTree`, `queryAXTree`).
//!
//! Builds Chrome-shaped `AXNode` trees directly from the live DOM, sharing
//! `globalThis.__diting_cdp_dom` so every `AXNode.backendDOMNodeId` and
//! `AXNode.nodeId` stays stable across DOM mutations and resolves cleanly
//! through `DOM.resolveNode` / `DOM.describeNode` / `DOM.getBoxModel`.

use serde_json::{json, Value};

use super::params::{optional_boolean, optional_integer, optional_string};
use super::runtime::{
    dom_call, dom_preamble, engine_failure, eval_dom_with_helper, side_value, value_of, words,
    Refusal, EITHER, VERDICT,
};
use super::{local_of, ok, page_of_mut, session_msg, side_frames, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

const AX_HELPER_SENTINEL: &str = "__diting_no_ax_helper";

async fn install_ax_helper(engine: &str) -> Result<(), String> {
    let script = format!(
        "Object.defineProperty(globalThis, '__diting_cdp_ax_init', \
         {{ value: ({AX_JS}), writable: true, configurable: true, enumerable: false }}); true"
    );
    let (outcome, _, _, _) = send_command(engine, |reply| SessionCommand::EvalRemote {
        script,
        await_promise: false,
        return_by_value: true,
        timeout_ms: None,
        reply,
    })
    .await
    .map_err(session_msg)?;
    if let Some(exc) = outcome.exception {
        return Err(format!(
            "failed to install CDP AX helper: {}",
            exc.description
        ));
    }
    Ok(())
}

fn ax_preamble(frame_lit: &str) -> String {
    format!(
        "var __ai = globalThis.__diting_cdp_ax_init; \
         if (typeof __ai !== 'function') return {{ {VERDICT}: '{AX_HELPER_SENTINEL}' }}; \
         var ax = __ai(dom, {frame_lit});"
    )
}

async fn eval_ax_with_helper(
    engine: &str,
    script: String,
) -> Result<
    (
        diting::diting_js::runtime::EvalOutcome,
        Vec<(String, String, String)>,
        bool,
    ),
    String,
> {
    let (outcome, calls, write_nav) = eval_dom_with_helper(engine, script.clone()).await?;
    let missing_ax = outcome.exception.is_none()
        && outcome
            .info
            .value
            .as_ref()
            .and_then(|v| v.get(VERDICT))
            .and_then(Value::as_str)
            == Some(AX_HELPER_SENTINEL);
    if !missing_ax {
        return Ok((outcome, calls, write_nav));
    }
    install_ax_helper(engine).await?;
    let (outcome2, mut calls2, write_nav2) = eval_dom_with_helper(engine, script).await?;
    let mut merged = calls;
    merged.append(&mut calls2);
    Ok((outcome2, merged, write_nav || write_nav2))
}

pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "Accessibility.enable"
            | "Accessibility.disable"
            | "Accessibility.getFullAXTree"
            | "Accessibility.getRootAXNode"
            | "Accessibility.getPartialAXTree"
            | "Accessibility.queryAXTree"
    )
}

/// Shared JS Accessibility tree builder. Returns `{ buildTree, buildNode, query }`.
const AX_JS: &str = r"(function(dom, frameId) {
    var SKIP_TAGS = {
        SCRIPT: 1, STYLE: 1, HEAD: 1, META: 1, LINK: 1, TITLE: 1,
        NOSCRIPT: 1, TEMPLATE: 1, BASE: 1, PARAM: 1, SOURCE: 1, TRACK: 1
    };
    var NAME_FROM_CONTENT_ROLES = {
        button: 1, link: 1, heading: 1, checkbox: 1, radio: 1, 'switch': 1,
        tab: 1, menuitem: 1, menuitemcheckbox: 1, menuitemradio: 1, option: 1,
        treeitem: 1, cell: 1, columnheader: 1, rowheader: 1, gridcell: 1,
        tooltip: 1, caption: 1, legend: 1, summary: 1, LabelText: 1
    };
    var LABELABLE = {
        INPUT: 1, TEXTAREA: 1, SELECT: 1, BUTTON: 1, METER: 1, OUTPUT: 1, PROGRESS: 1
    };
    var VALID_ROLES = {
        alert:1, alertdialog:1, application:1, article:1, banner:1, blockquote:1,
        button:1, caption:1, cell:1, checkbox:1, code:1, columnheader:1, combobox:1,
        complementary:1, contentinfo:1, definition:1, deletion:1, dialog:1, directory:1,
        document:1, emphasis:1, feed:1, figure:1, form:1, generic:1, grid:1, gridcell:1,
        group:1, heading:1, img:1, image:1, insertion:1, link:1, list:1, listbox:1,
        listitem:1, log:1, main:1, marquee:1, math:1, menu:1, menubar:1, menuitem:1,
        menuitemcheckbox:1, menuitemradio:1, meter:1, navigation:1, none:1, note:1,
        option:1, paragraph:1, presentation:1, progressbar:1, radio:1, radiogroup:1,
        region:1, row:1, rowgroup:1, rowheader:1, scrollbar:1, search:1, searchbox:1,
        separator:1, slider:1, spinbutton:1, status:1, strong:1, subscript:1,
        superscript:1, 'switch':1, tab:1, table:1, tablist:1, tabpanel:1, term:1,
        textbox:1, time:1, timer:1, toolbar:1, tooltip:1, tree:1, treegrid:1, treeitem:1
    };

    function normAscii(s) {
        return String(s == null ? '' : s).replace(/[ \t\n\r\f]+/g, ' ').replace(/^ +| +$/g, '');
    }

    function getShadow(el) {
        return (el && (el.shadowRoot || el._shadowRoot)) || null;
    }

    function getStyle(el) {
        try { return getComputedStyle(el); } catch (e) { return null; }
    }

    function slotAssigned(slotEl) {
        var root = (typeof slotEl.getRootNode === 'function' ? slotEl.getRootNode() : null);
        var host = root && root.host;
        if (!host) return [];
        var want = slotEl.getAttribute('name') || '';
        var out = [];
        for (var i = 0; i < host.childNodes.length; i++) {
            var c = host.childNodes[i];
            if (c.nodeType === 1) {
                if ((c.getAttribute('slot') || '') === want) out.push(c);
            } else if (c.nodeType === 3 && want === '') {
                out.push(c);
            }
        }
        return out;
    }

    function flatChildren(node) {
        if (!node) return [];
        if (node.nodeType === 9) {
            return node._root ? [node._root] : Array.prototype.slice.call(node.childNodes || []);
        }
        if (node.nodeType === 11) {
            return Array.prototype.slice.call(node.childNodes || []);
        }
        if (node.nodeType !== 1) return [];
        if (node.tagName === 'SLOT') {
            var assigned = slotAssigned(node);
            return assigned.length ? assigned : Array.prototype.slice.call(node.childNodes || []);
        }
        var sr = getShadow(node);
        if (sr) return Array.prototype.slice.call(sr.childNodes || []);
        return Array.prototype.slice.call(node.childNodes || []);
    }

    function flatParent(node) {
        if (!node) return null;
        if (node.nodeType === 11) return node.host || null;
        var p = node.parentNode;
        if (!p) return null;
        if (p.nodeType === 1) {
            var sr = getShadow(p);
            if (sr) {
                var want = (node.nodeType === 1 && node.getAttribute('slot')) || '';
                var slots = sr.querySelectorAll ? sr.querySelectorAll('slot') : [];
                for (var i = 0; i < slots.length; i++) {
                    if ((slots[i].getAttribute('name') || '') === want) return slots[i];
                }
                return null;
            }
        }
        return p;
    }

    function shadowRuleDisplay(el) {
        var root = el && typeof el.getRootNode === 'function' ? el.getRootNode() : null;
        if (!root || root.nodeType !== 11 || !root.querySelectorAll) return '';
        var styles = root.querySelectorAll('style');
        var found = '';
        for (var i = 0; i < styles.length; i++) {
            var sheet = styles[i].sheet;
            if (!sheet || !sheet.cssRules) continue;
            for (var j = 0; j < sheet.cssRules.length; j++) {
                var rule = sheet.cssRules[j];
                if (!rule || !rule.selectorText || !rule.style) continue;
                var d = rule.style.display;
                if (!d) continue;
                try {
                    if (el.matches && el.matches(rule.selectorText)) found = d;
                } catch (e) {}
            }
        }
        return found;
    }

    function isDisplayNoneSelf(el, cs) {
        if (!el || el.nodeType !== 1) return false;
        if (SKIP_TAGS[el.tagName]) return true;
        if (el.tagName === 'OPTION' || el.tagName === 'OPTGROUP') return false;
        if (el.tagName === 'INPUT' && (el.getAttribute('type') || '').toLowerCase() === 'hidden') return true;
        var inlineDisp = el.style && el.style.display;
        if (inlineDisp) return inlineDisp === 'none';
        var srDisp = shadowRuleDisplay(el);
        if (srDisp) return srDisp === 'none';
        var disp = cs && cs.display;
        if (disp === 'none') return true;
        if (el.hasAttribute('hidden') && (el.getAttribute('hidden') || '').toLowerCase() !== 'until-found') {
            if (!disp || disp === 'none') return true;
        }
        return false;
    }

    function isContentVisHidden(el, cs) {
        if (!el || el.nodeType !== 1) return false;
        var disp = (cs && cs.display) || (el.style && el.style.display) || '';
        if (disp === 'contents') return false;
        var inlineCv = el.style && el.style.contentVisibility;
        if (inlineCv === 'visible') return false;
        if (inlineCv === 'hidden') return true;
        if ((el.getAttribute('hidden') || '').toLowerCase() === 'until-found') return true;
        var compCv = cs && cs.contentVisibility;
        if (compCv === 'hidden') return true;
        return false;
    }

    function isInertSelf(el) {
        return !!(el && el.nodeType === 1 && el.hasAttribute && el.hasAttribute('inert'));
    }

    function effectiveVisibility(el, cs, inheritedVis) {
        var inlineVis = el.style && el.style.visibility;
        if (inlineVis === 'visible') return 'visible';
        if (inlineVis === 'hidden' || inlineVis === 'collapse') return 'hidden';
        var compVis = cs && cs.visibility;
        if (compVis === 'hidden' || compVis === 'collapse') return 'hidden';
        if (inheritedVis === 'hidden') return 'hidden';
        return 'visible';
    }

    function computeAncestorState(el) {
        var chain = [];
        var seen = new Set();
        for (var p = flatParent(el); p && p.nodeType !== 9 && chain.length < 512; p = flatParent(p)) {
            if (seen.has(p)) break;
            seen.add(p);
            if (p.nodeType === 1) chain.push(p);
        }
        var vis = 'visible';
        var ariaHidden = false;
        var inert = false;
        var notRendered = false;
        for (var i = chain.length - 1; i >= 0; i--) {
            var a = chain[i];
            var acs = getStyle(a);
            if (isDisplayNoneSelf(a, acs) || isContentVisHidden(a, acs)) notRendered = true;
            if (isInertSelf(a)) inert = true;
            if (a.getAttribute('aria-hidden') === 'true') ariaHidden = true;
            vis = effectiveVisibility(a, acs, vis);
        }
        return { vis: vis, ariaHidden: ariaHidden, inert: inert, notRendered: notRendered };
    }

    function isBlockEl(el, cs) {
        var disp = (cs && cs.display) || '';
        if (disp === 'block' || disp === 'flex' || disp === 'grid' || disp === 'table' ||
            disp === 'table-row' || disp === 'table-cell' || disp === 'table-caption' ||
            disp === 'list-item' || disp === 'flow-root') {
            return true;
        }
        if (disp === 'inline' || disp === 'inline-block' || disp === 'inline-flex' || disp === 'contents') {
            return false;
        }
        var tag = el.tagName;
        return tag === 'DIV' || tag === 'P' || tag === 'LI' || tag === 'UL' || tag === 'OL' ||
               tag === 'SECTION' || tag === 'ARTICLE' || tag === 'HEADER' || tag === 'FOOTER' ||
               tag === 'NAV' || tag === 'MAIN' || tag === 'ASIDE' || tag === 'BLOCKQUOTE' ||
               tag === 'PRE' || tag === 'TABLE' || tag === 'TR' || tag === 'TD' || tag === 'TH' ||
               tag === 'BR' || tag === 'HR' || /^H[1-6]$/.test(tag);
    }

    function hasSectionAncestor(el) {
        for (var p = el.parentElement; p; p = p.parentElement) {
            var t = p.tagName;
            if (t === 'ARTICLE' || t === 'ASIDE' || t === 'MAIN' || t === 'NAV' || t === 'SECTION') return true;
        }
        return false;
    }

    function explicitRole(el) {
        var attr = el.getAttribute && el.getAttribute('role');
        if (!attr) return null;
        var tokens = normAscii(attr).toLowerCase().split(' ');
        for (var i = 0; i < tokens.length; i++) {
            if (VALID_ROLES[tokens[i]]) {
                return tokens[i] === 'img' ? 'image' : tokens[i];
            }
        }
        return null;
    }

    function implicitRole(el) {
        var tag = el.tagName;
        if (tag === 'IFRAME') return 'Iframe';
        if (tag === 'H1' || tag === 'H2' || tag === 'H3' || tag === 'H4' || tag === 'H5' || tag === 'H6') return 'heading';
        if (tag === 'A' || tag === 'AREA') return el.hasAttribute('href') ? 'link' : 'generic';
        if (tag === 'BUTTON') return 'button';
        if (tag === 'SUMMARY') return 'button';
        if (tag === 'TEXTAREA') return 'textbox';
        if (tag === 'INPUT') {
            var tp = (el.getAttribute('type') || 'text').toLowerCase();
            if (tp === 'button' || tp === 'submit' || tp === 'reset' || tp === 'image') return 'button';
            if (tp === 'checkbox') return 'checkbox';
            if (tp === 'radio') return 'radio';
            if (tp === 'range') return 'slider';
            if (tp === 'search') return 'searchbox';
            if (tp === 'number') return 'spinbutton';
            if (tp === 'hidden') return 'none';
            return 'textbox';
        }
        if (tag === 'SELECT') {
            var sz = parseInt(el.getAttribute('size') || '0', 10);
            return (el.hasAttribute('multiple') || sz > 1) ? 'listbox' : 'combobox';
        }
        if (tag === 'OPTION') return 'option';
        if (tag === 'IMG') {
            if (el.getAttribute('alt') === '' && !el.getAttribute('aria-label') && !el.getAttribute('aria-labelledby')) {
                return 'none';
            }
            return 'image';
        }
        if (tag === 'NAV') return 'navigation';
        if (tag === 'MAIN') return 'main';
        if (tag === 'HEADER') return hasSectionAncestor(el) ? 'generic' : 'banner';
        if (tag === 'FOOTER') return hasSectionAncestor(el) ? 'generic' : 'contentinfo';
        if (tag === 'ASIDE') return 'complementary';
        if (tag === 'ARTICLE') return 'article';
        if (tag === 'SEARCH') return 'search';
        if (tag === 'SECTION') {
            return (el.getAttribute('aria-label') || el.getAttribute('aria-labelledby')) ? 'region' : 'generic';
        }
        if (tag === 'FORM') {
            return (el.getAttribute('aria-label') || el.getAttribute('aria-labelledby')) ? 'form' : 'generic';
        }
        if (tag === 'UL' || tag === 'OL' || tag === 'MENU') return 'list';
        if (tag === 'LI') return 'listitem';
        if (tag === 'DL') return 'DescriptionList';
        if (tag === 'DT') return 'term';
        if (tag === 'DD') return 'definition';
        if (tag === 'TABLE') return 'table';
        if (tag === 'THEAD' || tag === 'TBODY' || tag === 'TFOOT') return 'rowgroup';
        if (tag === 'TR') return 'row';
        if (tag === 'TH') return (el.getAttribute('scope') || '').toLowerCase() === 'row' ? 'rowheader' : 'columnheader';
        if (tag === 'TD') return 'cell';
        if (tag === 'DIALOG') return 'dialog';
        if (tag === 'HR') return 'separator';
        if (tag === 'PROGRESS') return 'progressbar';
        if (tag === 'METER') return 'meter';
        if (tag === 'P') return 'paragraph';
        if (tag === 'BLOCKQUOTE') return 'blockquote';
        if (tag === 'LABEL') return 'LabelText';
        if (tag === 'FIELDSET') return 'group';
        if (tag === 'LEGEND') return 'legend';
        if (tag === 'FIGURE') return 'figure';
        if (tag === 'FIGCAPTION') return 'figcaption';
        if (tag === 'OUTPUT') return 'status';
        if (tag === 'MATH') return 'math';
        if (tag === 'SVG' || tag === 'svg') return 'image';
        return 'generic';
    }

    var MAX_AX_NODES = 16384;
    var MAX_AX_DEPTH = 256;
    var MAX_ID_REFS = 64;
    var MAX_TEXT_DEPTH = 128;
    var MAX_TEXT_NODES = 4096;
    var MAX_TEXT_LEN = 65536;

    function newTextBudget() {
        return { nodes: 0 };
    }

    function appendPiece(acc, text, padBefore, padAfter) {
        if (acc.text.length >= MAX_TEXT_LEN) return;
        if (!text) {
            if (padBefore && acc.text && !/[ \t\n\r\f]$/.test(acc.text)) acc.needSpace = true;
            return;
        }
        if ((padBefore || acc.needSpace) && acc.text && !/[ \t\n\r\f]$/.test(acc.text) && !/^[ \t\n\r\f]/.test(text)) {
            acc.text += ' ';
        }
        var rem = MAX_TEXT_LEN - acc.text.length;
        acc.text += (text.length > rem) ? text.slice(0, rem) : text;
        acc.needSpace = !!padAfter;
    }

    function resolveByIds(el, attr, outerRoot, consumedText, budget) {
        var ids = el.getAttribute && el.getAttribute(attr);
        if (!ids) return '';
        var b = budget || newTextBudget();
        var root = (typeof el.getRootNode === 'function' ? el.getRootNode() : document) || document;
        var list = normAscii(ids).split(' ');
        var limit = Math.min(list.length, MAX_ID_REFS);
        var parts = [];
        var totalLen = 0;
        for (var i = 0; i < limit; i++) {
            if (b.nodes >= MAX_TEXT_NODES || totalLen >= MAX_TEXT_LEN) break;
            if (!list[i]) continue;
            var target = (root.getElementById ? root.getElementById(list[i]) : null) || document.getElementById(list[i]);
            if (target) {
                var t = normAscii(textAlt(target, true, true, new Set(), 'visible', outerRoot, consumedText, 0, b));
                if (t) {
                    parts.push(t);
                    totalLen += t.length + 1;
                }
            }
        }
        return parts.join(' ');
    }

    function textFromDescendants(el, inLabelledBy, includeHidden, visited, inheritedVis, outerRoot, consumedText, unrendered, depth, budget) {
        var d = depth || 0;
        var b = budget || newTextBudget();
        if (d >= MAX_TEXT_DEPTH || b.nodes >= MAX_TEXT_NODES) return '';
        var kids = flatChildren(el);
        var acc = { text: '', needSpace: false };
        var isUnrendered = !!(unrendered || (includeHidden && el.nodeType === 1 && isDisplayNoneSelf(el, getStyle(el))));
        for (var i = 0; i < kids.length; i++) {
            if (b.nodes >= MAX_TEXT_NODES || acc.text.length >= MAX_TEXT_LEN) break;
            b.nodes++;
            var c = kids[i];
            if (c.nodeType === 3) {
                if (!inLabelledBy && consumedText && consumedText.has(c)) continue;
                if (!includeHidden && inheritedVis === 'hidden') continue;
                if (inLabelledBy && consumedText && outerRoot && outerRoot.contains && outerRoot.contains(c)) {
                    consumedText.add(c);
                }
                var tv = c.nodeValue || '';
                if (tv) appendPiece(acc, tv, false, false);
                continue;
            }
            if (c.nodeType !== 1) continue;
            if (SKIP_TAGS[c.tagName]) continue;
            if (c.tagName === 'SLOT') {
                var scs = getStyle(c);
                var svis = effectiveVisibility(c, scs, inheritedVis);
                var st = textFromDescendants(c, inLabelledBy, includeHidden, visited, svis, outerRoot, consumedText, isUnrendered, d + 1, b);
                if (st) appendPiece(acc, st, false, false);
                continue;
            }
            var cs = getStyle(c);
            if (!includeHidden) {
                if (isDisplayNoneSelf(c, cs) || isInertSelf(c) || c.getAttribute('aria-hidden') === 'true') {
                    continue;
                }
            }
            var blk = isUnrendered || isBlockEl(c, cs);
            var cvis = includeHidden ? 'visible' : effectiveVisibility(c, cs, inheritedVis);
            var cvHidden = !includeHidden && isContentVisHidden(c, cs);
            if (visited && visited.has(c)) continue;

            if (cvis === 'hidden') {
                if (!cvHidden) {
                    var subVis = textFromDescendants(c, inLabelledBy, false, visited, 'hidden', outerRoot, consumedText, isUnrendered, d + 1, b);
                    if (subVis) appendPiece(acc, subVis, true, true);
                }
                continue;
            }

            // Descendant element is visible (or includeHidden is true)
            var piece = textAltChild(c, inLabelledBy, includeHidden, visited, cvis, cvHidden, outerRoot, consumedText, isUnrendered, d + 1, b);
            if (piece.text) {
                var pad = piece.fromAttr || blk;
                appendPiece(acc, piece.text, pad, pad);
            } else if (blk) {
                appendPiece(acc, '', true, true);
            }
        }
        return acc.text;
    }

    function textAltChild(el, inLabelledBy, includeHidden, visited, vis, cvHidden, outerRoot, consumedText, unrendered, depth, budget) {
        var d = depth || 0;
        var b = budget || newTextBudget();
        if (d >= MAX_TEXT_DEPTH || b.nodes >= MAX_TEXT_NODES) return { text: '', fromAttr: false };
        if (!inLabelledBy && el.hasAttribute && el.hasAttribute('aria-labelledby')) {
            var lb = resolveByIds(el, 'aria-labelledby', outerRoot, consumedText, b);
            if (lb) return { text: lb, fromAttr: true };
        }
        var al = el.getAttribute && el.getAttribute('aria-label');
        if (al != null && normAscii(al)) {
            return { text: normAscii(al), fromAttr: true };
        }
        if ((el.tagName === 'IMG' || el.tagName === 'AREA') && el.hasAttribute('alt')) {
            var alt = normAscii(el.getAttribute('alt'));
            return { text: alt, fromAttr: true };
        }
        if (el.tagName === 'INPUT') {
            var tp = (el.getAttribute('type') || 'text').toLowerCase();
            if (tp === 'button' || tp === 'submit' || tp === 'reset') {
                return { text: normAscii(el.value || el.getAttribute('value') || ''), fromAttr: true };
            }
            return { text: normAscii(el.value || ''), fromAttr: true };
        }
        if (el.tagName === 'BR') {
            return { text: ' ', fromAttr: false };
        }
        if (!cvHidden) {
            if (visited) visited.add(el);
            var sub = textFromDescendants(el, inLabelledBy, includeHidden, visited, vis, outerRoot, consumedText, unrendered, d + 1, b);
            if (visited) visited.delete(el);
            if (sub) return { text: sub, fromAttr: false };
        }
        if (inLabelledBy) {
            var ttl = el.getAttribute && el.getAttribute('title');
            if (ttl != null && normAscii(ttl)) {
                return { text: normAscii(ttl), fromAttr: true };
            }
        }
        return { text: '', fromAttr: false };
    }

    function textAlt(node, inLabelledBy, includeHidden, visited, inheritedVis, outerRoot, consumedText, depth, budget) {
        var d = depth || 0;
        var b = budget || newTextBudget();
        if (!node || d >= MAX_TEXT_DEPTH || b.nodes >= MAX_TEXT_NODES) return '';
        if (node.nodeType === 3) return node.nodeValue || '';
        if (node.nodeType !== 1) return '';
        if (!inLabelledBy && node.hasAttribute('aria-labelledby')) {
            var lb = resolveByIds(node, 'aria-labelledby', outerRoot, consumedText, b);
            if (lb) return lb;
        }
        var al = node.getAttribute('aria-label');
        if (al != null && normAscii(al)) return normAscii(al);
        if (node.tagName === 'IMG' && node.hasAttribute('alt')) return normAscii(node.getAttribute('alt'));
        if (node.tagName === 'INPUT') {
            return normAscii(node.value || node.getAttribute('value') || '');
        }
        var sub = textFromDescendants(node, inLabelledBy, includeHidden, visited, inheritedVis, outerRoot, consumedText, false, d + 1, b);
        if (normAscii(sub)) return sub;
        var ttl = node.getAttribute('title');
        if (ttl != null && normAscii(ttl)) return normAscii(ttl);
        return '';
    }

    function labelForControl(el) {
        if (!LABELABLE[el.tagName]) return '';
        var id = el.getAttribute('id');
        var root = (typeof el.getRootNode === 'function' ? el.getRootNode() : document) || document;
        var parts = [];
        if (id) {
            var labels = (root.querySelectorAll ? root.querySelectorAll('label[for]') : document.querySelectorAll('label[for]'));
            for (var i = 0; i < labels.length; i++) {
                if (labels[i].getAttribute('for') === id) {
                    var t = normAscii(textFromDescendants(labels[i], false, false, new Set([el]), 'visible', labels[i], new Set()));
                    if (t) parts.push(t);
                }
            }
            if (parts.length) return parts.join(' ');
        }
        for (var p = el.parentElement; p; p = p.parentElement) {
            if (p.tagName === 'LABEL') {
                return normAscii(textFromDescendants(p, false, false, new Set([el]), 'visible', p, new Set()));
            }
        }
        return '';
    }

    function computeName(el, role, cvHidden) {
        var consumed = new Set();
        var byIds = resolveByIds(el, 'aria-labelledby', el, consumed);
        if (byIds) return { value: byIds, source: 'relatedElement' };
        var ariaLabel = el.getAttribute('aria-label');
        if (ariaLabel != null && normAscii(ariaLabel)) return { value: normAscii(ariaLabel), source: 'attribute' };
        if (LABELABLE[el.tagName]) {
            var lbl = labelForControl(el);
            if (lbl) return { value: lbl, source: 'relatedElement' };
        }
        if (el.tagName === 'IMG' || el.tagName === 'AREA' ||
            (el.tagName === 'INPUT' && (el.getAttribute('type') || '').toLowerCase() === 'image')) {
            if (el.hasAttribute('alt')) return { value: normAscii(el.getAttribute('alt')), source: 'attribute' };
        }
        if (el.tagName === 'INPUT') {
            var tp = (el.getAttribute('type') || 'text').toLowerCase();
            if (tp === 'button' || tp === 'submit' || tp === 'reset') {
                var v = normAscii(el.value || el.getAttribute('value') || (tp === 'submit' ? 'Submit' : (tp === 'reset' ? 'Reset' : '')));
                if (v) return { value: v, source: 'attribute' };
            }
            var ph = el.getAttribute('placeholder');
            if (ph != null && normAscii(ph)) return { value: normAscii(ph), source: 'placeholder' };
        }
        if (el.tagName === 'TEXTAREA') {
            var tph = el.getAttribute('placeholder');
            if (tph != null && normAscii(tph)) return { value: normAscii(tph), source: 'placeholder' };
        }
        if (el.tagName === 'FIELDSET') {
            var leg = el.querySelector('legend');
            if (leg) {
                var lt = normAscii(textFromDescendants(leg, false, false, new Set(), 'visible', leg, new Set()));
                if (lt) return { value: lt, source: 'relatedElement' };
            }
        }
        if (el.tagName === 'TABLE') {
            var cap = el.querySelector('caption');
            if (cap) {
                var ct = normAscii(textFromDescendants(cap, false, false, new Set(), 'visible', cap, new Set()));
                if (ct) return { value: ct, source: 'relatedElement' };
            }
        }
        if (NAME_FROM_CONTENT_ROLES[role] && !cvHidden) {
            var content = normAscii(textFromDescendants(el, false, false, new Set(), 'visible', el, consumed));
            if (content) return { value: content, source: 'contents' };
        }
        var title = el.getAttribute('title');
        if (title != null && normAscii(title)) return { value: normAscii(title), source: 'title' };
        return { value: '', source: '' };
    }

    function computeProperties(el, role) {
        var props = [];
        if (role === 'heading') {
            var lvl = parseInt(el.getAttribute('aria-level') || '', 10);
            if (!(lvl >= 1)) {
                var m = /^H([1-6])$/.exec(el.tagName);
                lvl = m ? parseInt(m[1], 10) : 2;
            }
            props.push({ name: 'level', value: { type: 'integer', value: lvl } });
        }
        if (el.disabled || el.getAttribute('aria-disabled') === 'true') {
            props.push({ name: 'disabled', value: { type: 'boolean', value: true } });
        }
        if (role === 'checkbox' || role === 'radio' || role === 'switch' || el.hasAttribute('aria-checked')) {
            var ac = el.getAttribute('aria-checked');
            var chk = ac ? ac : (el.indeterminate ? 'mixed' : (el.checked ? 'true' : 'false'));
            props.push({ name: 'checked', value: { type: 'tristate', value: chk } });
        }
        if (role === 'option' || role === 'tab' || role === 'treeitem' || el.hasAttribute('aria-selected')) {
            var asel = el.getAttribute('aria-selected');
            var sel = asel != null ? (asel === 'true') : !!el.selected;
            props.push({ name: 'selected', value: { type: 'boolean', value: sel } });
        }
        if (el.hasAttribute('aria-expanded')) {
            props.push({ name: 'expanded', value: { type: 'boolean', value: el.getAttribute('aria-expanded') === 'true' } });
        } else if (el.tagName === 'DETAILS') {
            props.push({ name: 'expanded', value: { type: 'boolean', value: el.hasAttribute('open') } });
        }
        if (el === document.activeElement) {
            props.push({ name: 'focused', value: { type: 'boolean', value: true } });
        }
        var isDisabled = !!(el.disabled || el.getAttribute('aria-disabled') === 'true');
        if (!isDisabled) {
            var tag = el.tagName;
            var isFocusable =
                tag === 'BUTTON' || tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA' ||
                tag === 'OPTION' || tag === 'SUMMARY' ||
                ((tag === 'A' || tag === 'AREA') && el.hasAttribute('href')) ||
                role === 'option' || role === 'tab' || role === 'menuitem' ||
                role === 'menuitemcheckbox' || role === 'menuitemradio' || role === 'treeitem' ||
                el.hasAttribute('tabindex') ||
                (el.hasAttribute('contenteditable') && el.getAttribute('contenteditable') !== 'false');
            if (isFocusable) {
                props.push({ name: 'focusable', value: { type: 'booleanOrUndefined', value: true } });
            }
        }
        if (el.required || el.getAttribute('aria-required') === 'true') {
            props.push({ name: 'required', value: { type: 'boolean', value: true } });
        }
        if (el.readOnly || el.getAttribute('aria-readonly') === 'true') {
            props.push({ name: 'readonly', value: { type: 'boolean', value: true } });
        }
        if (el.getAttribute('aria-modal') === 'true') {
            props.push({ name: 'modal', value: { type: 'boolean', value: true } });
        }
        if (el.hasAttribute('aria-pressed')) {
            props.push({ name: 'pressed', value: { type: 'tristate', value: el.getAttribute('aria-pressed') } });
        }
        if (el.hasAttribute('aria-invalid') && el.getAttribute('aria-invalid') !== 'false') {
            props.push({ name: 'invalid', value: { type: 'token', value: el.getAttribute('aria-invalid') } });
        }
        if (role === 'link' && el.hasAttribute('href')) {
            props.push({ name: 'url', value: { type: 'string', value: el.href || el.getAttribute('href') || '' } });
        }
        return props;
    }

    function computeValue(el, role) {
        var avt = el.getAttribute('aria-valuetext');
        if (avt != null) return avt;
        var avn = el.getAttribute('aria-valuenow');
        if (avn != null) return avn;
        if (el.tagName === 'INPUT') {
            var tp = (el.getAttribute('type') || 'text').toLowerCase();
            if (tp !== 'button' && tp !== 'submit' && tp !== 'reset' && tp !== 'checkbox' && tp !== 'radio') {
                return el.value != null ? String(el.value) : '';
            }
        }
        if (el.tagName === 'TEXTAREA') return el.value != null ? String(el.value) : '';
        if (el.tagName === 'SELECT') {
            var opt = el.options && el.selectedIndex >= 0 ? el.options[el.selectedIndex] : null;
            return opt ? (opt.textContent || opt.value || '') : (el.value || '');
        }
        if (role === 'progressbar' || role === 'meter') {
            return el.getAttribute('value') || '';
        }
        return null;
    }

    function makeAXNode(node, parentId, depthLimit, curDepth, list, inAriaHidden, inheritedVis, inInert, inNotRendered, seen) {
        if (!node || curDepth > MAX_AX_DEPTH || list.length >= MAX_AX_NODES) return null;
        if (typeof node === 'object') {
            if (seen.has(node)) return null;
            seen.add(node);
        }
        if (node.nodeType === 11) {
            var srKids = flatChildren(node);
            for (var s = 0; s < srKids.length; s++) {
                if (list.length >= MAX_AX_NODES) break;
                makeAXNode(srKids[s], parentId, depthLimit, curDepth, list, inAriaHidden, inheritedVis, inInert, inNotRendered, seen);
            }
            return null;
        }
        var bid = dom.id(node);
        var nid = String(bid);
        if (node.nodeType === 9) {
            var rootObj = {
                nodeId: nid,
                ignored: false,
                role: { type: 'role', value: 'RootWebArea' },
                name: { type: 'computedString', value: node.title || '' },
                properties: [{ name: 'focusable', value: { type: 'booleanOrUndefined', value: true } }],
                childIds: [],
                backendDOMNodeId: bid,
                frameId: frameId
            };
            list.push(rootObj);
            if (curDepth < MAX_AX_DEPTH && (depthLimit === null || depthLimit < 0 || curDepth < depthLimit)) {
                var children = flatChildren(node);
                for (var i = 0; i < children.length; i++) {
                    if (list.length >= MAX_AX_NODES) break;
                    var c = children[i];
                    if (c.nodeType === 1 && !SKIP_TAGS[c.tagName]) {
                        var cid = makeAXNode(c, nid, depthLimit, curDepth + 1, list, false, 'visible', false, false, seen);
                        if (cid) rootObj.childIds.push(cid);
                    }
                }
            }
            return nid;
        }
        if (node.nodeType === 3) {
            var txt = normAscii(node.nodeValue);
            if (!txt) return null;
            var tIgnored = !!(inAriaHidden || inInert || inNotRendered || inheritedVis === 'hidden');
            var tObj = {
                nodeId: nid,
                ignored: tIgnored,
                role: { type: 'internalRole', value: 'StaticText' },
                name: { type: 'computedString', value: txt },
                properties: [],
                childIds: [],
                parentId: parentId,
                backendDOMNodeId: bid
            };
            if (tIgnored) {
                tObj.ignoredReasons = [{ name: inAriaHidden ? 'ariaHiddenSubtree' : (inNotRendered ? 'notRendered' : 'notVisible'), value: { type: 'boolean', value: true } }];
            }
            list.push(tObj);
            return nid;
        }
        if (node.nodeType !== 1) return null;
        if (SKIP_TAGS[node.tagName]) return null;

        var cs = getStyle(node);
        var vis = effectiveVisibility(node, cs, inheritedVis);
        var selfDisplayNone = isDisplayNoneSelf(node, cs);
        var notRendered = !!(inNotRendered || selfDisplayNone);
        var selfInert = isInertSelf(node);
        var inert = !!(inInert || selfInert);
        var selfAriaHidden = node.getAttribute('aria-hidden') === 'true';
        var ariaHidden = !!(inAriaHidden || selfAriaHidden);
        var cvHidden = isContentVisHidden(node, cs);

        if (node.tagName === 'SLOT') {
            if (!notRendered && !inert && curDepth < MAX_AX_DEPTH && (depthLimit === null || depthLimit < 0 || curDepth < depthLimit)) {
                var slotKids = flatChildren(node);
                var ids = [];
                for (var sk = 0; sk < slotKids.length; sk++) {
                    if (list.length >= MAX_AX_NODES) break;
                    var scid = makeAXNode(slotKids[sk], parentId, depthLimit, curDepth + 1, list, ariaHidden, vis, inert, notRendered, seen);
                    if (scid) {
                        if (Array.isArray(scid)) { for (var j = 0; j < scid.length; j++) ids.push(scid[j]); }
                        else ids.push(scid);
                    }
                }
                return ids;
            }
            return null;
        }

        var expRole = explicitRole(node);
        var role = expRole || implicitRole(node);
        var notVisible = (vis === 'hidden');
        var ignored = notRendered || inert || ariaHidden || notVisible || role === 'none' || role === 'presentation';
        var ax = {
            nodeId: nid,
            ignored: ignored,
            role: { type: 'role', value: ignored ? 'none' : role },
            childIds: [],
            backendDOMNodeId: bid
        };
        if (parentId) ax.parentId = parentId;
        if (ignored) {
            var reason = notRendered ? 'notRendered'
                       : (selfInert ? 'inertElement'
                       : (inInert ? 'inertSubtree'
                       : (selfAriaHidden ? 'ariaHiddenElement'
                       : (inAriaHidden ? 'ariaHiddenSubtree'
                       : (notVisible ? 'notVisible' : 'presentationalRole')))));
            ax.ignoredReasons = [{
                name: reason,
                value: { type: 'boolean', value: true }
            }];
            list.push(ax);
            var walkKids = !notRendered && !inert && !cvHidden;
            if (walkKids && curDepth < MAX_AX_DEPTH && (depthLimit === null || depthLimit < 0 || curDepth < depthLimit)) {
                collectChildren(node, nid, depthLimit, curDepth, list, ax.childIds, ariaHidden, vis, inert, notRendered, seen);
            }
            return nid;
        }

        var nm = computeName(node, role, cvHidden);
        if (nm.value || role === 'heading' || role === 'button' || role === 'link' || role === 'textbox' || role === 'image') {
            ax.name = { type: 'computedString', value: nm.value };
        }
        var desc = resolveByIds(node, 'aria-describedby', node, new Set());
        if (!desc && nm.source !== 'title' && node.getAttribute('title')) {
            desc = normAscii(node.getAttribute('title'));
        }
        if (desc) {
            ax.description = { type: 'computedString', value: desc };
        }
        var val = computeValue(node, role);
        if (val !== null) {
            ax.value = { type: 'string', value: val };
        }
        ax.properties = computeProperties(node, role);
        list.push(ax);

        if (!cvHidden && curDepth < MAX_AX_DEPTH && (depthLimit === null || depthLimit < 0 || curDepth < depthLimit)) {
            collectChildren(node, nid, depthLimit, curDepth, list, ax.childIds, false, vis, false, false, seen);
        }
        return nid;
    }

    function collectChildren(el, parentId, depthLimit, curDepth, list, outIds, inAriaHidden, vis, inInert, inNotRendered, seen) {
        if (curDepth >= MAX_AX_DEPTH || list.length >= MAX_AX_NODES) return;
        var ch = flatChildren(el);
        for (var i = 0; i < ch.length; i++) {
            if (list.length >= MAX_AX_NODES) break;
            var cid = makeAXNode(ch[i], parentId, depthLimit, curDepth + 1, list, inAriaHidden, vis, inInert, inNotRendered, seen);
            if (cid) {
                if (Array.isArray(cid)) {
                    for (var j = 0; j < cid.length; j++) outIds.push(cid[j]);
                } else {
                    outIds.push(cid);
                }
            }
        }
    }

    return {
        fullTree: function(root, depth) {
            var list = [];
            var anc = (root && root.nodeType === 1) ? computeAncestorState(root) : { vis: 'visible', ariaHidden: false, inert: false, notRendered: false };
            makeAXNode(root, null, depth, 0, list, anc.ariaHidden, anc.vis, anc.inert, anc.notRendered, new Set());
            return list;
        },
        query: function(root, wantName, wantRole) {
            var list = [];
            var anc = (root && root.nodeType === 1) ? computeAncestorState(root)
                    : (root && root.nodeType === 11 && root.host ? computeAncestorState(root.host) : { vis: 'visible', ariaHidden: false, inert: false, notRendered: false });
            makeAXNode(root, null, -1, 0, list, anc.ariaHidden, anc.vis, anc.inert, anc.notRendered, new Set());
            var normWantRole = wantRole ? String(wantRole).toLowerCase() : null;
            if (normWantRole === 'img') normWantRole = 'image';
            return list.filter(function(n) {
                if (n.ignored) return false;
                if (wantName !== null && wantName !== undefined) {
                    var nv = (n.name && n.name.value != null) ? String(n.name.value) : '';
                    if (nv !== wantName) return false;
                }
                if (normWantRole !== null) {
                    var rv = (n.role && n.role.value) ? String(n.role.value).toLowerCase() : '';
                    if (rv === 'img') rv = 'image';
                    if (rv !== normWantRole) return false;
                }
                return true;
            });
        }
    };
})";

use super::dom::bump_dom_next;

pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    if matches!(method, "Accessibility.enable" | "Accessibility.disable") {
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    let (engine, local, frame_id, dom_next) = {
        let mut guard = hub.lock().await;
        let local = local_of(&guard, session);
        let page = page_of_mut(&mut guard, session)?;
        (
            page.engine_session.clone(),
            local,
            page.target_id.clone(),
            page.dom_next,
        )
    };
    let frame_lit = serde_json::to_string(&frame_id).unwrap_or_else(|_| "\"\"".into());
    let mut out = Out::default();

    let (result, side) = match method {
        "Accessibility.getFullAXTree" | "Accessibility.getRootAXNode" => {
            let root_only = method == "Accessibility.getRootAXNode";
            let depth_lit = if root_only {
                "1".to_string()
            } else {
                optional_integer(params, "depth")?
                    .map_or_else(|| "null".to_string(), |d| d.to_string())
            };
            let req_frame = optional_string(params, "frameId")?;
            let eff_frame = req_frame.unwrap_or(&frame_id);
            let eff_frame_lit = serde_json::to_string(eff_frame).unwrap_or_else(|_| "\"\"".into());
            let is_child = req_frame.is_some_and(|f| f != frame_id);
            let root_expr = if is_child {
                format!("(function(){{ var __c = globalThis.__diting_cdp; var f = __c && __c.findIframeById && __c.findIframeById({eff_frame_lit}); return (f && f._iframeDoc) || null; }})()")
            } else {
                "document".to_string()
            };
            let ret_expr = if root_only {
                "{ node: nodes[0] || null, __next: dom.reg.backendNext }"
            } else {
                "{ nodes: nodes, __next: dom.reg.backendNext }"
            };
            let dom_init = dom_preamble(&dom_next.to_string());
            let ax_init = ax_preamble(&eff_frame_lit);
            let script = format!(
                "(function(){{\
                    {dom_init}\
                    var targetDoc = {root_expr};\
                    if (!targetDoc) return {{ __err: 'Frame with the given id was not found.' }};\
                    {ax_init}\
                    var nodes = ax.fullTree(targetDoc, {depth_lit});\
                    return {ret_expr};\
                }})()"
            );
            let (outcome, calls, write_nav) = eval_ax_with_helper(&engine, script)
                .await
                .map_err(engine_failure)?;
            let mut val = value_of(&outcome).map_err(words)?;
            if let Some(msg) = val.get("__err").and_then(Value::as_str) {
                return Err(Failure::from(msg));
            }
            bump_dom_next(&hub, session, &mut val).await;
            (val, side_value(calls, write_nav, params))
        }
        "Accessibility.getPartialAXTree" => {
            let fetch_relatives = optional_boolean(params, "fetchRelatives")?.unwrap_or(true);
            let ax_init = ax_preamble(&frame_lit);
            let body = format!(
                "{ax_init}\
                 var nodes = ax.fullTree(node, {depth});\
                 return {{ nodes: nodes, __next: dom.reg.backendNext }};",
                depth = if fetch_relatives { -1 } else { 0 }
            );
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingNodeId".into(), json!(dom_next));
            }
            let mut dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let mut val = value_of(&dom_out.outcome).map_err(words)?;
            if val.get(VERDICT).and_then(Value::as_str) == Some(AX_HELPER_SENTINEL) {
                install_ax_helper(&engine).await.map_err(engine_failure)?;
                let retry = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                    .await
                    .map_err(words)?;
                dom_out.calls.extend(retry.calls);
                dom_out.write_nav |= retry.write_nav;
                val = value_of(&retry.outcome).map_err(words)?;
            }
            bump_dom_next(&hub, session, &mut val).await;
            (val, side_value(dom_out.calls, dom_out.write_nav, params))
        }
        "Accessibility.queryAXTree" => {
            let want_name = optional_string(params, "accessibleName")?;
            let want_role = optional_string(params, "role")?;
            let name_lit = serde_json::to_string(&want_name).unwrap_or_else(|_| "null".into());
            let role_lit = serde_json::to_string(&want_role).unwrap_or_else(|_| "null".into());
            let has_target = params.get("nodeId").is_some()
                || params.get("backendNodeId").is_some()
                || params.get("objectId").is_some();
            if has_target {
                let ax_init = ax_preamble(&frame_lit);
                let body = format!(
                    "{ax_init}\
                     var nodes = ax.query(node, {name_lit}, {role_lit});\
                     return {{ nodes: nodes, __next: dom.reg.backendNext }};"
                );
                let mut enriched = params.clone();
                if let Some(obj) = enriched.as_object_mut() {
                    obj.insert("__ditingNodeId".into(), json!(dom_next));
                }
                let mut dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                    .await
                    .map_err(|r| match r {
                        Refusal::Unnamed(_) => Failure::from(EITHER),
                        other => words(other),
                    })?;
                let mut val = value_of(&dom_out.outcome).map_err(words)?;
                if val.get(VERDICT).and_then(Value::as_str) == Some(AX_HELPER_SENTINEL) {
                    install_ax_helper(&engine).await.map_err(engine_failure)?;
                    let retry = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                        .await
                        .map_err(|r| match r {
                            Refusal::Unnamed(_) => Failure::from(EITHER),
                            other => words(other),
                        })?;
                    dom_out.calls.extend(retry.calls);
                    dom_out.write_nav |= retry.write_nav;
                    val = value_of(&retry.outcome).map_err(words)?;
                }
                bump_dom_next(&hub, session, &mut val).await;
                (val, side_value(dom_out.calls, dom_out.write_nav, params))
            } else {
                let dom_init = dom_preamble(&dom_next.to_string());
                let ax_init = ax_preamble(&frame_lit);
                let script = format!(
                    "(function(){{\
                        {dom_init}\
                        {ax_init}\
                        var nodes = ax.query(document, {name_lit}, {role_lit});\
                        return {{ nodes: nodes, __next: dom.reg.backendNext }};\
                    }})()"
                );
                let (outcome, calls, write_nav) = eval_ax_with_helper(&engine, script)
                    .await
                    .map_err(engine_failure)?;
                let mut val = value_of(&outcome).map_err(words)?;
                bump_dom_next(&hub, session, &mut val).await;
                (val, side_value(calls, write_nav, params))
            }
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };

    if let Some(side) = side {
        let mut guard = hub.lock().await;
        side_frames(&mut guard, local, session, &side, &mut out);
    }
    out.frames.push(ok(id, Some(session), result));
    Ok(out)
}
