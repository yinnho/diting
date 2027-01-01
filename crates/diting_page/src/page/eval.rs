//! JS evaluation surface: the evaluate family (plain + CDP remote-object
//! protocol), DOM access helpers and object-store release. Split from
//! page/mod.rs (ARCHITECTURE.md P2 batch 3); behavior unchanged.

use diting_dom::DomTree;
use diting_js::runtime::EvalInput;

use super::Page;

impl Page {
    /// Snapshot every drawn canvas's 2D buffer into the layout bitmap table
    /// (#210). The pixels live in the JS realm, so a render that runs
    /// without this call paints canvas boxes empty. Call it before any
    /// rasterizing band frame; it is cheap on a page with no canvases
    /// (one guarded evaluate) and marks a paint-only invalidation only
    /// when pixels actually changed.
    #[cfg(feature = "screenshot")]
    pub fn sync_canvas_bitmaps(&mut self) {
        if let Some(js) = &mut self.js {
            js.flush_canvas_bitmaps();
        }
    }

    /// Whether any `<iframe>` subdocument load is currently in flight.
    pub fn has_pending_iframe_loads(&mut self) -> bool {
        self.js
            .as_mut()
            .is_some_and(|js| js.has_pending_iframe_loads())
    }

    /// Current JS history stack length, if a JS realm is live.
    pub fn js_history_len(&mut self) -> Option<usize> {
        self.js.as_mut().and_then(|js| js.history_len())
    }

    pub fn with_dom<R>(&self, f: impl FnOnce(&DomTree) -> R) -> Option<R> {
        if let Some(js) = &self.js {
            return js.with_dom(f);
        }
        self.dom.as_ref().map(f)
    }

    /// Build or query the native WAI-ARIA accessibility tree directly in V8.
    pub fn collect_ax_tree(
        &mut self,
        req: &diting_js::runtime::AxRequest,
        timeout: std::time::Duration,
    ) -> Result<diting_js::runtime::AxResponse, String> {
        self.materialize_deferred_realm();
        let Some(js) = &mut self.js else {
            return Err("No JS runtime available".to_string());
        };
        js.collect_ax_tree(req, timeout)
    }

    /// Resolve `document.querySelector(selector)` natively and return the
    /// element's DOM node ID (zero JS eval / zero `._nid` property lookup).
    pub fn query_selector_nid(&mut self, selector: &str) -> Option<u32> {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            js.query_selector_nid(selector)
        } else {
            self.dom
                .as_ref()
                .and_then(|dom| dom.query_selector(selector).ok().flatten())
                .map(|id| id.0)
        }
    }

    /// Like [`Self::evaluate`] but bounded by a V8 watchdog so a runaway
    /// expression cannot hang the process. A non-zero `timeout` of zero falls
    /// back to the unbounded path.
    pub fn evaluate_with_timeout(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> serde_json::Value {
        self.evaluate_with_timeout_result(expression, timeout)
            .unwrap_or(serde_json::Value::Null)
    }

    /// Result-shaped twin of [`Self::evaluate_with_timeout`] (#236): the
    /// interaction dispatches must be able to tell "the expression returned
    /// null" from "the watchdog terminated it" — a swallowed error made
    /// click_xy report success for a dispatch that never reached the page
    /// (the mouse-down eval died, mouse-up still ran). Errors carry the
    /// runtime's message; callers decide what to surface.
    pub fn evaluate_with_timeout_result(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            js.evaluate_with_timeout(expression, timeout).map_err(|e| {
                let preview: String = expression.chars().take(80).collect();
                let msg = format!("JS eval error/timeout for '{}': {}", preview, e);
                tracing::debug!("{}", msg);
                msg
            })
        } else {
            Ok(self.evaluate(expression))
        }
    }

    /// Host-privileged twin of [`Self::evaluate_with_timeout_result`] that
    /// grants access to `globalThis.__diting_cdp` (used by `/live` challenge
    /// probing across cross-origin iframes).
    pub fn evaluate_with_timeout_privileged_result(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            js.evaluate_with_timeout_privileged(expression, timeout)
                .map_err(|e| {
                    let preview: String = expression.chars().take(80).collect();
                    format!("privileged JS eval error/timeout for '{preview}': {e}")
                })
        } else {
            Ok(self.evaluate(expression))
        }
    }

    /// Detect whether the committed page body is a short geo-block stub natively.
    pub fn is_geo_block_stub(&mut self) -> bool {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.is_geo_block_stub(),
            None => false,
        }
    }

    /// Collect candidate embedded PDF/document URLs natively via V8 APIs.
    pub fn probe_embedded_document_urls(&mut self, timeout: std::time::Duration) -> Vec<String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.probe_embedded_document_urls(timeout),
            None => Vec::new(),
        }
    }

    /// Collect live post-settle media manifest URLs natively via V8 APIs.
    pub fn probe_media_urls(&mut self) -> Vec<String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.probe_media_urls(),
            None => Vec::new(),
        }
    }

    /// Collect `<video>`/`<audio>`/`<source>`/`<iframe>` DOM media candidates
    /// natively as `(resolved_url, lowercase_tag)` pairs.
    pub fn probe_dom_media_candidates(&mut self) -> Vec<(String, String)> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.probe_dom_media_candidates(),
            None => Vec::new(),
        }
    }

    /// Extract the composed interactive DOM state natively via V8 APIs.
    pub fn collect_interactive_state(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.collect_interactive_state(timeout),
            None => Err("no JS runtime".to_string()),
        }
    }

    /// Scroll an element into view and click it directly by nid via native V8 APIs.
    pub fn click_element_direct_by_nid(&mut self, nid: u64, timeout: std::time::Duration) -> bool {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.click_element_direct_by_nid(nid, timeout),
            None => false,
        }
    }

    /// Re-verify and click a DOM element by nid natively via V8 APIs.
    pub fn click_element_by_nid(
        &mut self,
        nid: u64,
        ref_label: &str,
        expected_tag: &str,
        timeout: std::time::Duration,
    ) -> serde_json::Value {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.click_element_by_nid(nid, ref_label, expected_tag, timeout),
            None => serde_json::json!({"clicked": false, "reason": "no-js"}),
        }
    }

    /// Fill an `<input>`/`<textarea>`/`<select>` by nid natively via V8 APIs.
    pub fn input_element_by_nid(
        &mut self,
        nid: u64,
        ref_label: &str,
        expected_tag: &str,
        text: &str,
        full_events: bool,
        timeout: std::time::Duration,
    ) -> serde_json::Value {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => {
                js.input_element_by_nid(nid, ref_label, expected_tag, text, full_events, timeout)
            }
            None => serde_json::json!({"filled": false, "reason": "no-js"}),
        }
    }

    /// Assign real `File` objects to an `<input type="file">` natively via V8 APIs.
    pub fn set_files_by_selector(
        &mut self,
        selector: &str,
        files: &[serde_json::Value],
        timeout: std::time::Duration,
    ) -> serde_json::Value {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.set_files_by_selector(selector, files, timeout),
            None => serde_json::json!({"set": false, "error": "no JS runtime"}),
        }
    }

    /// Probe `document.querySelector(selector)` natively for `wait(selector)` loops.
    pub fn probe_selector(
        &mut self,
        selector: &str,
        timeout: std::time::Duration,
    ) -> Option<serde_json::Value> {
        self.materialize_deferred_realm();
        self.js.as_mut()?.probe_selector(selector, timeout)
    }

    /// Dispatch a coordinate mouse event natively via V8 APIs.
    pub fn dispatch_mouse_event_native(
        &mut self,
        ev: diting_js::NativeMouseEvent,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.dispatch_mouse_event_native(ev, timeout),
            None => Ok(()),
        }
    }

    /// Unified single-stack native V8 input executor (mouse, wheel, touch, key,
    /// insertText, drag, gestures, WebDriver, and Firecrawl actions).
    pub fn dispatch_native_input(
        &mut self,
        op: &diting_js::NativeInputOp,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.dispatch_native_input(op, timeout),
            None => Err("page has no JS runtime".to_string()),
        }
    }

    pub fn evaluate(&mut self, expression: &str) -> serde_json::Value {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            match js.evaluate(expression) {
                Ok(val) => val,
                Err(e) => {
                    let preview: String = expression.chars().take(80).collect();
                    tracing::debug!("JS eval error for '{}': {}", preview, e);
                    serde_json::Value::Null
                }
            }
        } else {
            match expression.trim() {
                "document.title" => serde_json::Value::String(self.document.title()),
                "document.URL" | "document.location.href" | "window.location.href" => {
                    serde_json::Value::String(self.url_string())
                }
                _ => serde_json::Value::Null,
            }
        }
    }

    pub async fn evaluate_remote(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
    ) -> diting_js::runtime::RemoteObjectInfo {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            match js
                .evaluate_remote(expression, return_by_value, await_promise)
                .await
            {
                Ok(info) => info,
                Err(e) => {
                    // Bug #24 diagnosis aid: an erroring eval previously surfaced
                    // as a silent `null` at the HTTP layer (and only a debug log
                    // here), which is indistinguishable from a JS null return.
                    // warn! so a wedged/degraded runtime is visible in logs.
                    let preview: String = expression.chars().take(120).collect();
                    tracing::warn!("evaluate_remote error for '{}': {}", preview, e);
                    diting_js::runtime::RemoteObjectInfo {
                        js_type: "undefined".into(),
                        subtype: None,
                        class_name: String::new(),
                        description: String::new(),
                        object_id: None,
                        value: None,
                        unserializable_value: None,
                    }
                }
            }
        } else {
            let val = self.evaluate(expression);
            diting_js::runtime::RemoteObjectInfo {
                js_type: match &val {
                    serde_json::Value::String(_) => "string".into(),
                    serde_json::Value::Number(_) => "number".into(),
                    serde_json::Value::Bool(_) => "boolean".into(),
                    _ => "undefined".into(),
                },
                subtype: None,
                class_name: String::new(),
                description: String::new(),
                object_id: None,
                value: Some(val),
                unserializable_value: None,
            }
        }
    }

    /// Milliseconds until the next native macrotask (`Some(0)`) or earliest
    /// pending timer deadline (`Some(ms)`), or `None` when none are armed.
    pub fn next_timer_delay_ms(&self) -> Option<u64> {
        self.js.as_ref().and_then(|js| js.next_timer_delay_ms())
    }

    /// True when any async op, dedicated worker, or ES module load is in flight.
    pub fn has_pending_async_ops(&self) -> bool {
        self.js
            .as_ref()
            .is_some_and(|js| js.has_pending_async_ops())
    }

    /// Park without busy-spinning until an async op, module load, or worker
    /// bridge notification wakes the live JS realm.
    pub async fn wait_for_async_op_ready(&mut self) {
        if let Some(js) = &mut self.js {
            js.wait_for_async_op_ready().await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    /// Execute one reactive event-loop turn bounded by `task_budget`.
    pub async fn pump_due_event_loop_once(
        &mut self,
        task_budget: std::time::Duration,
    ) -> Result<bool, String> {
        if let Some(js) = &mut self.js {
            js.pump_due_event_loop_once(task_budget).await
        } else {
            Ok(false)
        }
    }

    /// Drain the active realm's explicit microtask queue bounded by `timeout`.
    pub fn drain_microtasks(&mut self, timeout: std::time::Duration) -> Result<(), String> {
        if let Some(js) = &mut self.js {
            js.drain_microtasks(timeout)
        } else {
            Ok(())
        }
    }

    /// Advance the live CSS animation/transition clock on a compositor frame.
    pub fn sync_live_css_animations(&mut self) -> bool {
        self.js
            .as_mut()
            .is_some_and(|js| js.sync_live_css_animations())
    }

    /// True when the active realm has running CSS animations or transitions
    /// (O(1) read of the active-animation counter).
    pub fn has_active_css_animations(&self) -> bool {
        self.js
            .as_ref()
            .is_some_and(|js| js.has_active_css_animations())
    }

    /// Hit-test `(x, y)` in viewport CSS coordinates and return a concise CSS
    /// selector (`#<id>`, or `.<first_class>` / `<tag>` + first `data-*` attr).
    pub fn hit_test_selector(
        &mut self,
        x: f64,
        y: f64,
        timeout: std::time::Duration,
    ) -> Result<Option<String>, String> {
        self.materialize_deferred_realm();
        match &mut self.js {
            Some(js) => js.hit_test_selector_native(x, y, timeout),
            None => Ok(None),
        }
    }

    /// Border-box layout rectangle `[x, y, w, h]` for `nid` in CSS pixels,
    /// triggering a layout pass if the current DOM epoch is uncached.
    #[cfg(feature = "screenshot")]
    pub fn node_layout_rect(&self, nid: diting_dom::NodeId) -> Option<[f32; 4]> {
        self.js
            .as_ref()
            .and_then(|js| js.with_state(|st| diting_js::ops::node_layout_rect(st, nid)))
    }

    /// Live V8 heap bytes plus V8-tracked external memory bytes.
    pub fn heap_used_plus_external_bytes(&mut self) -> usize {
        self.js
            .as_mut()
            .map_or(0, |js| js.heap_used_plus_external_bytes())
    }

    /// Exception-preserving variant of [`evaluate_remote`]: a thrown/rejected
    /// expression comes back as an `EvalOutcome` exception instead of collapsing
    /// the throw to `undefined`.
    pub async fn evaluate_remote_outcome(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
    ) -> diting_js::runtime::EvalOutcome {
        self.evaluate_remote_outcome_with_priv(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            false,
            false,
        )
        .await
    }

    /// Like [`Self::evaluate_remote_outcome`], honoring an explicit sub-10s
    /// synchronous watchdog budget (down to 50ms).
    pub async fn evaluate_remote_outcome_strict(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
    ) -> diting_js::runtime::EvalOutcome {
        self.evaluate_remote_outcome_with_priv(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            false,
            true,
        )
        .await
    }

    /// Host-privileged variant of [`Self::evaluate_remote_outcome`] for trusted
    /// internal CDP/MCP bridge scripts only.
    pub async fn evaluate_remote_outcome_privileged(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
    ) -> diting_js::runtime::EvalOutcome {
        self.evaluate_remote_outcome_with_priv(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            true,
            false,
        )
        .await
    }

    /// Host-privileged twin of [`Self::evaluate_remote_outcome_strict`].
    pub async fn evaluate_remote_outcome_privileged_strict(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
    ) -> diting_js::runtime::EvalOutcome {
        self.evaluate_remote_outcome_with_priv(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            true,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_remote_outcome_with_priv(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        privileged: bool,
        strict_watchdog: bool,
    ) -> diting_js::runtime::EvalOutcome {
        self.materialize_deferred_realm();
        if let Some(js) = &mut self.js {
            let res = match (privileged, strict_watchdog) {
                (true, true) => {
                    js.evaluate_remote_outcome_privileged_strict(
                        expression,
                        return_by_value,
                        await_promise,
                        await_budget_ms,
                        frame_nid,
                        EvalInput::Forgiving,
                    )
                    .await
                }
                (true, false) => {
                    js.evaluate_remote_outcome_privileged(
                        expression,
                        return_by_value,
                        await_promise,
                        await_budget_ms,
                        frame_nid,
                        EvalInput::Forgiving,
                    )
                    .await
                }
                (false, true) => {
                    js.evaluate_remote_outcome_strict(
                        expression,
                        return_by_value,
                        await_promise,
                        await_budget_ms,
                        frame_nid,
                        EvalInput::Forgiving,
                    )
                    .await
                }
                (false, false) => {
                    js.evaluate_remote_outcome(
                        expression,
                        return_by_value,
                        await_promise,
                        await_budget_ms,
                        frame_nid,
                        EvalInput::Forgiving,
                    )
                    .await
                }
            };
            match res {
                Ok(outcome) => outcome,
                Err(e) => {
                    let preview: String = expression.chars().take(120).collect();
                    tracing::warn!("evaluate_remote error for '{}': {}", preview, e);
                    // The outcome variant exists to NOT collapse failures into
                    // a silent undefined (that's the plain variant's job) — a
                    // watchdog timeout folded to `value: null` here made an
                    // eval overrun indistinguishable from a genuine null
                    // return. Surface it as an exception instead.
                    diting_js::runtime::EvalOutcome {
                        info: diting_js::runtime::RemoteObjectInfo {
                            js_type: "undefined".into(),
                            subtype: None,
                            class_name: String::new(),
                            description: String::new(),
                            object_id: None,
                            value: None,
                            unserializable_value: None,
                        },
                        exception: Some(diting_js::runtime::ExceptionInfo {
                            in_promise: false,
                            description: e,
                            frames: Vec::new(),
                            is_error: false,
                        }),
                    }
                }
            }
        } else {
            let val = self.evaluate(expression);
            diting_js::runtime::EvalOutcome {
                info: diting_js::runtime::RemoteObjectInfo {
                    js_type: match &val {
                        serde_json::Value::String(_) => "string".into(),
                        serde_json::Value::Number(_) => "number".into(),
                        serde_json::Value::Bool(_) => "boolean".into(),
                        _ => "undefined".into(),
                    },
                    subtype: None,
                    class_name: String::new(),
                    description: String::new(),
                    object_id: None,
                    value: Some(val),
                    unserializable_value: None,
                },
                exception: None,
            }
        }
    }
}
