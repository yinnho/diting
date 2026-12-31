//! Cross-realm `top_global` / patch-slot helpers for WebIDL callbacks and
//! Fast API slow paths that may execute while V8 is entered in an iframe
//! `child_ctx` (e.g. `CanvasRenderingContext2D`, `Node.prototype.textContent`,
//! or cross-realm DOM/scroll/CSSOM accessors).

use v8::Local;

use crate::webidl::finalize::finalize_window::read_patch_slot;

/// Resolve the top-level realm global from `scope`, avoiding extra lookups
/// whenever no child iframes exist in the current isolate.
#[inline]
pub(crate) fn top_global_of<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let cur_g = scope.get_current_context().global(scope);
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return cur_g;
    }
    super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g)
}

/// Read a `top_global` patch-slot entry safely even when `scope` is entered in
/// an iframe `child_ctx`.
#[inline]
pub(crate) fn read_top_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if !idx_val.is_int32() {
        return Some(Local::new(scope, idx_val));
    }
    let cur_g = scope.get_current_context().global(scope);
    let top_g = top_global_of(scope);
    if cur_g.strict_equals(top_g.into()) {
        return read_patch_slot(scope, idx_val);
    }
    let top_ctx = top_g.get_creation_context(scope)?;
    let tscope = &mut v8::ContextScope::new(scope, top_ctx);
    read_patch_slot(tscope, idx_val)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::atomic::Ordering;

    use diting_dom::DomTree;

    use crate::webidl::core::v8_util::{priv_set, prop_obj};
    use crate::webidl::cssom::css_decl;
    use crate::webidl::dom::domcore_elem_attr::FAST_EL_SET_ATTR_HITS;
    use crate::webidl::dom::domcore_elem_fast_api as dfa;
    use crate::webidl::perf::perf_api::FAST_PERF_NOW_HITS;
    use crate::webidl::security::trusted_types_sinks::ext as tt;

    fn boot_full_vm_ex(with_mock_csp: bool) -> diting_runtime::Vm {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
        });
        if with_mock_csp {
            vm.eval_string(
                r#"
                globalThis.__mockOps = {
                    op_fetch_url: () => null,
                    op_csp_check_policy: (reqJson, _a, kind) => {
                        if (kind !== '__csp_check_iframe__') return '';
                        const req = JSON.parse(reqJson);
                        const hasTt = (req.metaPolicies || []).some((p) => p.includes('require-trusted-types-for'));
                        const isTt = req.kind === 'tt-sink' && hasTt;
                        return JSON.stringify({ blocked: isTt, ttEnforced: isTt, ttReportOnly: false, violations: [] });
                    },
                };
                "#,
            )
            .unwrap();
        }
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if with_mock_csp && let Some(ops) = prop_obj(scope, g, "__mockOps") {
                priv_set(scope, g, crate::webidl::core::v8_util::PRIV_OPS, ops.into());
            }
            crate::webidl::run_diting_init(scope, g, true);
            if with_mock_csp {
                crate::webidl::security::csp_report::ensure_ops_fetch_hooked(scope, g);
            }
        });
        vm
    }

    #[derive(Clone, Copy)]
    struct HitSnapshot {
        perf_now: usize,
        node_type: usize,
        is_connected: usize,
        node_value_set: usize,
        text_content_set: u64,
        node_contains: usize,
        has_child_nodes: usize,
        class_name_set: usize,
        id_set: usize,
        set_attr: usize,
        set_attr_ns: usize,
        rm_attr: usize,
        rm_attr_ns: usize,
        has_attr: usize,
        has_attrs: usize,
        matches: usize,
        child_elem_count: usize,
        append: usize,
        remove: usize,
        cd_data_set: usize,
        input_checked_set: usize,
        input_value_set: usize,
        dtl_add: usize,
        dtl_remove: usize,
        dtl_contains: usize,
        dtl_length: usize,
        css_set_prop: usize,
        css_csstext: usize,
        css_hot_prop: usize,
        domrect: usize,
    }

    fn snap_hits() -> HitSnapshot {
        let dtl = dfa::dtl_hit_counts();
        HitSnapshot {
            perf_now: FAST_PERF_NOW_HITS.load(Ordering::Relaxed),
            node_type: dfa::EXTRA_FAST_HIT_COUNTS[6].load(Ordering::Relaxed),
            is_connected: dfa::EXTRA_FAST_HIT_COUNTS[7].load(Ordering::Relaxed),
            node_value_set: dfa::CORE_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            text_content_set: tt::TT_TC_FAST_HITS.load(Ordering::Relaxed),
            node_contains: dfa::GEOM_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            has_child_nodes: dfa::CORE_FAST_HIT_COUNTS[4].load(Ordering::Relaxed),
            class_name_set: dfa::CORE_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            id_set: dfa::CORE_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            set_attr: FAST_EL_SET_ATTR_HITS.load(Ordering::Relaxed),
            set_attr_ns: dfa::EXTRA_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            rm_attr: dfa::CORE_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            rm_attr_ns: dfa::EXTRA_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            has_attr: dfa::GEOM_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            has_attrs: dfa::GEOM_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            matches: dfa::GEOM_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            child_elem_count: dfa::CORE_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
            append: dfa::CORE_FAST_HIT_COUNTS[6].load(Ordering::Relaxed),
            remove: dfa::EXTRA_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            cd_data_set: dfa::EXTRA_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            input_checked_set: dfa::EXTRA_FAST_HIT_COUNTS[4].load(Ordering::Relaxed),
            input_value_set: dfa::EXTRA_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
            dtl_add: dtl[0],
            dtl_remove: dtl[1],
            dtl_contains: dfa::dtl_contains_fast_hits(),
            dtl_length: dtl[2],
            css_set_prop: css_decl::fast_api::FAST_CSS_SET_PROP_HITS.load(Ordering::Relaxed),
            css_csstext: css_decl::fast_api::FAST_CSS_CSSTEXT_HITS.load(Ordering::Relaxed),
            css_hot_prop: css_decl::props_fast::FAST_HOT_PROP_HITS.load(Ordering::Relaxed),
            domrect: dfa::GEOM_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
        }
    }

    #[test]
    fn top_realm_fast_api_hit_rates_including_wave17a_additions() {
        let mut vm = boot_full_vm_ex(false);
        let setup = vm
            .eval_string(
                r#"
                (() => {
                    globalThis.__bench = function(n) {
                        const doc = document;
                        const parent = doc.createElement('div');
                        doc.body.appendChild(parent);
                        const el = doc.createElement('div');
                        el.className = 'seed';
                        const child = doc.createElement('span');
                        parent.appendChild(el);
                        parent.appendChild(child);
                        const txt = doc.createTextNode('init');
                        el.appendChild(txt);
                        const svg = doc.createElementNS('http://www.w3.org/2000/svg', 'circle');
                        parent.appendChild(svg);
                        const inp = doc.createElement('input');
                        inp.type = 'text';
                        parent.appendChild(inp);
                        const chk = doc.createElement('input');
                        chk.type = 'checkbox';
                        parent.appendChild(chk);
                        const cl = el.classList;
                        const st = el.style;
                        const rect = new DOMRect(1, 2, 30, 40);
                        const mov = doc.createElement('b');

                        let acc = 0;
                        for (let i = 0; i < n; i++) {
                            acc += performance.now() >= 0 ? 1 : 0;
                            acc += el.nodeType;
                            acc += el.isConnected ? 1 : 0;
                            txt.nodeValue = (i & 1) ? 'a' : 'b';
                            child.textContent = (i & 1) ? 'x' : 'y';
                            acc += parent.contains(el) ? 1 : 0;
                            acc += parent.hasChildNodes() ? 1 : 0;
                            el.className = (i & 1) ? 'foo bar' : 'foo baz';
                            el.id = (i & 1) ? 'id1' : 'id2';
                            svg.setAttribute('cx', (i & 63) + 0.5);
                            svg.setAttribute('aria-label', (i & 1) ? 'x-axis' : 'y-axis');
                            el.setAttributeNS(null, 'data-ns', (i & 1) ? '1' : '2');
                            acc += el.hasAttribute('data-ns') ? 1 : 0;
                            acc += el.hasAttributes() ? 1 : 0;
                            acc += el.matches('.foo') ? 1 : 0;
                            el.removeAttribute('data-rm');
                            el.removeAttributeNS(null, 'data-ns');
                            acc += parent.childElementCount;
                            parent.append(mov);
                            mov.remove();
                            txt.data = (i & 1) ? 'd1' : 'd2';
                            chk.checked = (i & 1) === 0;
                            acc += chk.checked ? 1 : 0;
                            inp.value = (i & 1) ? 'v1' : 'v2';
                            cl.add('tok');
                            acc += cl.contains('tok') ? 1 : 0;
                            acc += cl.length;
                            cl.remove('tok');
                            st.setProperty('width', (i & 31) + 'px');
                            st.cssText = 'display: block;';
                            st.display = (i & 1) ? 'block' : 'none';
                            acc += rect.x + rect.width;
                        }
                        parent.remove();
                        return acc > 0 ? 'OK' : 'BAD';
                    };
                    globalThis.__bench(5000);
                    return 'READY';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "READY");

        const N: usize = 6_000;
        let before = snap_hits();
        let res = vm.eval_string(&format!("globalThis.__bench({N})")).unwrap();
        let after = snap_hits();
        assert_eq!(res, "OK");

        let rows: [(&str, usize, usize); 29] = [
            ("Performance.now", after.perf_now - before.perf_now, N),
            ("Node.nodeType", after.node_type - before.node_type, N),
            (
                "Node.isConnected",
                after.is_connected - before.is_connected,
                N,
            ),
            (
                "Node.nodeValue=",
                after.node_value_set - before.node_value_set,
                N,
            ),
            (
                "Node.textContent=",
                (after.text_content_set - before.text_content_set) as usize,
                N,
            ),
            (
                "Node.contains",
                after.node_contains - before.node_contains,
                N,
            ),
            (
                "Node.hasChildNodes",
                after.has_child_nodes - before.has_child_nodes,
                N,
            ),
            (
                "Element.className=",
                after.class_name_set - before.class_name_set,
                N,
            ),
            ("Element.id=", after.id_set - before.id_set, N),
            (
                "Element.setAttribute(flt+ar)",
                after.set_attr - before.set_attr,
                2 * N,
            ),
            (
                "Element.setAttributeNS",
                after.set_attr_ns - before.set_attr_ns,
                N,
            ),
            ("Element.removeAttribute", after.rm_attr - before.rm_attr, N),
            (
                "Element.removeAttributeNS",
                after.rm_attr_ns - before.rm_attr_ns,
                N,
            ),
            ("Element.hasAttribute", after.has_attr - before.has_attr, N),
            (
                "Element.hasAttributes",
                after.has_attrs - before.has_attrs,
                N,
            ),
            ("Element.matches", after.matches - before.matches, N),
            (
                "Element.childElementCount",
                after.child_elem_count - before.child_elem_count,
                N,
            ),
            ("Element.append", after.append - before.append, N),
            ("Element.remove", after.remove - before.remove, N),
            (
                "CharacterData.data=",
                after.cd_data_set - before.cd_data_set,
                N,
            ),
            (
                "HTMLInputElement.checked=",
                after.input_checked_set - before.input_checked_set,
                N,
            ),
            (
                "HTMLInputElement.value=",
                after.input_value_set - before.input_value_set,
                N,
            ),
            ("DOMTokenList.add", after.dtl_add - before.dtl_add, N),
            (
                "DOMTokenList.remove",
                after.dtl_remove - before.dtl_remove,
                N,
            ),
            (
                "DOMTokenList.contains",
                after.dtl_contains - before.dtl_contains,
                N,
            ),
            (
                "DOMTokenList.length",
                after.dtl_length - before.dtl_length,
                N,
            ),
            (
                "CSSStyleDecl.setProperty",
                after.css_set_prop - before.css_set_prop,
                N,
            ),
            (
                "CSSStyleDecl.cssText=",
                after.css_csstext - before.css_csstext,
                N,
            ),
            (
                "CSSStyleDecl.display=",
                after.css_hot_prop - before.css_hot_prop,
                N,
            ),
        ];
        let mut failed = Vec::new();
        for (label, hits, expected) in rows {
            eprintln!("  {label:<28} {hits:>6}/{expected}");
            if hits < (expected * 80) / 100 {
                failed.push(format!("{label}: {hits}/{expected}"));
            }
        }
        let rect_hits = after.domrect - before.domrect;
        eprintln!("  {:<28} {:>6}/{}", "DOMRect.x+width", rect_hits, 2 * N);
        if rect_hits < (2 * N * 80) / 100 {
            failed.push(format!("DOMRect: {rect_hits}/{}", 2 * N));
        }
        assert!(failed.is_empty(), "low Fast API hit rates: {failed:?}");
    }

    #[test]
    fn iframe_dom_svg_observers_scroll_and_trusted_types_parity() {
        let mut vm = boot_full_vm_ex(true);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const iw = fr.contentWindow;
                    const idoc = fr.contentDocument;

                    const inner = iw.eval(`
                        (() => {
                            const div = document.createElement('div');
                            document.body.appendChild(div);

                            // SVG float setAttribute parity against JS String(f)
                            const svg = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
                            for (const v of [0, -0, 1, -42, 0.5, 123.456789, 0.1 + 0.2, 1e-6, 1e-7, 1e15, 1e21, NaN, Infinity]) {
                                svg.setAttribute('cx', v);
                                if (svg.getAttribute('cx') !== String(v)) {
                                    throw new Error('float setAttribute mismatch for ' + v + ': got ' + svg.getAttribute('cx'));
                                }
                            }
                            if (svg.namespaceURI !== 'http://www.w3.org/2000/svg') throw new Error('svg ns mismatch');
                            if (div.namespaceURI !== 'http://www.w3.org/1999/xhtml') throw new Error('html ns mismatch');

                            // Cached Attr detachment on removeAttribute
                            div.setAttribute('data-det', '1');
                            const attrNode = div.getAttributeNode('data-det');
                            if (!attrNode || attrNode.ownerElement !== div) throw new Error('attrNode missing');
                            div.removeAttribute('data-det');
                            if (attrNode.ownerElement !== null) throw new Error('cached Attr not detached!');

                            // MutationObserver records inside iframe
                            const records = [];
                            const mo = new MutationObserver((rs) => { for (const r of rs) records.push(r.type + ':' + (r.attributeName || '')); });
                            mo.observe(div, { attributes: true, childList: true, characterData: true, subtree: true });
                            div.setAttribute('data-mo', 'v1');
                            div.className = 'c1';
                            div.classList.add('c2');
                            div.style.display = 'flex';
                            const sp = document.createElement('span');
                            div.append(sp);
                            const tx = document.createTextNode('hi');
                            sp.appendChild(tx);
                            tx.nodeValue = 'bye';
                            sp.remove();
                            for (const r of mo.takeRecords()) records.push(r.type + ':' + (r.attributeName || ''));
                            mo.disconnect();
                            if (!records.includes('attributes:data-mo') || !records.includes('attributes:class')
                                || !records.includes('attributes:style') || !records.includes('childList:')
                                || !records.includes('characterData:')) {
                                throw new Error('missing MO records: ' + JSON.stringify(records));
                            }

                            // Detached SVG append + childElementCount + hasChildNodes inside iframe
                            const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
                            for (let i = 0; i < 100; i++) {
                                const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
                                p.setAttribute('d', 'M0,0L' + i + ',' + (i + 0.5));
                                g.append(p);
                            }
                            if (g.childElementCount !== 100 || !g.hasChildNodes()) {
                                throw new Error('detached svg append failed: ' + g.childElementCount);
                            }

                            // Iframe scrollTop writes resolve top_global cleanly without throwing
                            document.documentElement.scrollTop = 0;
                            div.scrollTop = 0;

                            // Trusted Types test harness prepared before meta CSP
                            globalThis.__runTtTest = function() {
                                const sc = document.createElement('script');
                                let errAttr = 'NO_THROW';
                                try {
                                    sc.setAttribute('src', 'https://evil.test/x.js');
                                } catch (e) {
                                    errAttr = (e && e.name) + ':' + (e && e.message);
                                }
                                let errAttrNs = 'NO_THROW';
                                try {
                                    sc.setAttributeNS(null, 'src', 'https://evil.test/y.js');
                                } catch (e) {
                                    errAttrNs = (e && e.name) + ':' + (e && e.message);
                                }
                                sc.setAttributeNS(null, 'SRC', 'https://ok.test/upper.js');
                                if (sc.getAttributeNS(null, 'SRC') !== 'https://ok.test/upper.js') {
                                    throw new Error('uppercase setAttributeNS should succeed');
                                }
                                const isTe = (s) => s.startsWith('TypeError:') && s.includes('requires');
                                if (!isTe(errAttr) || !isTe(errAttrNs)) {
                                    throw new Error('TT enforcement missed: ' + JSON.stringify({ errAttr, errAttrNs }));
                                }
                                return 'TT_OK';
                            };
                            return 'INNER_OK';
                        })()
                    `);
                    if (inner !== 'INNER_OK') throw new Error('inner=' + inner);

                    const meta = idoc.createElement('meta');
                    meta.setAttribute('http-equiv', 'Content-Security-Policy');
                    meta.setAttribute('content', "require-trusted-types-for 'script'");
                    idoc.head.appendChild(meta);
                    const ttOut = iw.__runTtTest();
                    fr.remove();
                    return ttOut;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "TT_OK");
    }
}
