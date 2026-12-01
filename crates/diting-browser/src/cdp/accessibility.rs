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
    dom_call, engine_failure, side_value, value_of, words, Refusal, EITHER, NODE_JS,
};
use super::{local_of, ok, page_of_mut, session_msg, side_frames, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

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

    function normSpace(s) {
        return String(s || '').replace(/\s+/g, ' ').trim();
    }

    function isHiddenEl(el) {
        if (!el || el.nodeType !== 1) return false;
        if (SKIP_TAGS[el.tagName]) return true;
        if (el.hasAttribute('hidden')) return true;
        if (el.getAttribute('aria-hidden') === 'true') return true;
        if (el.tagName === 'OPTION' || el.tagName === 'OPTGROUP') return false;
        if (el.tagName === 'INPUT' && (el.getAttribute('type') || '').toLowerCase() === 'hidden') return true;
        try {
            var cs = getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse') return true;
        } catch (e) {}
        return false;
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
        var tokens = attr.trim().toLowerCase().split(/\s+/);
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
        if (tag === 'SVG') return 'image';
        return 'generic';
    }

    function textFromSubtree(node, includeHidden, visited) {
        if (!node) return '';
        if (node.nodeType === 3) return node.nodeValue || '';
        if (node.nodeType !== 1) return '';
        if (visited && visited.has(node)) return '';
        if (!includeHidden && isHiddenEl(node)) return '';
        if (visited) visited.add(node);
        var ariaLabel = node.getAttribute('aria-label');
        if (ariaLabel && ariaLabel.trim()) return ariaLabel.trim();
        if (node.tagName === 'IMG' && node.hasAttribute('alt')) return node.getAttribute('alt') || '';
        if (node.tagName === 'INPUT') {
            var tp = (node.getAttribute('type') || 'text').toLowerCase();
            if (tp === 'button' || tp === 'submit' || tp === 'reset') return node.value || '';
            return node.value || '';
        }
        var parts = [];
        if (node.shadowRoot) {
            for (var s = 0; s < node.shadowRoot.childNodes.length; s++) {
                parts.push(textFromSubtree(node.shadowRoot.childNodes[s], includeHidden, visited));
            }
        }
        for (var i = 0; i < node.childNodes.length; i++) {
            parts.push(textFromSubtree(node.childNodes[i], includeHidden, visited));
        }
        return parts.join(' ');
    }

    function textFromIds(el, attr) {
        var ids = el.getAttribute(attr);
        if (!ids) return '';
        var root = (typeof el.getRootNode === 'function' ? el.getRootNode() : document) || document;
        var list = ids.trim().split(/\s+/);
        var parts = [];
        for (var i = 0; i < list.length; i++) {
            var target = (root.getElementById ? root.getElementById(list[i]) : null) || document.getElementById(list[i]);
            if (target) {
                var t = normSpace(textFromSubtree(target, true, new Set()));
                if (t) parts.push(t);
            }
        }
        return parts.join(' ');
    }

    function labelForControl(el) {
        if (!LABELABLE[el.tagName]) return '';
        var id = el.getAttribute('id');
        var parts = [];
        if (id) {
            var labels = document.querySelectorAll('label[for]');
            for (var i = 0; i < labels.length; i++) {
                if (labels[i].getAttribute('for') === id) {
                    var t = normSpace(textFromSubtree(labels[i], false, new Set([el])));
                    if (t) parts.push(t);
                }
            }
            if (parts.length) return parts.join(' ');
        }
        for (var p = el.parentElement; p; p = p.parentElement) {
            if (p.tagName === 'LABEL') {
                return normSpace(textFromSubtree(p, false, new Set([el])));
            }
        }
        return '';
    }

    function computeName(el, role) {
        var byIds = textFromIds(el, 'aria-labelledby');
        if (byIds) return { value: byIds, source: 'relatedElement' };
        var ariaLabel = el.getAttribute('aria-label');
        if (ariaLabel && ariaLabel.trim()) return { value: normSpace(ariaLabel), source: 'attribute' };
        if (LABELABLE[el.tagName]) {
            var lbl = labelForControl(el);
            if (lbl) return { value: lbl, source: 'relatedElement' };
        }
        if (el.tagName === 'IMG' || el.tagName === 'AREA' ||
            (el.tagName === 'INPUT' && (el.getAttribute('type') || '').toLowerCase() === 'image')) {
            if (el.hasAttribute('alt')) return { value: normSpace(el.getAttribute('alt')), source: 'attribute' };
        }
        if (el.tagName === 'INPUT') {
            var tp = (el.getAttribute('type') || 'text').toLowerCase();
            if (tp === 'button' || tp === 'submit' || tp === 'reset') {
                var v = normSpace(el.value || el.getAttribute('value') || (tp === 'submit' ? 'Submit' : (tp === 'reset' ? 'Reset' : '')));
                if (v) return { value: v, source: 'attribute' };
            }
            var ph = el.getAttribute('placeholder');
            if (ph && ph.trim()) return { value: normSpace(ph), source: 'placeholder' };
        }
        if (el.tagName === 'TEXTAREA') {
            var tph = el.getAttribute('placeholder');
            if (tph && tph.trim()) return { value: normSpace(tph), source: 'placeholder' };
        }
        if (el.tagName === 'FIELDSET') {
            var leg = el.querySelector('legend');
            if (leg) {
                var lt = normSpace(textFromSubtree(leg, false, new Set()));
                if (lt) return { value: lt, source: 'relatedElement' };
            }
        }
        if (el.tagName === 'TABLE') {
            var cap = el.querySelector('caption');
            if (cap) {
                var ct = normSpace(textFromSubtree(cap, false, new Set()));
                if (ct) return { value: ct, source: 'relatedElement' };
            }
        }
        if (NAME_FROM_CONTENT_ROLES[role]) {
            var content = normSpace(textFromSubtree(el, false, new Set()));
            if (content) return { value: content, source: 'contents' };
        }
        var title = el.getAttribute('title');
        if (title && title.trim()) return { value: normSpace(title), source: 'title' };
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

    function makeAXNode(node, parentId, depthLimit, curDepth, list, inAriaHidden) {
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
            if (depthLimit === null || depthLimit < 0 || curDepth < depthLimit) {
                var children = node._root ? [node._root] : (node.childNodes || []);
                for (var i = 0; i < children.length; i++) {
                    var c = children[i];
                    if (c.nodeType === 1 && !SKIP_TAGS[c.tagName]) {
                        var cid = makeAXNode(c, nid, depthLimit, curDepth + 1, list, false);
                        if (cid) rootObj.childIds.push(cid);
                    }
                }
            }
            return nid;
        }
        if (node.nodeType === 3) {
            var txt = normSpace(node.nodeValue);
            if (!txt) return null;
            var tObj = {
                nodeId: nid,
                ignored: !!inAriaHidden,
                role: { type: 'internalRole', value: 'StaticText' },
                name: { type: 'computedString', value: txt },
                properties: [],
                childIds: [],
                parentId: parentId,
                backendDOMNodeId: bid
            };
            if (inAriaHidden) {
                tObj.ignoredReasons = [{ name: 'ariaHiddenSubtree', value: { type: 'boolean', value: true } }];
            }
            list.push(tObj);
            return nid;
        }
        if (node.nodeType !== 1) return null;
        if (SKIP_TAGS[node.tagName]) return null;

        var selfAriaHidden = node.getAttribute('aria-hidden') === 'true';
        var ariaHidden = !!(inAriaHidden || selfAriaHidden);
        var hidden = isHiddenEl(node);
        var expRole = explicitRole(node);
        var role = expRole || implicitRole(node);
        var ignored = ariaHidden || hidden || role === 'none' || role === 'presentation';
        var ax = {
            nodeId: nid,
            ignored: ignored,
            role: { type: 'role', value: ignored ? 'none' : role },
            childIds: [],
            backendDOMNodeId: bid
        };
        if (parentId) ax.parentId = parentId;
        if (ignored) {
            var reason = selfAriaHidden ? 'ariaHiddenElement'
                       : (inAriaHidden ? 'ariaHiddenSubtree'
                       : (hidden ? 'notRendered' : 'presentationalRole'));
            ax.ignoredReasons = [{
                name: reason,
                value: { type: 'boolean', value: true }
            }];
            list.push(ax);
            var walkHidden = ariaHidden || (!hidden);
            if (walkHidden && (depthLimit === null || depthLimit < 0 || curDepth < depthLimit)) {
                collectChildren(node, nid, depthLimit, curDepth, list, ax.childIds, ariaHidden);
            }
            return nid;
        }

        var nm = computeName(node, role);
        if (nm.value || role === 'heading' || role === 'button' || role === 'link' || role === 'textbox' || role === 'image') {
            ax.name = { type: 'computedString', value: nm.value };
        }
        var desc = textFromIds(node, 'aria-describedby');
        if (!desc && nm.source !== 'title' && node.getAttribute('title')) {
            desc = normSpace(node.getAttribute('title'));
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

        if (depthLimit === null || depthLimit < 0 || curDepth < depthLimit) {
            collectChildren(node, nid, depthLimit, curDepth, list, ax.childIds, false);
        }
        return nid;
    }

    function collectChildren(el, parentId, depthLimit, curDepth, list, outIds, inAriaHidden) {
        if (el.shadowRoot) {
            var sc = el.shadowRoot.childNodes || [];
            for (var s = 0; s < sc.length; s++) {
                var sid = makeAXNode(sc[s], parentId, depthLimit, curDepth + 1, list, inAriaHidden);
                if (sid) outIds.push(sid);
            }
        }
        var ch = el.childNodes || [];
        for (var i = 0; i < ch.length; i++) {
            var cid = makeAXNode(ch[i], parentId, depthLimit, curDepth + 1, list, inAriaHidden);
            if (cid) outIds.push(cid);
        }
    }

    return {
        fullTree: function(root, depth) {
            var list = [];
            makeAXNode(root, null, depth, 0, list, false);
            return list;
        },
        query: function(root, wantName, wantRole) {
            var list = [];
            makeAXNode(root, null, -1, 0, list, false);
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

async fn bump_dom_next(hub: &SharedHub, session: &str, val: &mut Value) {
    if let Some(next_id) = val
        .as_object_mut()
        .and_then(|o| o.remove("__next"))
        .and_then(|v| v.as_i64())
    {
        let mut guard = hub.lock().await;
        if let Ok(page) = page_of_mut(&mut guard, session) {
            if next_id > page.dom_next {
                page.dom_next = next_id;
            }
        }
    }
}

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
        "Accessibility.getFullAXTree" => {
            let depth = optional_integer(params, "depth")?;
            let req_frame = optional_string(params, "frameId")?;
            let eff_frame = req_frame.unwrap_or(&frame_id);
            let eff_frame_lit = serde_json::to_string(eff_frame).unwrap_or_else(|_| "\"\"".into());
            let depth_lit = depth.map_or_else(|| "null".to_string(), |d| d.to_string());
            let is_child = req_frame.is_some_and(|f| f != frame_id);
            let root_expr = if is_child {
                format!("(function(){{ var f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({eff_frame_lit}); return (f && f._iframeDoc) || null; }})()")
            } else {
                "document".to_string()
            };
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var targetDoc = {root_expr};\
                    if (!targetDoc) return {{ __err: 'Frame with the given id was not found.' }};\
                    var ax = ({AX_JS})(dom, {eff_frame_lit});\
                    var nodes = ax.fullTree(targetDoc, {depth_lit});\
                    return {{ nodes: nodes, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (outcome, _pre, calls, write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemote {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let mut val = value_of(&outcome).map_err(words)?;
            if let Some(msg) = val.get("__err").and_then(Value::as_str) {
                return Err(Failure::from(msg));
            }
            bump_dom_next(&hub, session, &mut val).await;
            (val, side_value(calls, write_nav, params))
        }
        "Accessibility.getRootAXNode" => {
            let req_frame = optional_string(params, "frameId")?;
            let eff_frame = req_frame.unwrap_or(&frame_id);
            let eff_frame_lit = serde_json::to_string(eff_frame).unwrap_or_else(|_| "\"\"".into());
            let is_child = req_frame.is_some_and(|f| f != frame_id);
            let root_expr = if is_child {
                format!("(function(){{ var f = globalThis.__diting_findIframeById && globalThis.__diting_findIframeById({eff_frame_lit}); return (f && f._iframeDoc) || null; }})()")
            } else {
                "document".to_string()
            };
            let script = format!(
                "(function(){{\
                    var dom = ({NODE_JS})({dom_next});\
                    var targetDoc = {root_expr};\
                    if (!targetDoc) return {{ __err: 'Frame with the given id was not found.' }};\
                    var ax = ({AX_JS})(dom, {eff_frame_lit});\
                    var nodes = ax.fullTree(targetDoc, 1);\
                    return {{ node: nodes[0] || null, __next: dom.reg.backendNext }};\
                }})()"
            );
            let (outcome, _pre, calls, write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemote {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let mut val = value_of(&outcome).map_err(words)?;
            if let Some(msg) = val.get("__err").and_then(Value::as_str) {
                return Err(Failure::from(msg));
            }
            bump_dom_next(&hub, session, &mut val).await;
            (val, side_value(calls, write_nav, params))
        }
        "Accessibility.getPartialAXTree" => {
            let fetch_relatives = optional_boolean(params, "fetchRelatives")?.unwrap_or(true);
            let body = format!(
                "var ax = ({AX_JS})(dom, {frame_lit});\
                 var nodes = ax.fullTree(node, {depth});\
                 return {{ nodes: nodes, __next: dom.reg.backendNext }};",
                depth = if fetch_relatives { -1 } else { 0 }
            );
            let mut enriched = params.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.insert("__ditingNodeId".into(), json!(dom_next));
            }
            let dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let mut val = value_of(&dom_out.outcome).map_err(words)?;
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
                let body = format!(
                    "var ax = ({AX_JS})(dom, {frame_lit});\
                     var nodes = ax.query(node, {name_lit}, {role_lit});\
                     return {{ nodes: nodes, __next: dom.reg.backendNext }};"
                );
                let mut enriched = params.clone();
                if let Some(obj) = enriched.as_object_mut() {
                    obj.insert("__ditingNodeId".into(), json!(dom_next));
                }
                let dom_out = dom_call(&engine, &enriched, 0, true, false, &body, EITHER)
                    .await
                    .map_err(|r| match r {
                        Refusal::Unnamed(_) => Failure::from(EITHER),
                        other => words(other),
                    })?;
                let mut val = value_of(&dom_out.outcome).map_err(words)?;
                bump_dom_next(&hub, session, &mut val).await;
                (val, side_value(dom_out.calls, dom_out.write_nav, params))
            } else {
                let script = format!(
                    "(function(){{\
                        var dom = ({NODE_JS})({dom_next});\
                        var ax = ({AX_JS})(dom, {frame_lit});\
                        var nodes = ax.query(document, {name_lit}, {role_lit});\
                        return {{ nodes: nodes, __next: dom.reg.backendNext }};\
                    }})()"
                );
                let (outcome, _pre, calls, write_nav) =
                    send_command(&engine, |reply| SessionCommand::EvalRemote {
                        script,
                        await_promise: false,
                        return_by_value: true,
                        timeout_ms: None,
                        reply,
                    })
                    .await
                    .map_err(|err| engine_failure(session_msg(err)))?;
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
