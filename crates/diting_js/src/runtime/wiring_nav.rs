//! Native host→realm DOM/iframe/history/canvas bridges (zero JS compile).
//!
//! Split from `wiring.rs` to keep every runtime module well below the
//! 1,500-line prod god-file cap.

use super::JsRuntime;

/// Native snapshot of `globalThis.__virtualUrl` and private JS history entries.
pub struct VirtualUrlSnapshot {
    pub url: String,
    pub history: Option<(Vec<Option<String>>, usize)>,
}

impl JsRuntime {
    /// Drain any queued `Page.fileChooserOpened` entries natively from the
    /// `diting#g:fcQueue` private slot without compiling or evaluating JS.
    pub fn take_file_chooser_events(&mut self) -> Vec<(String, i64)> {
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let Some(val) = diting_webidl::global_priv_get(scope, global, b"diting#g:fcQueue")
            else {
                return Vec::new();
            };
            let Ok(arr) = v8::Local::<v8::Array>::try_from(val) else {
                return Vec::new();
            };
            let len = arr.length().min(64);
            if len == 0 {
                return Vec::new();
            }
            let mode_key =
                v8::String::new_from_one_byte(scope, b"mode", v8::NewStringType::Internalized);
            let bid_key = v8::String::new_from_one_byte(
                scope,
                b"backendNodeId",
                v8::NewStringType::Internalized,
            );
            let mut out = Vec::with_capacity(len as usize);
            for i in 0..len {
                let Some(item) = arr
                    .get_index(scope, i)
                    .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let mode = mode_key
                    .and_then(|mk| item.get(scope, mk.into()))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .map(|s| {
                        if s == "selectMultiple" {
                            "selectMultiple".to_string()
                        } else {
                            "selectSingle".to_string()
                        }
                    })
                    .unwrap_or_else(|| "selectSingle".to_string());
                let bid = bid_key
                    .and_then(|bk| item.get(scope, bk.into()))
                    .and_then(|v| v.integer_value(scope))
                    .unwrap_or(0);
                out.push((mode, bid));
            }
            let empty = v8::Array::new(scope, 0);
            diting_webidl::global_priv_set(scope, global, b"diting#g:fcQueue", empty.into());
            out
        })
    }

    /// Flush dirty 2D canvases into the layout bitmap table natively (zero JS compile).
    pub fn flush_canvas_bitmaps(&mut self) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:flush_canvas_bitmaps", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Kick off iframe/frame loads across `document` (and shadow roots when
    /// `pierce_shadow` is true) natively without compiling JS.
    pub fn load_iframe_srcs(&mut self, pierce_shadow: bool) {
        self.load_iframe_srcs_up_to(pierce_shadow, None);
    }

    /// Boot parser-discovered iframes up to `max_nid` (exclusive) so frames
    /// appearing after `<head>` scripts never fire blocked-load or CSP
    /// violation microtasks before earlier scripts run.
    pub fn load_iframe_srcs_up_to(&mut self, pierce_shadow: bool, max_nid: Option<u32>) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(doc) = v8::String::new(tc, "document")
                .and_then(|k| g.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(qsa_k) = v8::String::new(tc, "querySelectorAll") else {
                return;
            };
            let Some(sel_frames) = v8::String::new(tc, "iframe,frame") else {
                return;
            };
            let Some(sel_all) = v8::String::new(tc, "*") else {
                return;
            };
            let Some(tag_k) = v8::String::new(tc, "tagName") else {
                return;
            };
            let Some(has_attr_k) = v8::String::new(tc, "hasAttribute") else {
                return;
            };
            let Some(get_attr_k) = v8::String::new(tc, "getAttribute") else {
                return;
            };
            let Some(srcdoc_k) = v8::String::new(tc, "srcdoc") else {
                return;
            };
            let Some(src_k) = v8::String::new(tc, "src") else {
                return;
            };
            let Some(about_srcdoc) = v8::String::new(tc, "about:srcdoc") else {
                return;
            };
            let Some(sr_priv_k) = v8::String::new(tc, "_shadowRoot") else {
                return;
            };
            let Some(sr_pub_k) = v8::String::new(tc, "shadowRoot") else {
                return;
            };

            let mut roots: std::collections::VecDeque<v8::Local<v8::Object>> =
                std::collections::VecDeque::new();
            roots.push_back(doc);
            let mut seen: Vec<v8::Local<v8::Object>> = Vec::new();
            let mut frames: Vec<v8::Local<v8::Object>> = Vec::new();

            while let Some(r) = roots.pop_front() {
                if seen.len() >= 128 {
                    break;
                }
                if seen.iter().any(|s| s.strict_equals(r.into())) {
                    continue;
                }
                seen.push(r);
                let Some(qsa) = r
                    .get(tc, qsa_k.into())
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                else {
                    continue;
                };
                if let Some(fs) = qsa
                    .call(tc, r.into(), &[sel_frames.into()])
                    .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                {
                    let len = v8::String::new(tc, "length")
                        .and_then(|k| fs.get(tc, k.into()))
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..len {
                        if let Some(f) = fs
                            .get_index(tc, i)
                            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        {
                            frames.push(f);
                        }
                    }
                }
                if pierce_shadow
                    && let Some(all) = qsa
                        .call(tc, r.into(), &[sel_all.into()])
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                {
                    let len = v8::String::new(tc, "length")
                        .and_then(|k| all.get(tc, k.into()))
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0)
                        .min(4000);
                    for j in 0..len {
                        let Some(el) = all
                            .get_index(tc, j)
                            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        else {
                            continue;
                        };
                        let sr = el
                            .get(tc, sr_priv_k.into())
                            .filter(|v| v.is_object() && !v.is_null())
                            .or_else(|| {
                                el.get(tc, sr_pub_k.into())
                                    .filter(|v| v.is_object() && !v.is_null())
                            })
                            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok());
                        if let Some(sr) = sr
                            && !seen.iter().any(|s| s.strict_equals(sr.into()))
                        {
                            roots.push_back(sr);
                        }
                    }
                }
            }

            let Some(booted_k) = v8::String::new(tc, "_ditingParserFrameBooted") else {
                return;
            };
            let booted_priv = v8::Private::for_api(tc, Some(booted_k));
            for f in frames {
                if f.has_private(tc, booted_priv) == Some(true) {
                    continue;
                }
                if let Some(limit) = max_nid {
                    match diting_webidl::dom_wrapper::dom_node_nid(tc, f) {
                        Some(fnid) if fnid >= 0 && (fnid as u32) < limit => {}
                        _ => continue,
                    }
                }
                let tv = v8::Boolean::new(tc, true);
                let _ = f.set_private(tc, booted_priv, tv.into());
                if let Some(reg_fn) = v8::String::new(tc, "_registerIframe")
                    .and_then(|k| g.get(tc, k.into()))
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = reg_fn.call(tc, g.into(), &[f.into(), g.into()]);
                }
                let is_iframe = f
                    .get(tc, tag_k.into())
                    .map(|v| v.to_rust_string_lossy(tc) == "IFRAME")
                    .unwrap_or(false);
                if is_iframe {
                    let has_srcdoc = f
                        .get(tc, has_attr_k.into())
                        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                        .and_then(|fn_| fn_.call(tc, f.into(), &[srcdoc_k.into()]))
                        .is_some_and(|v| v.boolean_value(tc));
                    if has_srcdoc {
                        let _ = diting_webidl::global_priv_call(
                            tc,
                            g,
                            b"diting#g:loadIframeSrc",
                            &[f.into(), about_srcdoc.into()],
                        );
                        continue;
                    }
                }
                if let Some(src_v) = f
                    .get(tc, get_attr_k.into())
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                    .and_then(|fn_| fn_.call(tc, f.into(), &[src_k.into()]))
                    .filter(|v| v.is_string())
                {
                    let s = src_v.to_rust_string_lossy(tc);
                    if !s.is_empty() && s != "about:blank" {
                        let _ = diting_webidl::global_priv_call(
                            tc,
                            g,
                            b"diting#g:loadIframeSrc",
                            &[f.into(), src_v],
                        );
                        continue;
                    }
                }
                if let Some(bl_fn) = v8::String::new(tc, "__iframeBlankLoad")
                    .and_then(|k| g.get(tc, k.into()))
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = bl_fn.call(tc, g.into(), &[f.into()]);
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Return the current JS history stack length natively (zero JS compile).
    pub fn history_len(&mut self) -> Option<usize> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let h = diting_webidl::global_priv_call(tc, g, b"diting#g:history", &[])
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let stack = v8::String::new(tc, "stack")
                .and_then(|k| h.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())?;
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            Some(stack.length() as usize)
        })
    }

    /// Step same-document JS history to `js_target` if `want_url` / `cur_url` match.
    pub fn step_same_doc_history(
        &mut self,
        js_target: usize,
        want_url: &str,
        cur_url: &str,
    ) -> bool {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(h) = diting_webidl::global_priv_call(tc, g, b"diting#g:history", &[])
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            else {
                return false;
            };
            let Some(stack) = v8::String::new(tc, "stack")
                .and_then(|k| h.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            else {
                return false;
            };
            let Some(idx) = v8::String::new(tc, "index")
                .and_then(|k| h.get(tc, k.into()))
                .and_then(|v| v.uint32_value(tc))
                .map(|v| v as usize)
            else {
                return false;
            };
            if (stack.length() as usize) <= js_target || idx == js_target {
                return false;
            }
            let Some(e) = stack
                .get_index(tc, js_target as u32)
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            else {
                return false;
            };
            let Some(c) = stack
                .get_index(tc, idx as u32)
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
            else {
                return false;
            };
            let cross_k = v8::String::new(tc, "cross").unwrap();
            if e.get(tc, cross_k.into())
                .is_some_and(|v| v.boolean_value(tc))
                || c.get(tc, cross_k.into())
                    .is_some_and(|v| v.boolean_value(tc))
            {
                return false;
            }
            let url_k = v8::String::new(tc, "url").unwrap();
            let eu = e
                .get(tc, url_k.into())
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(tc));
            let cu = c
                .get(tc, url_k.into())
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(tc));
            if eu.as_deref().is_some_and(|s| s != want_url) {
                return false;
            }
            if cu.as_deref().is_some_and(|s| s != cur_url) {
                return false;
            }
            let delta = (js_target as i64 - idx as i64) as i32;
            if let Some(hist) = v8::String::new(tc, "history")
                .and_then(|k| g.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                && let Some(go_fn) = v8::String::new(tc, "go")
                    .and_then(|k| hist.get(tc, k.into()))
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
            {
                let dv: v8::Local<v8::Value> = v8::Integer::new(tc, delta).into();
                let tag: v8::Local<v8::Value> = v8::String::new(tc, "__sync").unwrap().into();
                let _ = go_fn.call(tc, hist.into(), &[dv, tag]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    return false;
                }
                return true;
            }
            false
        })
    }

    /// Snapshot `globalThis.__virtualUrl` and private history stack natively.
    pub fn virtual_url_and_history(&mut self) -> Option<VirtualUrlSnapshot> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let v_str = v8::String::new(tc, "__virtualUrl")
                .and_then(|k| g.get(tc, k.into()))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .filter(|s| !s.is_empty())?;
            let hist_opt = diting_webidl::global_priv_call(tc, g, b"diting#g:history", &[])
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| {
                    let stack = v8::String::new(tc, "stack")
                        .and_then(|k| h.get(tc, k.into()))
                        .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())?;
                    let idx = v8::String::new(tc, "index")
                        .and_then(|k| h.get(tc, k.into()))
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0) as usize;
                    let cross_k = v8::String::new(tc, "cross").unwrap();
                    let url_k = v8::String::new(tc, "url").unwrap();
                    let mut out = Vec::with_capacity(stack.length() as usize);
                    for i in 0..stack.length() {
                        let entry = stack
                            .get_index(tc, i)
                            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok());
                        let url = entry.and_then(|e| {
                            if e.get(tc, cross_k.into())
                                .is_some_and(|v| v.boolean_value(tc))
                            {
                                return None;
                            }
                            e.get(tc, url_k.into())
                                .filter(|v| !v.is_null_or_undefined())
                                .map(|v| v.to_rust_string_lossy(tc))
                        });
                        out.push(url);
                    }
                    Some((out, idx))
                });
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            Some(VirtualUrlSnapshot {
                url: v_str,
                history: hist_opt,
            })
        })
    }

    /// True when a CDP `Runtime.addBinding` call is queued in
    /// `pending_console_calls` and waiting for the session actor to flush
    /// `Runtime.bindingCalled` (e.g. WPT `test_driver` commands invoked from
    /// top-level `await` inside `<script type="module">`).
    pub fn has_pending_cdp_binding(&self) -> bool {
        self.state
            .borrow()
            .pending_console_calls
            .iter()
            .any(|(_, msg, _)| msg.starts_with("\0__diting_binding__:"))
    }

    /// HTML §13.2.6 parser-insertion `MutationObserver` delivery: because
    /// Diting parses the initial HTML document up front before executing
    /// parser-inserted classic `<script>` elements, any `childList`
    /// `MutationObserver` registered by a parser script (e.g.
    /// `nodeInserted(document.head, ...)`) would otherwise never see
    /// subsequent parser-inserted nodes (`<link>`, `<style>`, `<script>`,
    /// `<body>`, etc.). Deliver `childList` records for parser-originated
    /// nodes in tree order between `after_nid` (exclusive, skipping its
    /// subtree) and `up_to_nid` (inclusive, or end of document if `None`),
    /// then arm MO delivery and run a microtask checkpoint.
    pub fn notify_parser_nodes_inserted(
        &mut self,
        after_nid: u32,
        up_to_nid: Option<u32>,
        parser_slot_cap: usize,
    ) {
        if parser_slot_cap == 0 {
            return;
        }
        let queued = {
            let state = self.state.borrow();
            if !state.dom_core.mo_has_full_child_list_observer() {
                return;
            }
            let Some(dom) = state.dom.as_ref() else {
                return;
            };
            let mut stack = vec![dom.document()];
            let mut started = false;
            let mut any = false;
            while let Some(nid) = stack.pop() {
                if nid.raw() == after_nid {
                    started = true;
                    continue;
                }
                let Some((parent_opt, prev_opt, last_child_opt)) =
                    dom.with_node(nid, |n| (n.parent, n.prev_sibling, n.last_child))
                else {
                    continue;
                };
                if started {
                    if nid.generation() == 0
                        && nid.index() < parser_slot_cap
                        && let Some(parent) = parent_opt
                    {
                        let prev = prev_opt.map(|p| p.raw() as i32).unwrap_or(0);
                        if state.dom_core.mo_notify(
                            dom,
                            "childList",
                            parent.raw(),
                            &[nid.raw() as i32],
                            &[],
                            None,
                            None,
                            prev,
                            0,
                        ) {
                            any = true;
                        }
                    }
                    if up_to_nid == Some(nid.raw()) {
                        break;
                    }
                }
                let mut child = last_child_opt;
                while let Some(cid) = child {
                    stack.push(cid);
                    child = dom.with_node(cid, |c| c.prev_sibling).flatten();
                }
            }
            any
        };
        if !queued {
            return;
        }
        self.runtime.with_scope(|scope| {
            {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                if let Some(arm_fn) = v8::String::new(tc, "__moArm")
                    .and_then(|k| g.get(tc, k.into()))
                    .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = arm_fn.call(tc, g.into(), &[]);
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            scope.perform_microtask_checkpoint();
        });
    }
}
