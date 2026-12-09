(function(fresh) {
    var dom = globalThis.__diting_cdp_dom;
    if (dom && dom.reg.doc === document) {
        if (fresh && fresh > dom.reg.backendNext) dom.reg.backendNext = fresh;
        return dom;
    }
    var doc = document;
    var reg = {
        doc: doc,
        ids: new WeakMap(),
        nodes: Object.create(null),
        backendNext: (fresh && fresh > 0) ? fresh : 1,
        frontIds: new WeakMap(),
        frontNodes: Object.create(null),
        frontNext: 1,
        searches: Object.create(null),
        searchNext: 1,
    };
    dom = globalThis.__diting_cdp_dom = {
        reg: reg,
        byId: function(id) { return reg.nodes[id] || null; },
        byFrontId: function(id) { return reg.frontNodes[id] || null; },
        frontId: function(node) {
            var id = reg.frontIds.get(node);
            if (!id) {
                id = reg.frontNext++;
                reg.frontIds.set(node, id);
                reg.frontNodes[id] = node;
            }
            return id;
        },
        attached: function(node) {
            if (node === doc) return true;
            if (doc.documentElement && doc.documentElement.contains(node)) return true;
            if (typeof node.isConnected === 'boolean') return node.isConnected;
            return false;
        },
        laidOut: function(node) {
            if (!dom.attached(node)) return false;
            for (var at = node; at && at.nodeType === 1; at = at.parentElement) {
                if (getComputedStyle(at).display === 'none') return false;
            }
            return true;
        },
        // Chrome's spelling of a node: `div#id.class`, `#text`, `#document`.
        label: function(node) {
            var name = String(node.nodeName || 'node').toLowerCase();
            if (node.nodeType !== 1) return name;
            if (node.hasAttribute('id')) name += '#' + node.getAttribute('id');
            if (node.hasAttribute('class')) {
                name += '.' + String(node.getAttribute('class')).split(/\s+/).filter(Boolean).join('.');
            }
            return name;
        },
        // Synthetic nodes of the user-agent shadow trees Chrome publishes for
        // form controls: no node of the page's own stands behind them.
        synth: function(name, attrs, kids) {
            var attributes = [];
            for (var k in (attrs || {})) attributes.push(k, attrs[k]);
            var children = kids || [];
            var out = {
                nodeId: 0,
                backendNodeId: reg.backendNext++,
                nodeType: 1,
                nodeName: name.toUpperCase(),
                localName: name,
                nodeValue: '',
                childNodeCount: children.length,
            };
            if (attributes.length) out.attributes = attributes;
            if (children.length) out.children = children;
            return out;
        },
        synthText: function(text) {
            return {
                nodeId: 0, backendNodeId: reg.backendNext++, nodeType: 3, nodeName: '#text',
                localName: '', nodeValue: String(text), childNodeCount: 0,
            };
        },
        optionLabel: function(o) {
            var l = o.getAttribute('label');
            if (l) return l;
            return String(o.textContent || '').replace(/[\t\n\f\r ]+/g, ' ').trim();
        },
        uaShadow: function(node) {
            var S = dom.synth, T = dom.synthText;
            var tag = node.tagName;
            var text = function(v) { return v === '' ? [] : [T(v)]; };
            var root = null;
            var percent = function(v) {
                return String(Math.round(Math.min(1, Math.max(0, v)) * 1e6) / 1e4) + '%';
            };
            if (tag === 'INPUT') {
                var type = String(node.type || 'text').toLowerCase();
                var value = String(node.value == null ? '' : node.value);
                var editor = function() {
                    return S('div', {id: 'editing-view-port'}, [S('div', {}, text(value))]);
                };
                var container = function(extra) {
                    return S('div', {
                        id: 'text-field-container',
                        pseudo: '-webkit-textfield-decoration-container',
                        style: 'unicode-bidi: normal;',
                    }, [editor(), extra]);
                };
                if (type === 'text' || type === 'email' || type === 'tel' || type === 'url') {
                    if (node.hasAttribute('list') && type === 'text') {
                        root = [container(S('div', {
                            'aria-hidden': 'true', id: 'picker',
                            pseudo: '-webkit-calendar-picker-indicator',
                            style: 'display: list-item; list-style: inside disclosure-open; counter-increment: list-item 0; block-size: 1em;',
                        }))];
                    } else {
                        root = [S('div', {}, text(value))];
                    }
                } else if (type === 'search') {
                    root = [container(S('div', {
                        id: 'search-clear', pseudo: '-webkit-search-cancel-button', style: '',
                    }))];
                } else if (type === 'number') {
                    root = [container(S('div', {id: 'spin', pseudo: '-webkit-inner-spin-button'}))];
                } else if (type === 'range') {
                    root = [S('div', {}, [S('div', {id: 'track', pseudo: '-webkit-slider-runnable-track'},
                        [S('div', {id: 'thumb'})])])];
                }
            } else if (tag === 'TEXTAREA') {
                var lines = String(node.value == null ? '' : node.value).split('\n');
                var kids = [];
                for (var i = 0; i < lines.length; i++) {
                    if (i) kids.push(S('br'));
                    kids.push(T(lines[i]));
                }
                root = [S('div', {}, kids)];
            } else if (tag === 'OPTION') {
                root = [S('span', {'aria-hidden': 'true', pseudo: '-internal-option-label-container'},
                    text(dom.optionLabel(node))),
                    S('slot', {pseudo: '-internal-option-slot'})];
            } else if (tag === 'OPTGROUP') {
                var label = node.getAttribute('label') || '';
                root = [S('div', {'aria-hidden': 'true', 'aria-label': label,
                    pseudo: '-internal-optgroup-label'}, text(label)), S('slot')];
            } else if (tag === 'SELECT') {
                var preview = S('div', {popover: 'manual', pseudo: '-internal-select-autofill-preview'},
                    [S('div', {pseudo: '-internal-select-autofill-preview-text'})]);
                if (node.multiple || node.size > 1) {
                    root = [S('slot', {id: 'select-options'}), preview];
                } else {
                    var sel = node.selectedOptions && node.selectedOptions[0];
                    root = [S('div', {'aria-hidden': 'true', pseudo: '-internal-select-inner-element'},
                            [T(sel ? dom.optionLabel(sel) : '')]),
                        S('slot', {pseudo: '-internal-select-button-slot'}),
                        S('div', {popover: 'auto', pseudo: 'picker(select)'}, [S('slot', {id: 'select-options'})]),
                        preview];
                }
            } else if (tag === 'DETAILS') {
                var summary = null;
                for (var c = node.firstElementChild; c; c = c.nextElementSibling) {
                    if (c.tagName === 'SUMMARY') { summary = c; break; }
                }
                root = [S('slot', {id: 'details-summary'},
                        summary ? [] : [S('summary', {}, [T('Details')])]),
                    S('slot', {id: 'details-content', pseudo: 'details-content',
                        style: node.open ? 'display: block;' : 'content-visibility: hidden; display: block;'}),
                    S('style', {}, [T('\n:host summary {\n  display: list-item;\n  counter-increment: list-item 0;\n  list-style: disclosure-closed inside;\n}\n:host([open]) summary {\n  list-style-type: disclosure-open;\n}\n')])];
            } else if (tag === 'METER') {
                var num = function(n, d) { var v = parseFloat(node.getAttribute(n)); return isNaN(v) ? d : v; };
                var min = num('min', 0), max = Math.max(min, num('max', 1));
                var val = Math.min(max, Math.max(min, num('value', 0)));
                var low = Math.min(max, Math.max(min, num('low', min)));
                var high = Math.min(max, Math.max(low, num('high', max)));
                var opt = Math.min(max, Math.max(min, num('optimum', (min + max) / 2)));
                var region;
                if (opt < low) region = val < low ? 'optimum' : (val <= high ? 'suboptimum' : 'even-less-good');
                else if (opt > high) region = val > high ? 'optimum' : (val >= low ? 'suboptimum' : 'even-less-good');
                else region = (val >= low && val <= high) ? 'optimum' : 'suboptimum';
                var frac = max === min ? 0 : (val - min) / (max - min);
                root = [S('div', {pseudo: '-webkit-meter-inner-element'}, [
                    S('div', {pseudo: '-webkit-meter-bar'}, [
                        S('div', {pseudo: '-webkit-meter-' + region + '-value',
                            style: 'inline-size: ' + percent(frac) + '; block-size: 100%;'})])])];
            } else if (tag === 'PROGRESS') {
                var pmax = parseFloat(node.getAttribute('max')); if (!(pmax > 0)) pmax = 1;
                var pv = parseFloat(node.getAttribute('value'));
                var pattrs = {pseudo: '-webkit-progress-value'};
                if (!isNaN(pv)) pattrs.style = 'inline-size: ' + percent(Math.max(0, pv) / pmax) + '; block-size: 100%;';
                root = [S('div', {pseudo: '-webkit-progress-inner-element'}, [
                    S('div', {pseudo: '-webkit-progress-bar'}, [S('div', pattrs)])])];
            }
            if (!root) return null;
            return {
                nodeId: 0, backendNodeId: reg.backendNext++, nodeType: 11, nodeName: '#document-fragment',
                localName: '', nodeValue: '', childNodeCount: root.length, children: root,
                shadowRootType: 'user-agent',
            };
        },
        pseudoNodes: function(node) {
            var pseudos = [];
            try {
                if (getComputedStyle(node).display === 'list-item') {
                    pseudos.push({
                        nodeId: 0, backendNodeId: reg.backendNext++, nodeType: 1, nodeName: '::marker',
                        localName: '::marker', nodeValue: '', childNodeCount: 0, pseudoType: 'marker',
                    });
                }
            } catch (e) {}
            return pseudos;
        },
        describeTree: function(node, frameId, depth, pierce, assignFront, fresh) {
            var type = node.nodeType;
            var nid = assignFront ? dom.frontId(node) : (reg.frontIds.get(node) || 0);
            var out = {
                nodeId: nid,
                backendNodeId: dom.id(node, fresh),
                nodeType: type,
                nodeName: node.nodeName,
                localName: node.localName || '',
                nodeValue: node.nodeValue == null ? '' : String(node.nodeValue),
                childNodeCount: node.childNodes ? node.childNodes.length : 0,
            };
            if (type === 1) {
                var attributes = [];
                for (var i = 0; node.attributes && i < node.attributes.length; i++) {
                    attributes.push(node.attributes[i].name, node.attributes[i].value);
                }
                out.attributes = attributes;
                if (frameId && node === doc.documentElement) out.frameId = frameId;
                if (pierce && node.shadowRoot) {
                    var sr = dom.describeTree(node.shadowRoot, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                    sr.shadowRootType = node.shadowRoot.mode || 'open';
                    out.shadowRoots = [sr];
                }
                if (pierce && !out.shadowRoots) {
                    var ua = dom.uaShadow(node);
                    if (ua) out.shadowRoots = [ua];
                }
                var pe = dom.pseudoNodes(node);
                if (pe.length) out.pseudoElements = pe;
                if (node.tagName === 'TEMPLATE' && node.content) {
                    out.templateContent = dom.describeTree(node.content, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                }
                if (pierce && node.tagName === 'IFRAME') {
                    try {
                        if (node.contentDocument) {
                            out.contentDocument = dom.describeTree(node.contentDocument, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                        }
                    } catch (e) {}
                }
            } else if (type === 9) {
                out.documentURL = node.URL || '';
                out.baseURL = node.baseURI || '';
                out.xmlVersion = '';
                out.compatibilityMode = node.compatMode === 'BackCompat' ? 'QuirksMode' : 'NoQuirksMode';
            } else if (type === 10) {
                out.publicId = node.publicId || '';
                out.systemId = node.systemId || '';
            }
            if (depth !== null && depth !== undefined && (depth === -1 || depth > 0) && node.childNodes) {
                var nextDepth = depth === -1 ? -1 : depth - 1;
                var children = [];
                for (var c = 0; c < node.childNodes.length; c++) {
                    children.push(dom.describeTree(node.childNodes[c], frameId, nextDepth, pierce, assignFront));
                }
                out.children = children;
            }
            return out;
        },
        // `fresh` is the number the hub reserved for this call: a node
        // without one takes it.
        describe: function(node, frameId, fresh, depth, pierce) {
            return dom.describeTree(node, frameId, depth, !!pierce, false, fresh);
        },
        id: function(node, fresh) {
            var id = reg.ids.get(node);
            if (!id) {
                id = (fresh && fresh > 0 && !reg.nodes[fresh]) ? fresh : reg.backendNext++;
                if (id >= reg.backendNext) reg.backendNext = id + 1;
                reg.ids.set(node, id);
                reg.nodes[id] = node;
            }
            return id;
        },
        // Four quads in CSS pixels of the viewport: the corners of the
        // content, padding, border and margin boxes, clockwise from the
        // top left.
        box: function(node) {
            var r = node.getBoundingClientRect(), cs = getComputedStyle(node);
            // A border edge is `border-top-width`; padding and margin are
            // `padding-top` and `margin-top` — no `Width` on those.
            var edge = function(prefix, side, suffix) {
                var value = parseFloat(cs[prefix + side + suffix]);
                return isNaN(value) ? 0 : value;
            };
            var sides = function(prefix, suffix) {
                return {
                    t: edge(prefix, 'Top', suffix), r: edge(prefix, 'Right', suffix),
                    b: edge(prefix, 'Bottom', suffix), l: edge(prefix, 'Left', suffix),
                };
            };
            var b = sides('border', 'Width'), p = sides('padding', ''), m = sides('margin', '');
            var quad = function(x0, y0, x1, y1) {
                return [x0, y0, x1, y0, x1, y1, x0, y1];
            };
            return {
                content: quad(r.left + b.l + p.l, r.top + b.t + p.t,
                              r.right - b.r - p.r, r.bottom - b.b - p.b),
                padding: quad(r.left + b.l, r.top + b.t, r.right - b.r, r.bottom - b.b),
                border: quad(r.left, r.top, r.right, r.bottom),
                margin: quad(r.left - m.l, r.top - m.t, r.right + m.r, r.bottom + m.b),
                width: Math.round(r.width),
                height: Math.round(r.height),
            };
        },
    };
    return dom;
})