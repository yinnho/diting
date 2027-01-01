//! Host→realm wiring: the setters and drains the embedding uses to hand
//! page state into the JS realm (DOM, net client, cookie jar, referrer,
//! charset, sheets, resource timings, dialog policy, interception channel)
//! and to pull settled work back out (pending navigation, console calls,
//! network events/bodies, dynamic-script in-flight counts). Split from the
//! module root (god-file ratchet); pure plumbing, no V8 entry of its own.
use super::JsRuntime;
use crate::ops::JsState;
use diting_dom::DomTree;
use diting_webidl::VmWebidlExt;

impl JsRuntime {
    pub fn set_cookie_jar(&self, jar: std::sync::Arc<diting_net::CookieJar>) {
        self.worker_supervisor
            .update_env(|e| e.cookie_jar = Some(jar.clone()));
        self.state.borrow_mut().cookie_jar = Some(jar);
    }

    /// Parse and merge an inline document import map (upstream 34373c3).
    pub fn add_import_map(&self, source: &str, base_url: &str) -> Result<(), String> {
        let map = crate::import_map::ImportMap::parse(source, base_url)?;
        self.state
            .borrow()
            .import_map
            .try_borrow_mut()
            .map_err(|_| "Import map is already borrowed".to_string())?
            .merge(map);
        Ok(())
    }

    pub fn set_http_client(&self, client: std::sync::Arc<diting_net::HttpClient>) {
        self.worker_supervisor
            .update_env(|e| e.http_client = Some(client.clone()));
        self.module_loader.set_http_client(client.clone());
        let mut st = self.state.borrow_mut();
        st.http_cache = client.http_cache();
        st.http_client = Some(client);
    }

    pub fn seed_module_cache_entry(
        &self,
        url: String,
        final_url: String,
        content_type: String,
        code: String,
    ) {
        self.module_loader.seed_cache_entry(
            url,
            crate::module_loader::CachedModuleEntry {
                code,
                final_url,
                content_type,
                resp_referrer_policy: None,
            },
        );
    }

    pub fn seed_module_preloads(
        &self,
        handles: std::collections::HashMap<String, crate::module_loader::PreloadedModuleHandle>,
    ) {
        self.module_loader.seed_preloaded_handles(handles);
    }

    pub fn clear_pending_module_preloads(&self) {
        self.module_loader.clear_pending_preloaded_handles();
    }

    pub fn clear_module_source_cache(&self) {
        self.module_loader.clear_ready_cache();
    }

    pub fn set_dom(&self, dom: DomTree) {
        self.module_loader.clear_cache();
        diting_webidl::set_dom_tree_ref(&self.runtime, Some(dom.clone()));
        let mut st = self.state.borrow_mut();
        st.dom = Some(dom);
        *st.xpath_snapshot_cache.borrow_mut() = None;
        #[cfg(feature = "screenshot")]
        {
            st.scroll_offset = (0.0, 0.0);
            st.image_bytes.borrow_mut().clear();
            st.image_order.borrow_mut().clear();
            st.css_transitions.borrow_mut().clear();
            st.css_transition_live_starts.borrow_mut().clear();
        }
        st.has_css_transitions.set(false);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn take_dom(&self) -> Option<DomTree> {
        diting_webidl::set_dom_tree_ref(&self.runtime, None);
        self.state.borrow_mut().dom.take()
    }

    pub fn with_dom<R>(&self, f: impl FnOnce(&DomTree) -> R) -> Option<R> {
        let state = self.state.borrow();
        state.dom.as_ref().map(f)
    }

    pub fn set_current_script(&self, nid: u32) {
        let state = self.state.borrow();
        *state.current_script.borrow_mut() = nid;
    }

    /// Perform the HTML "clean up after running script" microtask checkpoint while
    /// preserving the active parser's `document.write()` insertion point (without
    /// keeping `document.currentScript` non-null during microtasks).
    pub fn perform_post_script_microtasks(&mut self, parser_script_nid: u32) {
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let nv = v8::Integer::new(scope, parser_script_nid as i32);
            diting_webidl::global_priv_set(scope, global, b"diting#g:parserWriteAnchor", nv.into());
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            diting_webidl::global_priv_delete(scope, global, b"diting#g:parserWriteAnchor");
        });
    }

    /// Fire top-level + nested iframe `pagehide`/`unload` events and close owned
    /// WebSockets before tearing down the outgoing realm on navigation.
    pub fn dispatch_page_unload(&mut self) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(k) = v8::String::new(tc, "__ditingDispatchPageUnload") else {
                return;
            };
            if let Some(f) = global
                .get(tc, k.into())
                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
            {
                let _ = f.call(tc, global.into(), &[]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&JsState) -> R) -> R {
        let state = self.state.borrow();
        f(&state)
    }

    /// Snapshot live streaming fetches held open by this realm (headers already
    /// arrived so `in_flight` is 0, while the reader task or unconsumed stream
    /// stays active on `bg-net-rt`).
    pub fn active_live_fetch_streams(&self) -> Vec<crate::ops::LiveFetchStreamInfo> {
        let state = self.state.borrow();
        let streams = state.fetch_streams.borrow();
        crate::ops::snapshot_live_streams(&streams)
    }

    #[cfg(feature = "screenshot")]
    pub fn with_state_mut<R>(&self, f: impl FnOnce(&mut JsState) -> R) -> R {
        let mut state = self.state.borrow_mut();
        f(&mut state)
    }

    pub fn set_url(&self, url: &str) {
        self.state.borrow().document.set_url(url);
        self.module_loader.set_base_url(url);
    }

    pub fn attach_document(&self, document: std::rc::Rc<crate::Document>) {
        let doc_url = document.url();
        let doc_rp = document.referrer_policy();
        diting_webidl::set_document_ref(&self.runtime, document.clone());
        self.state.borrow_mut().document = document;
        if !doc_url.is_empty() {
            self.module_loader.set_base_url(&doc_url);
        }
        if !doc_rp.is_empty() {
            self.module_loader.set_referrer_policy(&doc_rp);
        }
    }

    pub fn adopt_layout_policy(&self, policy: crate::LayoutPolicy) {
        self.state.borrow_mut().adopt_layout_policy(policy);
    }

    pub fn set_layout_policy(&self, policy: crate::LayoutPolicy) {
        self.state.borrow_mut().set_layout_policy(policy);
    }

    pub fn set_disable_css(&self, disabled: bool) {
        self.state.borrow_mut().set_disable_css(disabled);
        diting_webidl::set_disable_css_ref(&self.runtime, disabled);
    }

    pub fn set_scrollbars_hidden(&self, hidden: bool) {
        self.state.borrow().set_scrollbars_hidden(hidden);
    }

    pub fn has_pending_history_jump(&self) -> bool {
        self.state.borrow().pending_history_jump.is_some()
    }

    pub fn take_pending_history_jump(&self) -> Option<i32> {
        self.state.borrow_mut().pending_history_jump.take()
    }

    pub fn set_encoding(&self, encoding: &str) {
        self.state.borrow().document.set_encoding(encoding);
    }

    pub fn set_content_type(&self, content_type: &str) {
        self.state.borrow().document.set_content_type(content_type);
    }

    pub fn set_title(&self, title: &str) {
        self.state.borrow().document.set_title(title);
    }

    pub fn set_referrer(&self, referrer: &str) {
        self.state.borrow().document.set_referrer(referrer);
    }

    pub fn set_referrer_policy(&self, policy: &str) {
        self.state.borrow().document.set_referrer_policy(policy);
        self.module_loader.set_referrer_policy(policy);
    }

    /// Resolve the document's effective referrer policy (HTTP `Referrer-Policy`
    /// header or `<meta name="referrer">`), sync it into the module loader, and
    /// return the validated policy token (empty string = default).
    pub fn sync_document_referrer_policy(&self) -> String {
        let gs = self.state.borrow();
        let rp = match gs.dom.as_ref() {
            Some(dom) => crate::ops::resolve_referrer_policy_from(&gs, dom),
            None => gs.document.referrer_policy(),
        };
        self.module_loader.set_referrer_policy(&rp);
        rp
    }

    /// Record a per-module `Referrer-Policy` (from `<script referrerpolicy>` or
    /// the module's HTTP `Referrer-Policy` response header) for descendant imports.
    pub fn set_module_referrer_policy(&self, module_url: &str, policy: &str) {
        self.module_loader
            .set_module_referrer_policy(module_url, policy);
    }

    pub fn has_header_csp(&self) -> bool {
        self.state.borrow().csp.borrow().has_header_policy()
    }

    pub fn set_blocked_urls(&self, patterns: Vec<String>) {
        self.worker_supervisor
            .update_env(|e| e.blocked_urls = patterns.clone());
        self.module_loader.set_blocked_urls(patterns.clone());
        self.state.borrow_mut().blocked_urls = patterns;
    }

    pub fn set_csp(&self, mut csp: crate::security::CspPolicyList) {
        let gs = self.state.borrow();
        let doc_url_str = gs.document.url();
        let referrer = gs.document.referrer();
        let doc_url = url::Url::parse(&doc_url_str).ok();
        if csp.has_header_policy()
            && let Some(dom) = gs.dom.as_ref()
        {
            for nid in dom.descendants(dom.document()) {
                if dom.get_node(nid).is_some_and(|n| n.is_element()) {
                    dom.hide_nonce_if_present(nid);
                }
            }
        }
        if let Some(dom) = gs.dom.as_ref().filter(|d| d.may_have_base())
            && let Some(href) = dom
                .query_selector("base[href]")
                .ok()
                .flatten()
                .and_then(|nid| dom.get_node(nid)?.get_attribute("href").map(str::to_string))
            && let Some(target) = doc_url.as_ref().and_then(|du| du.join(&href).ok())
        {
            let ctx = crate::security::ViolationCtx {
                doc_url: doc_url.as_ref(),
                doc_uri: &doc_url_str,
                referrer: &referrer,
                source_file: "",
                line: 0,
                col: 0,
            };
            csp.check_url_and_record(ctx, "base-uri", &target, None, false);
        }
        *gs.csp.borrow_mut() = csp;
    }

    pub fn add_meta_csp(&self, content: &str) {
        self.state
            .borrow()
            .csp
            .borrow_mut()
            .add_meta_content(content);
    }

    pub fn add_meta_csp_for_nid(&self, nid: u32, content: &str) {
        self.state
            .borrow()
            .csp
            .borrow_mut()
            .add_meta_content_for_nid(nid, content);
    }

    pub fn set_csp_report_only_headers(
        &self,
        csp_report_only: String,
        reporting_endpoints: String,
        report_to: String,
    ) {
        let gs = self.state.borrow();
        gs.csp.borrow_mut().set_report_only_and_endpoints(
            &csp_report_only,
            &reporting_endpoints,
            &report_to,
        );
        *gs.csp_report_only_headers.borrow_mut() =
            (csp_report_only, reporting_endpoints, report_to);
    }

    /// Read-only enforced CSP check for parser pre-fetching: avoids network
    /// fetches for blocked scripts without recording/emitting violations before
    /// the script's exact parser encounter position.
    pub fn csp_allows_external_script_quiet(
        &self,
        script_url: &url::Url,
        nonce: Option<&str>,
    ) -> bool {
        let gs = self.state.borrow();
        let csp = gs.csp.borrow();
        if csp.is_empty() {
            return true;
        }
        let doc_url = url::Url::parse(&gs.document.url()).ok();
        csp.allows_external_script(doc_url.as_ref(), script_url, nonce)
    }

    pub fn csp_allows_external_script(&self, script_url: &url::Url, nonce: Option<&str>) -> bool {
        self.csp_allows_external_script_inner(script_url, nonce, false)
    }

    pub fn csp_allows_external_script_redirect(
        &self,
        script_url: &url::Url,
        nonce: Option<&str>,
    ) -> bool {
        self.csp_allows_external_script_inner(script_url, nonce, true)
    }

    fn csp_allows_external_script_inner(
        &self,
        script_url: &url::Url,
        nonce: Option<&str>,
        is_redirect: bool,
    ) -> bool {
        let gs = self.state.borrow();
        if gs.csp.borrow().is_empty() {
            return true;
        }
        let doc_url_str = gs.document.url();
        let referrer = gs.document.referrer();
        let doc_url = url::Url::parse(&doc_url_str).ok();
        let ctx = crate::security::ViolationCtx {
            doc_url: doc_url.as_ref(),
            doc_uri: &doc_url_str,
            referrer: &referrer,
            source_file: "",
            line: 0,
            col: 0,
        };
        let mut csp = gs.csp.borrow_mut();
        csp.check_url_and_record(ctx, "script", script_url, nonce, is_redirect)
    }

    pub fn csp_allows_inline_script(&self, code: &str, nonce: Option<&str>) -> bool {
        let gs = self.state.borrow();
        if gs.csp.borrow().is_empty() {
            return true;
        }
        let doc_url_str = gs.document.url();
        let referrer = gs.document.referrer();
        let doc_url = url::Url::parse(&doc_url_str).ok();
        let ctx = crate::security::ViolationCtx {
            doc_url: doc_url.as_ref(),
            doc_uri: &doc_url_str,
            referrer: &referrer,
            source_file: "",
            line: 0,
            col: 0,
        };
        let mut csp = gs.csp.borrow_mut();
        csp.check_inline_and_record(ctx, "script", code, nonce)
    }

    pub fn set_bypass_service_worker(&self, bypass: bool) {
        self.worker_supervisor
            .update_env(|e| e.bypass_service_worker = bypass);
        self.state.borrow().bypass_service_worker.set(bypass);
    }

    pub fn set_cache_disabled(&self, disabled: bool) {
        self.worker_supervisor
            .update_env(|e| e.cache_disabled = disabled);
        self.state.borrow().cache_disabled.set(disabled);
    }

    pub fn sw_registrations(&self) -> Vec<crate::ops::StoredSwRegistration> {
        self.state.borrow().sw_registrations.borrow().clone()
    }

    pub fn set_sw_registrations(&self, regs: Vec<crate::ops::StoredSwRegistration>) {
        self.state.borrow().sw_registrations.replace(regs);
    }

    pub fn set_ext_sheets(&self, sheets: std::collections::HashMap<String, String>) {
        self.state
            .borrow_mut()
            .ext_sheets
            .borrow_mut()
            .replace_all(sheets);
    }

    pub fn set_document_script_preloads(
        &self,
        preloads: std::collections::HashMap<
            (String, diting_net::ResourceType),
            crate::ops::DocumentScriptPreload,
        >,
    ) {
        *self
            .state
            .borrow_mut()
            .document_script_preloads
            .borrow_mut() = preloads;
    }

    pub fn push_resource_timings(&self, recs: Vec<crate::ops::ResourceTimingRecord>) {
        const MAX_RESOURCE_TIMINGS: usize = 2048;
        let state = self.state.borrow_mut();
        let mut list = state.resource_timings.borrow_mut();
        list.extend(recs);
        if list.len() > MAX_RESOURCE_TIMINGS {
            let excess = list.len() - MAX_RESOURCE_TIMINGS;
            list.drain(..excess);
        }
    }

    pub fn pending_async_rt_handle(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<crate::ops::ResourceTimingRecord>>> {
        std::sync::Arc::clone(&self.state.borrow().pending_async_rt)
    }

    pub fn push_async_rt(&self, rec: crate::ops::ResourceTimingRecord) {
        if let Ok(mut q) = self.state.borrow().pending_async_rt.lock()
            && q.len() < 2048
        {
            q.push(rec);
        }
    }

    pub fn take_pending_navigation(&self) -> Option<(String, String, String)> {
        self.state.borrow_mut().pending_navigation.take()
    }

    pub fn has_pending_navigation(&self) -> bool {
        self.state.borrow().pending_navigation.is_some()
    }

    pub fn take_pending_write_nav(&self) -> bool {
        self.state.borrow_mut().pending_write_nav.replace(false)
    }

    pub fn has_pending_dynamic_scripts(&self) -> bool {
        self.state.borrow().dynamic_script_fetches.get() > 0
    }

    pub fn has_pending_write_blocking_script(&mut self) -> bool {
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let Some(k) = v8::String::new_from_one_byte(
                scope,
                b"diting#g:writeBlockingScript",
                v8::NewStringType::Internalized,
            ) else {
                return false;
            };
            let pk = v8::Private::for_api(scope, Some(k));
            global
                .get_private(scope, pk)
                .and_then(|v| v.int32_value(scope))
                .is_some_and(|n| n != 0)
        })
    }

    pub fn has_pending_written_defer_scripts(&mut self) -> bool {
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            diting_webidl::has_pending_written_defer_scripts(scope, global)
        })
    }

    pub fn flush_written_defer_scripts(&mut self) {
        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            diting_webidl::flush_written_defer_scripts(scope, global);
        });
    }

    pub fn has_pending_dynamic_imports(&self) -> bool {
        self.runtime.has_pending_dynamic_imports()
    }

    pub fn has_active_workers(&self) -> bool {
        self.worker_supervisor.has_active_work()
    }

    pub fn has_pending_module_load(&self) -> bool {
        self.has_pending_dynamic_scripts()
            || self.has_pending_dynamic_imports()
            || self.worker_supervisor.has_active_work()
    }

    pub fn network_activity_epoch(&self) -> u64 {
        self.state.borrow().network_response_body_counter
            + self.worker_supervisor.network_activity_epoch()
    }

    pub fn take_pending_console_calls(&self) -> Vec<(String, String, String)> {
        let mut out = std::mem::take(&mut self.state.borrow_mut().pending_console_calls);
        out.extend(self.worker_supervisor.drain_console_calls());
        out
    }

    pub fn set_dialog_policy(&self, accept: bool, prompt_text: Option<String>) {
        let mut state = self.state.borrow_mut();
        state.dialog_accept = accept;
        if let Some(t) = prompt_text {
            state.dialog_prompt_text = Some(t);
        }
    }

    pub fn dialog_policy(&self) -> (bool, Option<String>) {
        let state = self.state.borrow();
        (state.dialog_accept, state.dialog_prompt_text.clone())
    }

    pub fn set_dialog_intercept(
        &self,
        tx: Option<tokio::sync::mpsc::Sender<crate::ops::DialogPause>>,
    ) {
        self.state.borrow_mut().dialog_intercept = tx;
    }

    pub fn set_storage_partition(&self, partition: Option<String>) {
        self.worker_supervisor
            .update_env(|e| e.storage_partition = partition.clone());
        self.state.borrow_mut().storage_partition = partition;
    }

    pub fn set_worker_isolate_hook(&self, hook: Option<crate::runtime::WorkerIsolateHook>) {
        self.worker_supervisor.set_isolate_hook(hook);
    }

    pub fn eval_in_worker(
        &self,
        wid: &str,
        expr: String,
        is_call: bool,
        args_json: String,
        await_promise: bool,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<String, String>>, String> {
        self.worker_supervisor
            .eval_in_worker(wid, expr, is_call, args_json, await_promise)
    }

    pub fn set_intercept_tx(&self, tx: tokio::sync::mpsc::Sender<crate::ops::InterceptedRequest>) {
        self.worker_supervisor
            .update_env(|e| e.intercept_tx = Some(tx.clone()));
        let mut state = self.state.borrow_mut();
        state.intercept_tx = Some(tx);
    }

    pub fn set_intercept_enabled(&self, enabled: bool) {
        self.worker_supervisor
            .update_env(|e| e.intercept_enabled = enabled);
        let mut state = self.state.borrow_mut();
        state.intercept_enabled = enabled;
    }

    pub fn set_callbacks(&self, callbacks: std::sync::Arc<diting_net::CallbackRegistry>) {
        self.worker_supervisor
            .update_env(|e| e.callbacks = Some(callbacks.clone()));
        self.state.borrow_mut().callbacks = Some(callbacks);
    }

    pub fn get_network_response_body(
        &self,
        request_id: &str,
    ) -> Option<crate::ops::StoredNetworkResponseBody> {
        self.state
            .borrow()
            .network_response_bodies
            .get(request_id)
            .map(crate::ops::RetainedNetworkBody::to_stored)
            .or_else(|| self.worker_supervisor.get_response_body(request_id))
    }

    pub fn clear_network_response_bodies(&self) {
        let mut state = self.state.borrow_mut();
        state.network_response_bodies.clear();
        state.network_response_bodies.shrink_to_fit();
        state.network_response_body_order.clear();
        state.network_response_body_order.shrink_to_fit();
        state.network_response_body_bytes = 0;
        self.worker_supervisor.clear_response_bodies();
    }

    pub fn set_cdp_network_enabled(&self, enabled: bool) {
        let mut state = self.state.borrow_mut();
        state.cdp_network_enabled = enabled;
        if !enabled {
            let (max_entries, _, max_total) = crate::ops::effective_js_body_limits(false);
            crate::ops::trim_js_network_response_bodies(&mut state, max_entries, max_total);
        }
    }

    pub fn clear_http_cache(&self) {
        self.state.borrow().http_cache.clear();
    }

    pub fn take_js_network_events(&self) -> Vec<crate::ops::JsNetworkEvent> {
        let mut out: Vec<_> = std::mem::take(&mut self.state.borrow_mut().js_network_events).into();
        out.extend(self.worker_supervisor.drain_network_events());
        out
    }

    pub fn set_timezone(&mut self, tz: Option<&str>) {
        let clean = tz.filter(|tz| !tz.is_empty());
        self.worker_supervisor
            .update_env(|e| e.timezone = clean.map(str::to_string));
        self.worker_supervisor.broadcast_env_overrides();
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            match clean {
                Some(tz) => {
                    if let Some(v) = v8::String::new(scope, tz) {
                        diting_webidl::global_priv_set(scope, g, b"diting#g:tz", v.into());
                    }
                }
                None => {
                    diting_webidl::global_priv_delete(scope, g, b"diting#g:tz");
                }
            }
        });
    }

    pub fn set_locale(&mut self, locale: Option<&str>) {
        let clean = locale.filter(|l| !l.is_empty());
        self.worker_supervisor
            .update_env(|e| e.locale = clean.map(str::to_string));
        self.worker_supervisor.broadcast_env_overrides();
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            match clean {
                Some(locale) => {
                    if let Some(v) = v8::String::new(scope, locale) {
                        diting_webidl::global_priv_set(scope, g, b"diting#g:locale", v.into());
                    }
                }
                None => {
                    diting_webidl::global_priv_delete(scope, g, b"diting#g:locale");
                }
            }
        });
    }

    /// Put this realm's timer wheel on background budget `level` (0 foreground,
    /// 1 1Hz, 2 1-min chained timers) natively without compiling JS.
    pub fn set_timer_background(&mut self, level: u8) {
        self.runtime.set_timer_background(level);
    }

    /// Assign `globalThis.__documentReadyState__ = state` natively.
    pub fn set_ready_state(&mut self, state: &str) {
        self.runtime.set_ready_state(state);
    }

    /// Stamp real navigation start & HTTP fetch timings onto `performance.timing`
    /// and `PerformanceNavigationTiming` without compiling JS.
    pub fn set_navigation_timing(&mut self, info: diting_webidl::NavigationNetworkTiming) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            diting_webidl::stamp_navigation_network_timing(tc, global, info);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Construct and dispatch a trusted lifecycle `Event` on `document` or
    /// `window` natively without compiling JS.
    pub fn dispatch_lifecycle_event(
        &mut self,
        target: diting_runtime::vm::LifecycleTarget,
        event_type: &str,
        bubbles: bool,
        cancelable: bool,
    ) {
        self.runtime
            .dispatch_lifecycle_event(target, event_type, bubbles, cancelable);
    }

    /// Invoke a zero-arg global helper if present and callable (zero JS compile).
    pub fn call_global_void(&mut self, fn_name: &str) {
        self.runtime.call_global_void(fn_name);
    }

    /// Sync CSS `:target` state via the private realm hook (no `globalThis` slot).
    pub fn sync_css_target(&mut self) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let _ = diting_webidl::global_priv_call(tc, global, b"diting#g:syncCssTarget", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Set an `i32` property on `globalThis` without compiling JS.
    pub fn set_global_i32(&mut self, prop: &str, value: i32) {
        self.runtime.set_global_i32(prop, value);
    }

    /// Read `document.characterSet` natively without compiling JS.
    pub fn document_charset(&mut self) -> Option<String> {
        self.runtime.document_charset()
    }

    /// Advance the CSS animation clock directly on `JsState` without entering V8.
    #[cfg(feature = "screenshot")]
    pub fn set_css_time(&self, t: f64) {
        if t.is_finite() && t >= 0.0 {
            let mut gs = self.state.borrow_mut();
            if gs.css_time != Some(t) {
                gs.css_time = Some(t);
                gs.drop_paint_only();
            }
        }
    }

    /// Apply touch emulation natively (`diting#g:setTouch`).
    pub fn set_touch_emulation(&mut self, enabled: bool, points: u32) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let e = v8::Boolean::new(tc, enabled);
            let p = v8::Integer::new_from_unsigned(tc, points);
            let _ =
                diting_webidl::global_priv_call(tc, g, b"diting#g:setTouch", &[e.into(), p.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Apply emulated media features natively (`diting#g:setMediaFeatures`).
    pub fn set_media_features(&mut self, features_json: &str, media: &str) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if let (Some(fj), Some(m)) = (
                v8::String::new(tc, features_json),
                v8::String::new(tc, media),
            ) {
                let _ = diting_webidl::global_priv_call(
                    tc,
                    g,
                    b"diting#g:setMediaFeatures",
                    &[fj.into(), m.into()],
                );
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Clear viewport override natively (`diting#g:clearViewport`).
    pub fn clear_viewport_emulation(&mut self) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:clearViewport", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Apply viewport override natively (`diting#g:setViewport`).
    pub fn set_viewport_emulation(&mut self, w: f32, h: f32, mobile: bool, dpr: f64) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let wv = v8::Number::new(tc, f64::from(w));
            let hv = v8::Number::new(tc, f64::from(h));
            let mv = v8::Boolean::new(tc, mobile);
            let dv = v8::Number::new(tc, dpr);
            let _ = diting_webidl::global_priv_call(
                tc,
                g,
                b"diting#g:setViewport",
                &[wv.into(), hv.into(), mv.into(), dv.into()],
            );
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Apply screen override natively (`diting#g:screenOverride`).
    pub fn set_screen_emulation(
        &mut self,
        panel: Option<(f32, f32)>,
        orientation: Option<(&str, i64)>,
    ) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if let Some(f) = diting_webidl::global_priv_get(tc, g, b"diting#g:screenOverride")
                .and_then(|v| v.try_cast::<v8::Function>().ok())
            {
                let undef: v8::Local<v8::Value> = v8::undefined(tc).into();
                let (wv, hv) = match panel {
                    Some((w, h)) => (
                        v8::Number::new(tc, f64::from(w)).into(),
                        v8::Number::new(tc, f64::from(h)).into(),
                    ),
                    None => (undef, undef),
                };
                let (kv, av) = match orientation {
                    Some((kind, angle)) => (
                        v8::String::new(tc, kind).map(Into::into).unwrap_or(undef),
                        v8::Number::new(tc, angle as f64).into(),
                    ),
                    None => (undef, undef),
                };
                let _ = f.call(tc, g.into(), &[wv, hv, kv, av]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Snapshot the document's active CSP policy list for background module
    /// preloaders (`diting_page`) so preloaded modules enforce the exact same
    /// per-hop CSP as live module fetches.
    pub fn csp_snapshot(&self) -> crate::security::CspPolicyList {
        self.state.borrow().csp.borrow().clone()
    }

    /// True when the document has any enforced or report-only CSP policy.
    pub fn has_csp(&self) -> bool {
        let gs = self.state.borrow();

        !gs.csp.borrow().is_empty() || !gs.csp_report_only_headers.borrow().0.trim().is_empty()
    }

    /// True when the document's CSP policy list has queued violations waiting
    /// to be flushed to JS `SecurityPolicyViolationEvent` / ReportingObserver.
    pub fn has_csp_violations(&self) -> bool {
        let gs = self.state.borrow();

        gs.csp.borrow().has_pending_violations()
    }

    /// Push a script execution context `(base_url, nonce)` directly onto the
    /// Rust import-map context stack without compiling JS or entering V8.
    pub fn push_script_ctx(&self, base_url: &str, nonce: &str) {
        self.state
            .borrow()
            .script_ctx
            .borrow_mut()
            .push(base_url, nonce);
    }

    /// Register a script URL's `(base_url, nonce)` context directly in Rust.
    pub fn register_script_ctx(&self, url: &str, base_url: &str, nonce: &str) {
        self.state
            .borrow()
            .script_ctx
            .borrow_mut()
            .register(url, base_url, nonce);
    }

    /// Register full [`diting_runtime::modules::ScriptHostOptions`] for a
    /// script or module referrer URL before compilation.
    pub fn register_script_referrer_opts(
        &self,
        referrer: &str,
        opts: diting_runtime::modules::ScriptHostOptions,
    ) {
        self.state
            .borrow()
            .script_ctx
            .borrow_mut()
            .register_referrer_opts(referrer, opts);
    }

    /// Pop the top script execution context directly in Rust without V8.
    pub fn pop_script_ctx(&self) {
        self.state.borrow().script_ctx.borrow_mut().pop();
    }

    /// Install parser script order globals (`__parserScriptOrder`,
    /// `__parserScriptIdx`, `__parserNonExecScripts`, `__parserScriptCeiling`)
    /// and stamp `_ditingPrepDoc = document` on each parser script wrapper
    /// directly via V8 without compiling JS.
    pub fn init_parser_script_order(&mut self, order: &[u32], non_exec: &[u32]) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let arr = v8::Array::new(tc, order.len() as i32);
            let idx_map = v8::Map::new(tc);
            for (i, &nid) in order.iter().enumerate() {
                let nv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
                let iv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, i as u32).into();
                let _ = arr.set_index(tc, i as u32, nv);
                let _ = idx_map.set(tc, nv, iv);
            }
            let ne_set = v8::Set::new(tc);
            for &nid in non_exec {
                let nv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
                let _ = ne_set.add(tc, nv);
            }
            let set_g = |s: &mut v8::PinScope<'_, '_>, name: &str, val: v8::Local<v8::Value>| {
                if let Some(k) = v8::String::new(s, name) {
                    let _ = g.set(s, k.into(), val);
                }
            };
            set_g(tc, "__parserScriptOrder", arr.into());
            set_g(tc, "__parserScriptIdx", idx_map.into());
            set_g(tc, "__parserNonExecScripts", ne_set.into());
            let neg1: v8::Local<v8::Value> = v8::Integer::new(tc, -1).into();
            set_g(tc, "__parserScriptCeiling", neg1);

            let doc_v = v8::String::new(tc, "document").and_then(|k| g.get(tc, k.into()));
            if let (Some(doc), Some(pk)) = (doc_v, v8::String::new(tc, "_ditingPrepDoc")) {
                for &nid in order {
                    if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, nid as i32) {
                        let has = el.get(tc, pk.into()).is_some_and(|v| v.boolean_value(tc));
                        if !has {
                            let _ = el.set(tc, pk.into(), doc);
                        }
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Mark parser-inserted `<script>` elements as already started in Rust
    /// `JsState::already_started_scripts` and on their V8 wrappers without
    /// compiling JS (O(delta) instead of O(N²)).
    pub fn mark_parser_scripts_started(&mut self, nids: &[u32]) {
        if nids.is_empty() {
            return;
        }
        {
            let gs = self.state.borrow();
            let mut started = gs.dom_core.already_started_scripts.borrow_mut();
            if let Some(dom) = gs.dom.as_ref() {
                for &nid in nids {
                    let node_id = diting_dom::NodeId::new(nid);
                    let is_script = dom.get_node(node_id).is_some_and(|n| {
                        n.as_element()
                            .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("script"))
                    });
                    if is_script {
                        started.insert(node_id);
                    }
                }
            } else {
                started.extend(nids.iter().copied().map(diting_dom::NodeId::new));
            }
        }
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(sk) = v8::String::new(tc, "_ditingScriptStarted") else {
                return;
            };
            let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
            for &nid in nids {
                if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, nid as i32) {
                    let _ = el.set(tc, sk.into(), tr);
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Flush queued CSP violations to JS `SecurityPolicyViolationEvent` /
    /// ReportingObserver without compiling JS.
    pub fn flush_csp_violations(&mut self, nid: Option<u32>, line: u32, col: u32) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if let Some(n) = nid {
                let nv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, n).into();
                let lv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, line).into();
                let cv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, col).into();
                let _ = diting_webidl::global_priv_call(
                    tc,
                    g,
                    b"diting#g:flushCspViolations",
                    &[nv, lv, cv],
                );
            } else {
                let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:flushCspViolations", &[]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Sweep parser-inserted style/handler CSP checks up to `nid` natively.
    pub fn sweep_parser_csp(&mut self, nid: u32) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:flushCspViolations", &[]);
            let nv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:sweepParserCsp", &[nv]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// True if `diting#g:parserStylePosInit` has already been initialized on this realm.
    pub fn is_parser_style_pos_inited(&mut self) -> bool {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            diting_webidl::global_priv_get(scope, g, b"diting#g:parserStylePosInit")
                .is_some_and(|v| v.boolean_value(scope))
        })
    }

    /// Populate `diting#g:parserStylePos`, `diting#g:parserStyledNids`, and
    /// `diting#g:parserStylePosInit` natively without compiling JS.
    pub fn init_parser_style_positions(
        &mut self,
        positions: &[(u32, u32, u32)],
        styled_nids: &[u32],
    ) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if diting_webidl::global_priv_get(tc, g, b"diting#g:parserStylePosInit")
                .is_some_and(|v| v.boolean_value(tc))
            {
                return;
            }
            let tv = v8::Boolean::new(tc, true);
            diting_webidl::global_priv_set(tc, g, b"diting#g:parserStylePosInit", tv.into());
            let pos_obj = v8::Object::new(tc);
            for &(snid, line, col) in positions {
                if let Some(sk) = v8::String::new(tc, &snid.to_string()) {
                    let pair = v8::Array::new(tc, 2);
                    let _ = pair.set_index(tc, 0, v8::Integer::new_from_unsigned(tc, line).into());
                    let _ = pair.set_index(tc, 1, v8::Integer::new_from_unsigned(tc, col).into());
                    let _ = pos_obj.set(tc, sk.into(), pair.into());
                }
            }
            let styled_set = v8::Set::new(tc);
            for &nid in styled_nids {
                let _ = styled_set.add(tc, v8::Integer::new_from_unsigned(tc, nid).into());
            }
            diting_webidl::global_priv_set(tc, g, b"diting#g:parserStylePos", pos_obj.into());
            diting_webidl::global_priv_set(tc, g, b"diting#g:parserStyledNids", styled_set.into());
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:flushCspViolations", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Dispatch a trusted `load`/`error` event on a parser `<script>` natively
    /// without compiling JS. When `with_anchor` is true (parser-inserted sync
    /// scripts), preserves the `document.write()` insertion point during the
    /// handler per HTML §4.12.1.1.
    pub fn fire_parser_script_event(
        &mut self,
        nid: u32,
        event_name: &str,
        flush_csp: bool,
        with_anchor: bool,
    ) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if flush_csp {
                let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:flushCspViolations", &[]);
            }
            if let Some(f) = v8::String::new(tc, "__fireParserScriptEvent")
                .and_then(|k| g.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                && let Some(ev_v) = v8::String::new(tc, event_name)
            {
                let nv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
                let av: v8::Local<v8::Value> = v8::Boolean::new(tc, with_anchor).into();
                let _ = f.call(tc, g.into(), &[nv, ev_v.into(), av]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Increment/decrement the document's `ignore-destructive-writes` counter
    /// (HTML §8.4.3) around non-parser-blocking external script execution.
    pub fn bump_ignore_destructive_writes(&mut self, delta: i32) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let cur = diting_webidl::global_priv_get(scope, g, b"diting#g:ignoreDestructiveWrites")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let nxt = v8::Integer::new(scope, (cur + delta).max(0));
            diting_webidl::global_priv_set(
                scope,
                g,
                b"diting#g:ignoreDestructiveWrites",
                nxt.into(),
            );
        });
    }

    pub fn export_markdown_styles(
        &self,
    ) -> Option<std::collections::HashMap<diting_dom::NodeId, MarkdownStyle>> {
        self.export_markdown_styles_with_frames(&[])
    }

    #[cfg(feature = "screenshot")]
    pub fn export_markdown_styles_with_frames(
        &self,
        frame_roots: &[(diting_dom::NodeId, String)],
    ) -> Option<std::collections::HashMap<diting_dom::NodeId, MarkdownStyle>> {
        let state = self.state.borrow();
        let dom = state.dom.as_ref()?;
        crate::ops::export_computed_styles_map(
            &state,
            dom,
            frame_roots,
            |styles, hover_revealed| {
                styles
                    .iter()
                    .map(|(&id, s)| {
                        (
                            id,
                            MarkdownStyle::from_computed(s, hover_revealed.contains(&id)),
                        )
                    })
                    .collect()
            },
        )
    }

    #[cfg(not(feature = "screenshot"))]
    pub fn export_markdown_styles_with_frames(
        &self,
        _frame_roots: &[(diting_dom::NodeId, String)],
    ) -> Option<std::collections::HashMap<diting_dom::NodeId, MarkdownStyle>> {
        None
    }
}

/// Compact per-element CSS cascade flags consumed by `diting_page`'s
/// `MarkdownDom` visibility and layout-boundary wrapper.
#[derive(Clone, Copy, Debug, Default)]
pub struct MarkdownStyle {
    pub display_none: bool,
    pub display_contents: bool,
    pub display_inline: bool,
    pub display_inline_block: bool,
    pub display_inline_container: bool,
    pub display_inline_list_item: bool,
    pub display_flex_col: bool,
    pub display_flex_row: bool,
    pub display_grid: bool,
    pub display_inline_grid: bool,
    pub out_of_flow_positioned: bool,
    pub floated: bool,
    pub visibility_hidden: bool,
    pub visibility_collapse: bool,
    pub own_visibility: bool,
    pub hides_contents: bool,
    pub opacity_zero: bool,
    pub visually_clipped: bool,
    pub inline_block_has_box_spacing: bool,
    pub margin_inline_start: bool,
    pub margin_inline_end: bool,
    pub pseudo_before_separator: bool,
    pub pseudo_after_separator: bool,
    pub is_sup: bool,
    pub is_sub: bool,
    pub hover_revealed: bool,
}

#[cfg(feature = "screenshot")]
fn clip_path_collapses(clip_path: Option<&str>) -> bool {
    let Some(raw) = clip_path else {
        return false;
    };
    let s = raw.trim().to_ascii_lowercase();
    if let Some(inner) = s.strip_prefix("inset(").and_then(|r| r.strip_suffix(')')) {
        let mut pcts = Vec::new();
        for tok in inner.split_whitespace() {
            if tok == "round" {
                break;
            }
            if let Some(p) = tok.strip_suffix('%').and_then(|n| n.parse::<f32>().ok()) {
                pcts.push(p);
            } else {
                return false;
            }
        }
        return match pcts.as_slice() {
            [a] => *a >= 50.0,
            [v, h] => *v >= 50.0 || *h >= 50.0,
            [t, h, b] => (t + b) >= 100.0 || *h >= 50.0,
            [t, r, b, l] => (t + b) >= 100.0 || (l + r) >= 100.0,
            _ => false,
        };
    }
    if let Some(inner) = s.strip_prefix("circle(").and_then(|r| r.strip_suffix(')')) {
        let first = inner.split_whitespace().next().unwrap_or("");
        return matches!(first, "0" | "0px" | "0%");
    }
    if s.starts_with("rect(") {
        return clip_rect_collapses(Some(raw), false);
    }
    false
}

#[cfg(feature = "screenshot")]
fn parse_clip_coord_px(tok: &str) -> Option<Option<f32>> {
    let t = tok.trim();
    if t.eq_ignore_ascii_case("auto") {
        return Some(None);
    }
    if t == "0" {
        return Some(Some(0.0));
    }
    t.strip_suffix("px")
        .and_then(|n| n.trim().parse::<f32>().ok())
        .map(Some)
}

#[cfg(feature = "screenshot")]
fn clip_rect_collapses(clip: Option<&str>, allow_1px_box: bool) -> bool {
    let Some(raw) = clip else {
        return false;
    };
    let s = raw.trim().to_ascii_lowercase();
    let Some(inner) = s.strip_prefix("rect(").and_then(|r| r.strip_suffix(')')) else {
        return false;
    };
    let toks: Vec<&str> = inner
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if toks.len() != 4 {
        return false;
    }
    let (Some(top), Some(right), Some(bottom), Some(left)) = (
        parse_clip_coord_px(toks[0]),
        parse_clip_coord_px(toks[1]),
        parse_clip_coord_px(toks[2]),
        parse_clip_coord_px(toks[3]),
    ) else {
        return false;
    };
    let v_zero = matches!((top, bottom), (Some(t), Some(b)) if t >= b);
    let h_zero = matches!((left, right), (Some(l), Some(r)) if l >= r);
    if v_zero || h_zero {
        return true;
    }
    allow_1px_box
        && matches!((top, bottom), (Some(t), Some(b)) if (b - t) <= 1.0)
        && matches!((left, right), (Some(l), Some(r)) if (r - l) <= 1.0)
}

#[cfg(feature = "screenshot")]
impl MarkdownStyle {
    fn from_computed(s: &diting_css::ComputedStyle, hover_revealed: bool) -> Self {
        use diting_css::{
            BoxSizing, ContentVisibility, Display, FlexDirection, Length, Overflow, PositionMode,
            VerticalAlign, Visibility,
        };
        let display = s.display.unwrap_or(Display::Inline);
        let is_flex_col = display == Display::Flex
            && matches!(
                s.flex_direction,
                Some(FlexDirection::Column | FlexDirection::ColumnReverse)
            );
        let out_of_flow_positioned = matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        );
        let is_tiny = |len: Option<Length>| matches!(len, Some(Length::Px(px)) if px <= 1.0);
        let is_zero = |len: Option<Length>| matches!(len, Some(Length::Px(px)) if px <= 0.0);
        let has_positive_len = |len: Option<Length>| match len {
            Some(Length::Px(px)) => px > 0.0,
            Some(Length::Percent(pct)) => pct > 0.0,
            Some(Length::Calc { percent, px }) => percent > 0.0 || px > 0.0,
            _ => false,
        };
        let overflow_x_clips = matches!(s.overflow_x, Some(Overflow::Hidden | Overflow::Clip));
        let overflow_y_clips = matches!(s.overflow_y, Some(Overflow::Hidden | Overflow::Clip));
        let overflow_clips = overflow_x_clips && overflow_y_clips;
        let is_border_box = s.box_sizing == Some(BoxSizing::BorderBox);
        let zero_width_clipped = is_zero(s.width)
            && overflow_x_clips
            && !has_positive_len(s.min_width)
            && s.min_width_expr.is_none()
            && (is_border_box
                || (!has_positive_len(s.padding.left) && !has_positive_len(s.padding.right)));
        let zero_height_clipped = is_zero(s.height)
            && overflow_y_clips
            && !has_positive_len(s.min_height)
            && (is_border_box
                || (!has_positive_len(s.padding.top) && !has_positive_len(s.padding.bottom)));
        let zero_box_clipped = zero_width_clipped || zero_height_clipped;
        let min_margin_px = if display == Display::Inline { 3.0 } else { 1.0 };
        let pos_len = |len: Option<Length>| match len {
            Some(Length::Px(px)) => px >= min_margin_px,
            Some(Length::Percent(pct)) => pct > 0.0,
            Some(Length::Calc { percent, px }) => percent > 0.0 || px >= min_margin_px,
            _ => false,
        };
        let margin_inline_start = !s.display_contents && pos_len(s.margin.left);
        let margin_inline_end = !s.display_contents && pos_len(s.margin.right);
        let has_horiz_margin = margin_inline_start || margin_inline_end;
        let display_inline_container = (display == Display::Flex && s.display_inline_flex)
            || (display == Display::Grid && s.display_inline_grid)
            || (display == Display::Table && s.display_inline_table);
        let inline_block_has_box_spacing = (display == Display::InlineBlock
            || display_inline_container)
            && (s.width.is_some()
                || has_positive_len(s.min_width)
                || has_horiz_margin
                || (display_inline_container
                    && (pos_len(s.padding.left) || pos_len(s.padding.right))));
        let content_visibility_applies = !s.display_contents
            && !matches!(
                display,
                Display::None
                    | Display::Inline
                    | Display::Table
                    | Display::TableRow
                    | Display::TableCaption
            );
        let pseudo_separates = |ps: &diting_css::ComputedStyle| -> bool {
            if matches!(ps.display, Some(Display::None))
                || matches!(
                    ps.position,
                    Some(PositionMode::Absolute | PositionMode::Fixed)
                )
            {
                return false;
            }
            if has_positive_len(ps.width)
                || has_positive_len(ps.margin.left)
                || has_positive_len(ps.margin.right)
                || has_positive_len(ps.padding.left)
                || has_positive_len(ps.padding.right)
                || has_positive_len(ps.border_width.left)
                || has_positive_len(ps.border_width.right)
            {
                return true;
            }
            ps.content_resolved.as_deref().is_some_and(|c| {
                c.chars().any(|ch| {
                    ch.is_whitespace()
                        || matches!(ch, '•' | '·' | '|' | '/' | '—' | '–' | '›' | '»' | '→')
                })
            })
        };
        let pseudo_before_separator = s
            .pseudos
            .as_ref()
            .and_then(|p| p.before.as_ref())
            .is_some_and(pseudo_separates);
        let pseudo_after_separator = s
            .pseudos
            .as_ref()
            .and_then(|p| p.after.as_ref())
            .is_some_and(pseudo_separates);
        Self {
            display_none: display == Display::None,
            display_contents: s.display_contents,
            display_inline: display == Display::Inline
                && !s.display_inline_list_item
                && !s.display_contents,
            display_inline_block: display == Display::InlineBlock,
            display_inline_container,
            display_inline_list_item: s.display_inline_list_item,
            display_flex_col: is_flex_col,
            display_flex_row: display == Display::Flex && !is_flex_col,
            display_grid: display == Display::Grid && !s.display_inline_grid,
            display_inline_grid: display == Display::Grid && s.display_inline_grid,
            out_of_flow_positioned,
            floated: s.float_side.is_some(),
            visibility_hidden: s.visibility == Some(Visibility::Hidden),
            visibility_collapse: s.visibility == Some(Visibility::Collapse),
            own_visibility: s.visibility_declared,
            hides_contents: content_visibility_applies
                && s.content_visibility == Some(ContentVisibility::Hidden),
            opacity_zero: s.opacity.is_some_and(|o| {
                o <= 0.0
                    || (o <= 0.01
                        && out_of_flow_positioned
                        && is_tiny(s.width)
                        && is_tiny(s.height))
            }),
            visually_clipped: (out_of_flow_positioned
                && is_tiny(s.width)
                && is_tiny(s.height)
                && overflow_clips)
                || zero_box_clipped
                || clip_path_collapses(s.clip_path.as_deref())
                || (out_of_flow_positioned && clip_rect_collapses(s.clip.as_deref(), true)),
            inline_block_has_box_spacing,
            margin_inline_start,
            margin_inline_end,
            pseudo_before_separator,
            pseudo_after_separator,
            is_sup: s.vertical_align == Some(VerticalAlign::Super),
            is_sub: s.vertical_align == Some(VerticalAlign::Sub),
            hover_revealed,
        }
    }
}
