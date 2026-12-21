(function(fresh) {
    var __cdp = globalThis.__diting_cdp;
    var dom = __cdp ? __cdp.dom : null;
    if (dom && dom.reg.doc === document) {
        if (fresh && fresh > dom.reg.backendNext) dom.reg.backendNext = fresh;
        return dom;
    }
    var doc = document;
    var prevBackend = Math.max(
        (fresh && fresh > 0) ? fresh : 1,
        (dom && dom.reg && dom.reg.backendNext) ? dom.reg.backendNext : 1,
        globalThis.__diting_cdp_backend_next || 1
    );
    var prevFront = Math.max(
        (dom && dom.reg && dom.reg.frontNext) ? dom.reg.frontNext : 1,
        globalThis.__diting_cdp_front_next || 1
    );
    var reg = {
        doc: doc,
        // Real DomTree nodes are addressed directly as `docBase + nid * 2`
        // (even offsets) via `_nodeId`/`_wrap` with zero JS strong-ref mirror.
        // Only synthetic UA shadow / pseudo / cross-realm nodes occupy
        // `synthIds` / `synthNodes` at odd offsets (`docBase + 1, +3, ...`).
        docBase: prevBackend,
        synthNext: prevBackend + 1,
        synthIds: new WeakMap(),
        synthNodes: Object.create(null),
        backendNext: prevBackend,
        frontIds: new WeakMap(),
        frontNodes: Object.create(null),
        frontNext: prevFront,
        searches: Object.create(null),
        searchNext: 1,
        uaCache: new WeakMap(),
        sessNodes: Object.create(null),
        sessExpanded: Object.create(null),
    };
    dom = {
        reg: reg,
        nextSynthId: function() {
            var id = reg.synthNext;
            reg.synthNext += 2;
            if (id + 1 > reg.backendNext) reg.backendNext = id + 1;
            return id;
        },
        byId: function(id) {
            if (typeof id !== 'number' || id < reg.docBase) return null;
            if (reg.synthNodes[id]) return reg.synthNodes[id];
            var off = id - reg.docBase;
            var wrap = globalThis.__diting_cdp && globalThis.__diting_cdp.wrapNodeById;
            if (off >= 0 && (off % 2) === 0 && typeof wrap === 'function') {
                return wrap(off / 2) || null;
            }
            return null;
        },
        isPub: function(sid, node) {
            if (!node) return false;
            if (!sid) return !!reg.frontIds.get(node);
            var set = reg.sessNodes[sid];
            return !!(set && set.has(node));
        },
        markPub: function(sid, node, expanded) {
            if (!sid || !node) return;
            var set = reg.sessNodes[sid] || (reg.sessNodes[sid] = new WeakSet());
            set.add(node);
            if (expanded) {
                var exp = reg.sessExpanded[sid] || (reg.sessExpanded[sid] = new WeakSet());
                exp.add(node);
            }
        },
        isExp: function(sid, node) {
            if (!sid || !node) return false;
            var exp = reg.sessExpanded[sid];
            return !!(exp && exp.has(node));
        },
        resetPub: function(sid) {
            if (!sid) return;
            reg.sessNodes[sid] = new WeakSet();
            reg.sessExpanded[sid] = new WeakSet();
        },
        publishedSids: function(node) {
            var out = [];
            if (!node) return out;
            for (var sid in reg.sessNodes) {
                if (reg.sessNodes[sid] && reg.sessNodes[sid].has(node)) out.push(sid);
            }
            return out;
        },
        byFrontId: function(id, sid) {
            var n = reg.frontNodes[id] || null;
            if (n && sid && !dom.isPub(sid, n)) return null;
            return n;
        },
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
            var at = node;
            while (at) {
                if (at.nodeType === 1 && getComputedStyle(at).display === 'none') return false;
                if (at.parentElement) {
                    at = at.parentElement;
                } else if (at.parentNode && at.parentNode.host) {
                    at = at.parentNode.host;
                } else {
                    break;
                }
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
        markSynth: function(out) {
            Object.defineProperty(out, '__ditingSynth', { value: true });
            reg.synthNodes[out.backendNodeId] = out;
            return out;
        },
        synth: function(name, attrs, kids) {
            var attributes = [];
            for (var k in (attrs || {})) attributes.push(k, attrs[k]);
            var children = kids || [];
            var out = {
                nodeId: 0,
                backendNodeId: dom.nextSynthId(),
                nodeType: 1,
                nodeName: name.toUpperCase(),
                localName: name,
                nodeValue: '',
                childNodeCount: children.length,
            };
            if (attributes.length) out.attributes = attributes;
            if (children.length) {
                out.children = children;
                for (var ci = 0; ci < children.length; ci++) {
                    Object.defineProperty(children[ci], '__ditingParent', { value: out, configurable: true });
                }
            }
            return dom.markSynth(out);
        },
        synthText: function(text) {
            return dom.markSynth({
                nodeId: 0, backendNodeId: dom.nextSynthId(), nodeType: 3, nodeName: '#text',
                localName: '', nodeValue: String(text), childNodeCount: 0,
            });
        },
        assignSynthFront: function(sn, sid) {
            if (!sn) return;
            sn.nodeId = dom.frontId(sn);
            if (sid) dom.markPub(sid, sn, !!(sn.children && sn.children.length));
            if (sn.children) {
                for (var i = 0; i < sn.children.length; i++) dom.assignSynthFront(sn.children[i], sid);
            }
            if (sn.pseudoElements) {
                for (var j = 0; j < sn.pseudoElements.length; j++) dom.assignSynthFront(sn.pseudoElements[j], sid);
            }
        },
        cloneSynth: function(sn, depth, assignFront, sid) {
            var willEmitKids = !!(sn.children && (depth === null || depth === undefined || depth === -1 || depth > 0));
            var nid = assignFront ? dom.frontId(sn) : (dom.isPub(sid, sn) ? (reg.frontIds.get(sn) || 0) : 0);
            if (assignFront && sid) dom.markPub(sid, sn, willEmitKids);
            var out = {
                nodeId: nid,
                backendNodeId: sn.backendNodeId,
                nodeType: sn.nodeType,
                nodeName: sn.nodeName,
                localName: sn.localName,
                nodeValue: sn.nodeValue,
                childNodeCount: sn.childNodeCount,
            };
            if (sn.attributes) out.attributes = sn.attributes.slice();
            if (sn.shadowRootType) out.shadowRootType = sn.shadowRootType;
            if (sn.pseudoType) out.pseudoType = sn.pseudoType;
            if (sn.pseudoElements) out.pseudoElements = sn.pseudoElements.map(function(p) { return dom.cloneSynth(p, 0, assignFront, sid); });
            if (willEmitKids) {
                var nd = (depth === null || depth === undefined || depth === -1) ? -1 : depth - 1;
                out.children = sn.children.map(function(c) { return dom.cloneSynth(c, nd, assignFront, sid); });
            }
            return out;
        },
        optionLabel: function(o) {
            var l = o.getAttribute('label');
            if (l) return l;
            return String(o.textContent || '').replace(/[\t\n\f\r ]+/g, ' ').trim();
        },
        detailsLabel: function() {
            var lang = String((typeof navigator !== 'undefined' && navigator.language) || '').toLowerCase();
            if (lang === 'zh-tw' || lang === 'zh-hk' || lang === 'zh-hant' || lang.indexOf('zh-hant-') === 0) return '\u8a73\u7d30\u8cc7\u8a0a';
            if (lang === 'zh' || lang.indexOf('zh-') === 0) return '\u8be6\u60c5';
            if (lang === 'ja' || lang.indexOf('ja-') === 0) return '\u8a73\u7d30';
            return 'Details';
        },
        markerPseudo: function(assignFront, sid) {
            var out = dom.markSynth({
                nodeId: 0, backendNodeId: dom.nextSynthId(), nodeType: 1, nodeName: '::marker',
                localName: '::marker', nodeValue: '', childNodeCount: 0, pseudoType: 'marker',
            });
            if (assignFront) {
                out.nodeId = dom.frontId(out);
                if (sid) dom.markPub(sid, out, false);
            }
            return out;
        },
        uaShadow: function(node) {
            var cacheKey = String(node.tagName || '') + '|' + String(node.type || '') + '|' + String(node.value == null ? '' : node.value) + '|' + String(!!node.open) + '|' + String(node.selectedIndex == null ? '' : node.selectedIndex);
            var cached = reg.uaCache.get(node);
            if (cached && cached.key === cacheKey) return cached.root;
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
                var container = function(extra, omitBidi) {
                    var attrs = {
                        id: 'text-field-container',
                        pseudo: '-webkit-textfield-decoration-container',
                    };
                    if (!omitBidi) attrs.style = 'unicode-bidi: normal;';
                    return S('div', attrs, [editor(), extra]);
                };
                if (type === 'text' || type === 'email' || type === 'tel' || type === 'url') {
                    if (node.hasAttribute('list') && type === 'text') {
                        var picker = S('div', {
                            'aria-hidden': 'true', id: 'picker',
                            pseudo: '-webkit-calendar-picker-indicator',
                            style: 'display: list-item; list-style: inside disclosure-open; counter-increment: list-item 0; block-size: 1em;',
                        });
                        if (dom.laidOut(node)) picker.pseudoElements = [dom.markerPseudo()];
                        root = [container(picker, node.hasAttribute('readonly'))];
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
                } else if (type === 'date') {
                    var lang = String((typeof navigator !== 'undefined' && navigator.language) || '').toLowerCase();
                    var isZh = lang === 'zh' || lang.indexOf('zh-') === 0;
                    var dm = /^(\d{4,})-(\d{2})-(\d{2})$/.exec(value);
                    var yVal = dm ? parseInt(dm[1], 10) : null;
                    var mVal = dm ? parseInt(dm[2], 10) : null;
                    var dVal = dm ? parseInt(dm[3], 10) : null;
                    var pad2 = function(n) { return n < 10 ? '0' + n : String(n); };
                    var pad4 = function(n) {
                        var s = String(n);
                        while (s.length < 4) s = '0' + s;
                        return s;
                    };
                    var dateField = function(pseudo, label, placeholder, min, max, numVal, textVal) {
                        var a = {
                            'aria-label': label,
                            'aria-placeholder': placeholder,
                            'aria-valuemax': String(max),
                            'aria-valuemin': String(min),
                            pseudo: pseudo,
                            role: 'spinbutton',
                        };
                        if (numVal !== null) {
                            a['aria-valuenow'] = String(numVal);
                            a['aria-valuetext'] = textVal;
                        }
                        return S('span', a, [T(numVal !== null ? textVal : placeholder)]);
                    };
                    var sep = function() {
                        return S('div', {pseudo: '-webkit-datetime-edit-text', style: 'unicode-bidi: normal;'}, [T('/')]);
                    };
                    var yF = dateField('-webkit-datetime-edit-year-field', isZh ? '\u5e74' : 'Year', isZh ? ' \u5e74 ' : 'yyyy', 1, 275760, yVal, yVal !== null ? pad4(yVal) : '');
                    var mF = dateField('-webkit-datetime-edit-month-field', isZh ? '\u6708' : 'Month', isZh ? '\u6708' : 'mm', 1, 12, mVal, mVal !== null ? pad2(mVal) : '');
                    var dF = dateField('-webkit-datetime-edit-day-field', isZh ? '\u65e5' : 'Day', isZh ? '\u65e5' : 'dd', 1, 31, dVal, dVal !== null ? pad2(dVal) : '');
                    var fields = isZh ? [yF, sep(), mF, sep(), dF] : [mF, sep(), dF, sep(), yF];
                    root = [S('div', {pseudo: '-internal-datetime-container', style: 'unicode-bidi: normal;'}, [
                        S('div', {
                            datetimeformat: isZh ? 'y/M/d' : 'M/d/y',
                            id: 'date-time-edit',
                            pseudo: '-webkit-datetime-edit',
                            style: 'unicode-bidi: normal;',
                        }, [
                            S('div', {pseudo: '-webkit-datetime-edit-fields-wrapper', style: 'unicode-bidi: normal;'}, fields),
                        ]),
                        S('div', {
                            'aria-haspopup': 'menu',
                            id: 'picker',
                            pseudo: '-webkit-calendar-picker-indicator',
                            role: 'button',
                            tabindex: '0',
                            title: isZh ? '\u663e\u793a\u65e5\u671f\u9009\u62e9\u5668' : 'Show date picker',
                        }),
                    ])];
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
                var fallback = S('summary', {}, [T(dom.detailsLabel())]);
                if (!summary && dom.laidOut(node)) fallback.pseudoElements = [dom.markerPseudo()];
                root = [S('slot', {id: 'details-summary'}, [fallback]),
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
            var sr = dom.markSynth({
                nodeId: 0, backendNodeId: dom.nextSynthId(), nodeType: 11, nodeName: '#document-fragment',
                localName: '', nodeValue: '', childNodeCount: root.length, children: root,
                shadowRootType: 'user-agent',
            });
            Object.defineProperty(sr, '__ditingHost', { value: node, configurable: true });
            for (var ri = 0; ri < root.length; ri++) {
                Object.defineProperty(root[ri], '__ditingParent', { value: sr, configurable: true });
            }
            reg.uaCache.set(node, { key: cacheKey, root: sr });
            return sr;
        },
        pseudoNodes: function(node, assignFront, sid) {
            var pseudos = [];
            try {
                if (!dom.laidOut(node)) return pseudos;
                var cs = getComputedStyle(node);
                var isDetailsSummary = node.tagName === 'SUMMARY' && node.parentElement &&
                    node.parentElement.tagName === 'DETAILS' && (function() {
                        for (var c = node.parentElement.firstElementChild; c; c = c.nextElementSibling) {
                            if (c.tagName === 'SUMMARY') return c === node;
                        }
                        return false;
                    })();
                var listItem = cs.display === 'list-item' ||
                    (isDetailsSummary && (cs.display === 'block' || cs.display === ''));
                if (listItem) {
                    var lst = cs.listStyleType;
                    var lsi = cs.listStyleImage;
                    if (!(lst === 'none' && (!lsi || lsi === 'none'))) {
                        pseudos.push(dom.markerPseudo(assignFront, sid));
                    }
                }
            } catch (e) {}
            return pseudos;
        },
        isWhitespaceText: function(node) {
            return node && node.nodeType === 3 && String(node.nodeValue || '').trim() === '';
        },
        describeTree: function(node, frameId, depth, pierce, assignFront, fresh, includeWs, sid) {
            if (node && node.__ditingSynth) {
                return dom.cloneSynth(node, depth, assignFront, sid);
            }
            var keepWs = includeWs !== false;
            var type = node.nodeType;
            var hiddenWs = !keepWs && dom.isWhitespaceText(node);
            var nid = hiddenWs ? 0 : (assignFront ? dom.frontId(node) : (dom.isPub(sid, node) ? (reg.frontIds.get(node) || 0) : 0));
            var visibleKids = [];
            if (node.childNodes) {
                for (var k = 0; k < node.childNodes.length; k++) {
                    var ch = node.childNodes[k];
                    if (!keepWs && dom.isWhitespaceText(ch)) continue;
                    visibleKids.push(ch);
                }
            }
            var singleTextChild = (type === 1 && visibleKids.length === 1 && visibleKids[0].nodeType === 3);
            var willEmitKids = !!(depth !== null && depth !== undefined && (depth === -1 || depth > 0 || (depth === 0 && singleTextChild)) && node.childNodes);
            if (assignFront && sid && !hiddenWs) dom.markPub(sid, node, willEmitKids);
            var out = {
                nodeId: nid,
                backendNodeId: dom.id(node, fresh),
                nodeType: type,
                nodeName: node.nodeName,
                localName: node.localName || '',
                nodeValue: node.nodeValue == null ? '' : String(node.nodeValue),
                childNodeCount: visibleKids.length,
            };
            if (type === 1) {
                var attributes = [];
                for (var i = 0; node.attributes && i < node.attributes.length; i++) {
                    attributes.push(node.attributes[i].name, node.attributes[i].value);
                }
                out.attributes = attributes;
                if (frameId && node === doc.documentElement) out.frameId = frameId;
                if (pierce) {
                    var srNode = node.shadowRoot || node._shadowRoot;
                    if (srNode) {
                        var sr = dom.describeTree(srNode, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront, undefined, keepWs, sid);
                        sr.shadowRootType = srNode.mode || 'open';
                        out.shadowRoots = [sr];
                    }
                }
                if (pierce && !out.shadowRoots) {
                    var ua = dom.uaShadow(node);
                    if (ua) {
                        if (assignFront) dom.assignSynthFront(ua, sid);
                        out.shadowRoots = [dom.cloneSynth(ua, -1, assignFront, sid)];
                    }
                }
                var pe = dom.pseudoNodes(node, assignFront, sid);
                if (pe.length) out.pseudoElements = pe;
                if (node.tagName === 'TEMPLATE' && node.content) {
                    out.templateContent = dom.describeTree(node.content, null, 0, pierce, assignFront, undefined, keepWs, sid);
                }
                if (node.tagName === 'IFRAME' || node.tagName === 'FRAME') {
                    var fNid = globalThis._nodeId ? globalThis._nodeId(node) : undefined;
                    if (fNid !== undefined && fNid !== null) {
                        out.frameId = 'iframe-' + fNid;
                    }
                    if (pierce && node.tagName === 'IFRAME') {
                        try {
                            var fdoc = node.contentDocument;
                            if (fdoc) {
                                out.contentDocument = dom.describeTree(fdoc, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront, undefined, keepWs, sid);
                            }
                        } catch (e) {}
                    }
                }
            } else if (type === 9) {
                out.documentURL = node.URL || '';
                out.baseURL = node.baseURI || '';
                out.xmlVersion = '';
                out.compatibilityMode = node.compatMode === 'BackCompat' ? 'QuirksMode' : 'NoQuirksMode';
            } else if (type === 10) {
                out.publicId = node.publicId || '';
                out.systemId = node.systemId || '';
            } else if (type === 11 && (node.mode === 'open' || node.mode === 'closed')) {
                out.shadowRootType = node.mode;
            }
            if (willEmitKids) {
                var nextDepth = depth === -1 ? -1 : Math.max(0, depth - 1);
                var children = [];
                for (var c = 0; c < visibleKids.length; c++) {
                    children.push(dom.describeTree(visibleKids[c], frameId, nextDepth, pierce, assignFront, undefined, keepWs, sid));
                }
                out.children = children;
            }
            return out;
        },
        // `fresh` is the number the hub reserved for this call: a node
        // without one takes it.
        describe: function(node, frameId, fresh, depth, pierce, includeWs, sid) {
            return dom.describeTree(node, frameId, depth, !!pierce, false, fresh, includeWs, sid);
        },
        visibleChildren: function(node, includeWs) {
            var keepWs = includeWs !== false;
            var kids = [];
            if (node && node.childNodes) {
                for (var i = 0; i < node.childNodes.length; i++) {
                    var ch = node.childNodes[i];
                    if (!keepWs && dom.isWhitespaceText(ch)) continue;
                    kids.push(ch);
                }
            }
            return kids;
        },
        findIframeForDoc: function(targetDoc) {
            if (!targetDoc || targetDoc === doc) return null;
            var stack = [doc];
            while (stack.length) {
                var cur = stack.pop();
                if (cur && cur.nodeType === 1) {
                    if (cur.tagName === 'IFRAME' || cur.tagName === 'FRAME') {
                        try {
                            var __h = globalThis.__diting_cdp && globalThis.__diting_cdp.iframeHandles ? globalThis.__diting_cdp.iframeHandles(cur) : null;
                            if (cur.contentDocument === targetDoc || (__h && __h.doc === targetDoc)) return cur;
                        } catch (e) {}
                    }
                    var sr = cur.shadowRoot || cur._shadowRoot;
                    if (sr) stack.push(sr);
                }
                if (cur && cur.childNodes) {
                    for (var i = cur.childNodes.length - 1; i >= 0; i--) stack.push(cur.childNodes[i]);
                }
            }
            return null;
        },
        describePreserving: function(node, frameId, includeWs, sid, forceFrameDoc) {
            if (node && node.__ditingSynth) return dom.cloneSynth(node, -1, true, sid);
            var desc = dom.describeTree(node, frameId, 0, false, true, undefined, includeWs, sid);
            if (node && node.nodeType === 1) {
                var sr = node.shadowRoot || node._shadowRoot;
                if (sr && dom.isPub(sid, sr)) {
                    var srDesc = dom.describePreserving(sr, null, includeWs, sid, null);
                    srDesc.shadowRootType = sr.mode || 'open';
                    desc.shadowRoots = [srDesc];
                } else {
                    var cachedUa = reg.uaCache.get(node);
                    if (cachedUa && dom.isPub(sid, cachedUa.root)) {
                        desc.shadowRoots = [dom.cloneSynth(cachedUa.root, -1, true, sid)];
                    }
                }
                if (node.tagName === 'TEMPLATE' && node.content && dom.isExp(sid, node.content)) {
                    desc.templateContent = dom.describePreserving(node.content, null, includeWs, sid, null);
                }
                if (node.tagName === 'IFRAME' || node.tagName === 'FRAME') {
                    var fNid = globalThis._nodeId ? globalThis._nodeId(node) : undefined;
                    if (fNid !== undefined && fNid !== null) {
                        desc.frameId = 'iframe-' + fNid;
                    }
                    if (node.tagName === 'IFRAME') {
                        try {
                            var fdoc = (forceFrameDoc && forceFrameDoc.frame === node) ? forceFrameDoc.doc : node.contentDocument;
                            if (fdoc && ((forceFrameDoc && forceFrameDoc.frame === node) || dom.isPub(sid, fdoc))) {
                                desc.contentDocument = dom.describePreserving(fdoc, null, includeWs, sid, null);
                            }
                        } catch (e) {}
                    }
                }
            }
            if (dom.isExp(sid, node)) {
                var kids = dom.visibleChildren(node, includeWs);
                desc.children = kids.map(function(c) {
                    return dom.describePreserving(c, frameId, includeWs, sid, forceFrameDoc);
                });
                dom.markPub(sid, node, true);
            }
            return desc;
        },
        publishPath: function(sid, target, frameId, includeWs) {
            var keepWs = includeWs !== false;
            if (!target) return { nodeId: 0, events: [] };
            if (!target.__ditingSynth && !keepWs && dom.isWhitespaceText(target)) {
                return { nodeId: 0, events: [] };
            }
            if (dom.isPub(sid, target)) {
                return { nodeId: dom.frontId(target), events: [] };
            }
            function stepUp(n) {
                if (!n) return null;
                if (n.__ditingSynth) {
                    if (n.__ditingParent) return { parent: n.__ditingParent, kind: 'synthChild' };
                    if (n.__ditingHost) return { parent: n.__ditingHost, kind: 'uaShadow' };
                    return null;
                }
                if (n.parentNode) return { parent: n.parentNode, kind: 'child' };
                if (n.nodeType === 11 && n.host) return { parent: n.host, kind: 'shadow' };
                if (n.nodeType === 9 && n !== doc) {
                    var fr = dom.findIframeForDoc(n);
                    if (fr) return { parent: fr, kind: 'frame' };
                }
                return null;
            }
            var chain = [];
            var cur = target;
            var anchor = null;
            while (cur) {
                if (dom.isPub(sid, cur)) { anchor = cur; break; }
                var st = stepUp(cur);
                if (!st) break;
                chain.push({ node: cur, parent: st.parent, kind: st.kind });
                cur = st.parent;
            }
            var events = [];
            if (!anchor) {
                var det = dom.describeTree(target, frameId, 0, false, true, undefined, keepWs, sid);
                events.push({ method: 'DOM.setChildNodes', params: { parentId: 0, nodes: [det] } });
                return { nodeId: dom.frontId(target), events: events };
            }
            chain.reverse();
            for (var i = 0; i < chain.length; i++) {
                var item = chain[i];
                if (dom.isPub(sid, item.node)) continue;
                var p = item.parent;
                if (item.kind === 'child') {
                    var kids = dom.visibleChildren(p, keepWs);
                    var nodes = kids.map(function(c) {
                        return dom.isPub(sid, c)
                            ? dom.describePreserving(c, frameId, keepWs, sid, null)
                            : dom.describeTree(c, frameId, 0, false, true, undefined, keepWs, sid);
                    });
                    dom.markPub(sid, p, true);
                    events.push({ method: 'DOM.setChildNodes', params: { parentId: dom.frontId(p), nodes: nodes } });
                } else if (item.kind === 'shadow') {
                    var srDesc = dom.describeTree(item.node, null, 0, false, true, undefined, keepWs, sid);
                    srDesc.shadowRootType = item.node.mode || 'open';
                    events.push({ method: 'DOM.shadowRootPushed', params: { hostId: dom.frontId(p), root: srDesc } });
                } else if (item.kind === 'uaShadow') {
                    var uaDesc = dom.cloneSynth(item.node, -1, true, sid);
                    events.push({ method: 'DOM.shadowRootPushed', params: { hostId: dom.frontId(p), root: uaDesc } });
                } else if (item.kind === 'synthChild') {
                    var skids = (p.children || []).map(function(c) { return dom.cloneSynth(c, 0, true, sid); });
                    dom.markPub(sid, p, true);
                    events.push({ method: 'DOM.setChildNodes', params: { parentId: dom.frontId(p), nodes: skids } });
                } else if (item.kind === 'frame') {
                    var gp = p.parentNode;
                    if (gp && dom.isPub(sid, gp)) {
                        var gkids = dom.visibleChildren(gp, keepWs);
                        var gnodes = gkids.map(function(c) {
                            return dom.describePreserving(c, frameId, keepWs, sid, { frame: p, doc: item.node });
                        });
                        dom.markPub(sid, gp, true);
                        events.push({ method: 'DOM.setChildNodes', params: { parentId: dom.frontId(gp), nodes: gnodes } });
                    } else {
                        var fdesc = dom.describeTree(item.node, null, 0, false, true, undefined, keepWs, sid);
                        events.push({ method: 'DOM.setChildNodes', params: { parentId: 0, nodes: [fdesc] } });
                    }
                }
            }
            return { nodeId: dom.frontId(target), events: events };
        },
        requestChildren: function(sid, node, depth, pierce, frameId, includeWs) {
            var keepWs = includeWs !== false;
            var events = [];
            function walk(cur, d) {
                if (!cur || !dom.isPub(sid, cur)) return;
                var kids = dom.visibleChildren(cur, keepWs);
                if (!dom.isExp(sid, cur)) {
                    var childDepth = d === -1 ? -1 : Math.max(0, d - 1);
                    var nodes = kids.map(function(c) {
                        return dom.describeTree(c, frameId, childDepth, pierce, true, undefined, keepWs, sid);
                    });
                    dom.markPub(sid, cur, true);
                    events.push({ parentId: dom.frontId(cur), nodes: nodes });
                    return;
                }
                if (d === -1 || d > 1) {
                    var nextD = d === -1 ? -1 : d - 1;
                    for (var i = 0; i < kids.length; i++) walk(kids[i], nextD);
                }
            }
            walk(node, depth);
            return events;
        },
        id: function(node) {
            var wrap = globalThis.__diting_cdp && globalThis.__diting_cdp.wrapNodeById;
            if (node && !node.__ditingSynth && typeof globalThis._nodeId === 'function' && typeof wrap === 'function') {
                var nid = globalThis._nodeId(node);
                if (typeof nid === 'number' && nid >= 0 && wrap(nid) === node) {
                    var direct = reg.docBase + nid * 2;
                    if (direct + 2 > reg.backendNext) reg.backendNext = direct + 2;
                    return direct;
                }
            }
            var id = reg.synthIds.get(node);
            if (!id) {
                id = dom.nextSynthId();
                reg.synthIds.set(node, id);
                reg.synthNodes[id] = node;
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
    if (__cdp) __cdp.dom = dom;
    return dom;
})