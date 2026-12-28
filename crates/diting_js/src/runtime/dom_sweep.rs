//! Incremental parser CSP sweep and native DOM/frame queries on [`super::JsRuntime`]
//! (split out of `runtime/eval.rs`).

impl super::JsRuntime {
    /// Pure-Rust incremental parser CSP sweep up to `ceiling` (replacing the O(N²)
    /// JS `sweepParserCsp(ceiling)` `querySelectorAll('*')` scan per classic script).
    /// Evaluates `<style>`, `on*`, `[style]`, and `<link rel="stylesheet">` directly
    /// against `JsState::csp` and only enters V8 when an element is blocked, has a
    /// violation to dispatch, has markup `on*` handlers, or needs parser-styled set
    /// removal.
    pub fn sweep_parser_csp_incremental(
        &mut self,
        ceiling: u32,
        style_pos: &std::collections::HashMap<u32, (u32, u32)>,
        parser_styled_nids: &std::collections::HashSet<u32>,
        swept_nids: &mut std::collections::HashSet<u32>,
        done_link_nids: &mut Vec<u32>,
        checked_style_urls: &mut std::collections::HashSet<String>,
    ) {
        if self.has_csp_violations() {
            self.flush_csp_violations(None, 0, 0);
        }
        if ceiling == 0 || !self.has_csp() {
            return;
        }
        type StyleItem = (u32, String, Option<String>);
        type HandlerItem = (u32, Vec<(String, String)>);
        type StyledItem = (u32, String, bool);
        type LinkItem = (u32, String, Option<String>);

        let (doc_uri, referrer, base_url, doc_elem_meta_skip, styles, handlers, styled, links) = {
            let gs = self.state.borrow();
            let doc_uri = gs.document.url();
            let referrer = gs.document.referrer();
            let doc_url = url::Url::parse(&doc_uri).ok();
            let Some(dom) = gs.dom.as_ref() else {
                return;
            };
            let base_url = dom
                .query_selector("base[href]")
                .ok()
                .flatten()
                .and_then(|nid| dom.get_node(nid))
                .and_then(|n| n.get_attribute("href").map(str::to_string))
                .and_then(|href| {
                    doc_url
                        .as_ref()
                        .and_then(|d| d.join(&href).ok())
                        .or_else(|| url::Url::parse(&href).ok())
                })
                .or_else(|| doc_url.clone());

            let doc_elem_nid = dom
                .children(dom.document())
                .into_iter()
                .find(|&cid| dom.get_node(cid).is_some_and(|n| n.as_element().is_some()));

            let mut styles: Vec<StyleItem> = Vec::new();
            let mut handlers: Vec<HandlerItem> = Vec::new();
            let mut styled: Vec<StyledItem> = Vec::new();
            let mut links: Vec<LinkItem> = Vec::new();
            let mut saw_doc_elem_style = false;

            for nid in dom.descendants(dom.document()) {
                let raw = nid.raw();
                if raw >= ceiling || !swept_nids.insert(raw) {
                    continue;
                }
                let Some(node) = dom.get_node(nid) else {
                    continue;
                };
                let Some(el) = node.as_element() else {
                    continue;
                };
                let tag = el.local.as_str();
                if tag.eq_ignore_ascii_case("style") {
                    let txt = dom.text_content(nid);
                    let nonce = dom.effective_nonce(nid);
                    styles.push((raw, txt, nonce));
                }
                if let Some(attrs) = node.attrs() {
                    let mut on_attrs: Vec<(String, String)> = Vec::new();
                    for a in attrs {
                        let local = a.name.local.as_str();
                        if local.len() > 2 && local.as_bytes()[..2].eq_ignore_ascii_case(b"on") {
                            on_attrs.push((local.to_ascii_lowercase(), a.value.to_string()));
                        }
                    }
                    if !on_attrs.is_empty() {
                        handlers.push((raw, on_attrs));
                    }
                }
                if parser_styled_nids.contains(&raw)
                    && let Some(sv) = node.get_attribute("style").filter(|s| !s.is_empty())
                {
                    let is_de = doc_elem_nid == Some(nid);
                    if is_de {
                        saw_doc_elem_style = true;
                    }
                    styled.push((raw, sv.to_string(), is_de));
                }
                if tag.eq_ignore_ascii_case("link")
                    && let Some(rel) = node.get_attribute("rel")
                    && rel
                        .split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                    && let Some(href) = node
                        .get_attribute("href")
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                {
                    let nonce = dom.effective_nonce(nid);
                    links.push((raw, href.to_string(), nonce));
                }
            }

            let doc_elem_meta_skip = if saw_doc_elem_style {
                let mut mc = String::new();
                for nid in dom.descendants(dom.document()) {
                    let Some(node) = dom.get_node(nid) else {
                        continue;
                    };
                    let Some(el) = node.as_element() else {
                        continue;
                    };
                    if !el.local.as_str().eq_ignore_ascii_case("meta") {
                        continue;
                    }
                    let is_csp_meta = node
                        .get_attribute("http-equiv")
                        .is_some_and(|h| h.trim().eq_ignore_ascii_case("content-security-policy"));
                    if is_csp_meta
                        && let Some(c) = node
                            .get_attribute("content")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        if !mc.is_empty() {
                            mc.push_str(", ");
                        }
                        mc.push_str(c);
                    }
                }
                let ser = gs.csp.borrow().serialized_enforced();
                !mc.is_empty() && ser.trim() == mc
            } else {
                false
            };

            (
                doc_uri,
                referrer,
                base_url,
                doc_elem_meta_skip,
                styles,
                handlers,
                styled,
                links,
            )
        };

        let doc_url = url::Url::parse(&doc_uri).ok();

        // 1. `<style>` elements
        let mut blocked_style_nids: Vec<u32> = Vec::new();
        for (snid, txt, nonce) in styles {
            let (ok, has_v) = {
                let gs = self.state.borrow();
                let ctx = crate::security::ViolationCtx {
                    doc_url: doc_url.as_ref(),
                    doc_uri: &doc_uri,
                    referrer: &referrer,
                    source_file: "",
                    line: 0,
                    col: 0,
                };
                let mut csp = gs.csp.borrow_mut();
                let ok = csp.check_inline_and_record(ctx, "style", &txt, nonce.as_deref());
                let has_v = csp.has_pending_violations();
                (ok, has_v)
            };
            if !ok {
                blocked_style_nids.push(snid);
            }
            if has_v {
                let (l, c) = style_pos.get(&snid).copied().unwrap_or((0, 0));
                self.flush_csp_violations(Some(snid), l, c);
            }
        }
        if !blocked_style_nids.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                let (Some(k_chk), Some(k_blk)) = (
                    v8::String::new(tc, "_ditingStyleCspChecked"),
                    v8::String::new(tc, "_ditingCspBlockedStyle"),
                ) else {
                    return;
                };
                let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
                for snid in blocked_style_nids {
                    if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, snid as i32) {
                        let _ = el.set(tc, k_chk.into(), tr);
                        let _ = el.set(tc, k_blk.into(), tr);
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            });
        }

        // 2. Markup `on*` event handler attributes (0 elements on modern SPAs)
        if !handlers.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                let ops = diting_webidl::ops_obj(tc, g);
                let chk_fn = ops.and_then(|o| {
                    v8::String::new(tc, "op_csp_check_element")
                        .and_then(|k| o.get(tc, k.into()))
                        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                });
                let flush_fn =
                    diting_webidl::global_priv_get(tc, g, b"diting#g:flushCspViolations")
                        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok());
                let Some(k_mh) = v8::String::new(tc, "_ditingMarkupHandlerChecked") else {
                    return;
                };
                let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
                let kind_v: v8::Local<v8::Value> =
                    v8::String::new(tc, "script-attr").unwrap().into();
                let empty_v: v8::Local<v8::Value> = v8::String::empty(tc).into();
                for (hnid, on_attrs) in handlers {
                    let Some(el) = diting_webidl::wrap_elem_nid(tc, g, hnid as i32) else {
                        continue;
                    };
                    if el.get(tc, k_mh.into()).is_some_and(|v| v.boolean_value(tc)) {
                        continue;
                    }
                    for (an, av) in on_attrs {
                        let Some(ak) = v8::String::new(tc, &an) else {
                            continue;
                        };
                        if el.has(tc, ak.into()) == Some(true) {
                            let _ = el.set(tc, k_mh.into(), tr);
                            if let (Some(o), Some(cf), Some(av_v)) =
                                (ops, chk_fn, v8::String::new(tc, &av))
                            {
                                let _ = cf.call(tc, o.into(), &[kind_v, empty_v, av_v.into()]);
                            }
                            if let Some(ff) = flush_fn {
                                let _ = ff.call(tc, g.into(), &[el.into()]);
                            }
                        }
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            });
        }

        // 3. Parser-inserted `[style]` attributes
        let mut swept_styled_nids: Vec<u32> = Vec::new();
        for (elnid, sv, is_de) in styled {
            swept_styled_nids.push(elnid);
            if is_de && doc_elem_meta_skip {
                continue;
            }
            let (ok, has_v) = {
                let gs = self.state.borrow();
                let ctx = crate::security::ViolationCtx {
                    doc_url: doc_url.as_ref(),
                    doc_uri: &doc_uri,
                    referrer: &referrer,
                    source_file: "",
                    line: 0,
                    col: 0,
                };
                let mut csp = gs.csp.borrow_mut();
                let ok = csp.check_inline_and_record(ctx, "style-attr", &sv, None);
                let has_v = csp.has_pending_violations();
                if !ok && let Some(dom) = gs.dom.as_ref() {
                    let _ = dom.set_attribute_noted(diting_dom::NodeId::new(elnid), "style", "");
                }
                (ok, has_v)
            };
            if has_v {
                self.flush_csp_violations(Some(elnid), 0, 0);
            }
            let _ = ok;
        }
        if !swept_styled_nids.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                if let Some(ps) =
                    diting_webidl::global_priv_get(tc, g, b"diting#g:parserStyledNids")
                        .and_then(|v| v8::Local::<v8::Set>::try_from(v).ok())
                {
                    for elnid in swept_styled_nids {
                        let nv: v8::Local<v8::Value> =
                            v8::Integer::new_from_unsigned(tc, elnid).into();
                        let _ = ps.delete(tc, nv);
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            });
        }

        // 4. `<link rel="stylesheet">` elements
        for (lnid, href, nonce) in links {
            done_link_nids.push(lnid);
            let resolved = url::Url::parse(&href)
                .ok()
                .or_else(|| base_url.as_ref().and_then(|b| b.join(&href).ok()));
            let abs_str = resolved
                .as_ref()
                .map(|u| u.as_str().to_string())
                .unwrap_or_else(|| href.clone());
            if !checked_style_urls.insert(abs_str) {
                continue;
            }
            if let Some(target) = resolved {
                let has_v = {
                    let gs = self.state.borrow();
                    let ctx = crate::security::ViolationCtx {
                        doc_url: doc_url.as_ref(),
                        doc_uri: &doc_uri,
                        referrer: &referrer,
                        source_file: "",
                        line: 0,
                        col: 0,
                    };
                    let mut csp = gs.csp.borrow_mut();
                    let _ =
                        csp.check_url_and_record(ctx, "style", &target, nonce.as_deref(), false);
                    csp.has_pending_violations()
                };
                if has_v {
                    self.flush_csp_violations(Some(lnid), 0, 0);
                }
            }
        }
    }

    /// Mark already-swept `<link rel="stylesheet">` wrappers before `DOMContentLoaded`
    /// so `csp_iframe_d2`'s DCL `sweepParserCsp(0)` does not re-check them.
    pub fn finalize_parser_csp_sweep(&mut self, done_link_nids: &[u32]) {
        if done_link_nids.is_empty() {
            return;
        }
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(k_lk) = v8::String::new(tc, "_ditingLinkCspChecked") else {
                return;
            };
            let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
            for &lnid in done_link_nids {
                if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, lnid as i32) {
                    let _ = el.set(tc, k_lk.into(), tr);
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Resolve `document.querySelector(selector)` natively and read the matched
    /// element's DOM node ID directly from V8 `InternalField(0)`.
    pub fn query_selector_nid(&mut self, selector: &str) -> Option<u32> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let doc_k = v8::String::new(tc, "document")?;
            let doc_obj = global
                .get(tc, doc_k.into())
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let qs_k = v8::String::new(tc, "querySelector")?;
            let qs_fn = doc_obj
                .get(tc, qs_k.into())
                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())?;
            let sel_v: v8::Local<v8::Value> = v8::String::new(tc, selector)?.into();
            let res = qs_fn.call(tc, doc_obj.into(), &[sel_v]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            let el = v8::Local::<v8::Object>::try_from(res?).ok()?;
            let nid = diting_webidl::dom_wrapper::dom_node_nid(tc, el)?;
            u32::try_from(nid).ok()
        })
    }

    /// Collect the document `baseURI` (falling back to `location.href`) and,
    /// when `with_frames` is true, `(iframe_nid, child_doc_nid, child_base_url)`
    /// for all loaded `<iframe>`/`<frame>` elements (including nested frames and
    /// Shadow DOM hosts, BFS-capped) natively via V8 APIs + `dom_node_nid`.
    pub fn collect_frame_map_and_base(
        &mut self,
        with_frames: bool,
    ) -> (Option<String>, Vec<(u32, u32, String)>) {
        fn get_nonempty_str(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
            key: &str,
        ) -> Option<String> {
            v8::tc_scope!(let tc, scope);
            let k = v8::String::new(tc, key)?;
            let v = obj.get(tc, k.into());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            let v = v?;
            if !v.is_string() {
                return None;
            }
            let s = v.to_rust_string_lossy(tc);
            (!s.is_empty()).then_some(s)
        }

        fn get_obj_prop(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
            key: &str,
        ) -> Option<v8::Global<v8::Object>> {
            v8::tc_scope!(let tc, scope);
            let k = v8::String::new(tc, key)?;
            let v = obj.get(tc, k.into());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            let o = v8::Local::<v8::Object>::try_from(v?).ok()?;
            Some(v8::Global::new(tc, o))
        }

        fn positive_nid(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
        ) -> Option<u32> {
            diting_webidl::dom_wrapper::dom_node_nid(scope, obj)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
        }

        fn collect_frames_in_doc(
            scope: &mut v8::PinScope<'_, '_>,
            root: v8::Local<'_, v8::Object>,
        ) -> Vec<v8::Global<v8::Object>> {
            let mut out = Vec::new();
            let seen_roots = v8::Set::new(scope);
            let mut rq = std::collections::VecDeque::new();
            rq.push_back(v8::Global::new(scope, root));

            while let Some(r_g) = rq.pop_front() {
                if seen_roots.size() >= 128 {
                    break;
                }
                let r = v8::Local::new(scope, &r_g);
                if seen_roots.has(scope, r.into()).unwrap_or(false) {
                    continue;
                }
                let qsa_g = {
                    v8::tc_scope!(let tc, scope);
                    let Some(k) = v8::String::new(tc, "querySelectorAll") else {
                        continue;
                    };
                    let v = r.get(tc, k.into());
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                        continue;
                    }
                    let Some(f) = v.and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                    else {
                        continue;
                    };
                    v8::Global::new(tc, f)
                };
                let _ = seen_roots.add(scope, r.into());
                let qsa = v8::Local::new(scope, &qsa_g);

                // 1. Direct iframe/frame elements in this root
                {
                    v8::tc_scope!(let tc, scope);
                    if let Some(sel) = v8::String::new(tc, "iframe, frame") {
                        let res = qsa.call(tc, r.into(), &[sel.into()]);
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        } else if let Some(fs) =
                            res.and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        {
                            let len = v8::String::new(tc, "length")
                                .and_then(|k| fs.get(tc, k.into()))
                                .and_then(|v| v.uint32_value(tc))
                                .unwrap_or(0);
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                            } else {
                                for i in 0..len {
                                    if let Some(el) = fs
                                        .get_index(tc, i)
                                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                                    {
                                        out.push(v8::Global::new(tc, el));
                                    }
                                    if tc.has_caught() {
                                        diting_runtime::tc_reset_safe!(tc);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }

                // 2. Shadow DOM roots (BFS up to 4000 elements per root)
                let all_g = {
                    v8::tc_scope!(let tc, scope);
                    let Some(sel) = v8::String::new(tc, "*") else {
                        continue;
                    };
                    let res = qsa.call(tc, r.into(), &[sel.into()]);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                        continue;
                    }
                    let Some(all) = res.and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let len = v8::String::new(tc, "length")
                        .and_then(|k| all.get(tc, k.into()))
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                        continue;
                    }
                    (v8::Global::new(tc, all), len.min(4000))
                };
                let (all_handle, cap) = all_g;
                let all_obj = v8::Local::new(scope, &all_handle);
                for j in 0..cap {
                    v8::tc_scope!(let tc, scope);
                    let Some(el) = all_obj
                        .get_index(tc, j)
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                        continue;
                    };
                    let sr = v8::String::new(tc, "_shadowRoot")
                        .and_then(|k| el.get(tc, k.into()))
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        .or_else(|| {
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                            }
                            v8::String::new(tc, "shadowRoot")
                                .and_then(|k| el.get(tc, k.into()))
                                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        });
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                        continue;
                    }
                    if let Some(sr) = sr
                        && !seen_roots.has(tc, sr.into()).unwrap_or(false)
                    {
                        rq.push_back(v8::Global::new(tc, sr));
                    }
                }
            }
            out
        }

        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let Some(doc_g) = get_obj_prop(scope, global, "document") else {
                return (None, Vec::new());
            };
            let doc_obj = v8::Local::new(scope, &doc_g);
            let base = get_nonempty_str(scope, doc_obj, "baseURI").or_else(|| {
                get_obj_prop(scope, global, "location").and_then(|loc_g| {
                    let loc = v8::Local::new(scope, &loc_g);
                    get_nonempty_str(scope, loc, "href")
                })
            });
            if !with_frames {
                return (base, Vec::new());
            }

            let mut frames: Vec<(u32, u32, String)> = Vec::new();
            let seen = v8::Set::new(scope);
            let mut q = std::collections::VecDeque::new();
            q.push_back((doc_g, base.clone().unwrap_or_default(), 0usize));

            while let Some((cur_doc_g, pbase, depth)) = q.pop_front() {
                if frames.len() >= 64 {
                    break;
                }
                if depth > 4 {
                    continue;
                }
                let doc = v8::Local::new(scope, &cur_doc_g);
                if seen.has(scope, doc.into()).unwrap_or(false) {
                    continue;
                }
                let _ = seen.add(scope, doc.into());
                let ifs = collect_frames_in_doc(scope, doc);
                for f_g in ifs {
                    if frames.len() >= 64 {
                        break;
                    }
                    let f = v8::Local::new(scope, &f_g);
                    let Some(fnid) = positive_nid(scope, f) else {
                        continue;
                    };
                    let Some(cd_l) = diting_webidl::get_iframe_doc(scope, f) else {
                        continue;
                    };
                    let cd_g = v8::Global::new(scope, cd_l);
                    let cd = v8::Local::new(scope, &cd_g);
                    if seen.has(scope, cd.into()).unwrap_or(false) {
                        continue;
                    }
                    let dnid = positive_nid(scope, cd)
                        .or_else(|| {
                            get_obj_prop(scope, cd, "_root").and_then(|rg| {
                                let r = v8::Local::new(scope, &rg);
                                positive_nid(scope, r)
                            })
                        })
                        .or_else(|| {
                            get_obj_prop(scope, cd, "documentElement").and_then(|dg| {
                                let de = v8::Local::new(scope, &dg);
                                positive_nid(scope, de)
                            })
                        });
                    let Some(dnid) = dnid else {
                        continue;
                    };
                    let mut cbase = get_nonempty_str(scope, cd, "baseURI")
                        .or_else(|| get_nonempty_str(scope, cd, "_url"))
                        .or_else(|| get_nonempty_str(scope, cd, "URL"))
                        .unwrap_or_default();
                    if cbase.is_empty() || cbase == "about:blank" || cbase == "about:srcdoc" {
                        let src_raw = {
                            v8::tc_scope!(let tc, scope);
                            let mut out = String::new();
                            if let (Some(k_ga), Some(k_src)) = (
                                v8::String::new(tc, "getAttribute"),
                                v8::String::new(tc, "src"),
                            ) && let Some(ga) = f
                                .get(tc, k_ga.into())
                                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                                && let Some(v) = ga.call(tc, f.into(), &[k_src.into()])
                                && v.is_string()
                            {
                                out = v.to_rust_string_lossy(tc);
                            }
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                            }
                            out
                        };
                        let src = src_raw.trim();
                        if !src.is_empty() && src != "about:blank" {
                            cbase = url::Url::parse(&pbase)
                                .and_then(|b| b.join(src))
                                .or_else(|_| url::Url::parse(src))
                                .map(|u| u.to_string())
                                .unwrap_or_else(|_| pbase.clone());
                        } else {
                            cbase = pbase.clone();
                        }
                    }
                    frames.push((fnid, dnid, cbase.clone()));
                    q.push_back((cd_g, cbase, depth + 1));
                }
            }
            (base, frames)
        })
    }
}
