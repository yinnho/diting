//! Host→realm wiring: the setters and drains the embedding uses to hand
//! page state into the JS realm (DOM, net client, cookie jar, referrer,
//! charset, sheets, resource timings, dialog policy, interception channel)
//! and to pull settled work back out (pending navigation, console calls,
//! network events/bodies, dynamic-script in-flight counts). Split from the
//! module root (god-file ratchet); pure plumbing, no V8 entry of its own.
use super::JsRuntime;
use crate::ops::JsState;
use diting_dom::DomTree;

impl JsRuntime {
    pub fn set_cookie_jar(&self, jar: std::sync::Arc<diting_net::CookieJar>) {
        self.state.borrow_mut().cookie_jar = Some(jar);
    }

    /// Parse and merge an inline document import map (upstream 34373c3).
    /// Rules which would alter already-observed module resolutions are
    /// discarded while unrelated new rules remain available, matching
    /// Chromium's multiple-map model.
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
        self.module_loader.set_http_client(client.clone());
        self.state.borrow_mut().http_client = Some(client);
    }

    /// Pre-populate the per-document ES module cache (used after parallel
    /// `<script type=module>` and `<link rel=modulepreload>` prefetch so
    /// subsequent `import` / `import()` edges resolve without duplicate wire
    /// fetches).
    pub fn seed_module_cache(&self, url: String, code: String) {
        self.module_loader.seed_cache(url, code);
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

    pub fn set_dom(&self, dom: DomTree) {
        self.module_loader.clear_cache();
        let mut st = self.state.borrow_mut();
        st.dom = Some(dom);
        // The xpath snapshot cache keys on (mutation epoch, root NodeId) —
        // both collide across documents: a fresh tree restarts its epoch at
        // small values and the document node is always slot 0. Drop it with
        // the rest of the per-document state below.
        *st.xpath_snapshot_cache.borrow_mut() = None;
        // New document: the previous page's scroll offset and image bodies
        // mean nothing here (stale URLs would simply miss, but they'd hold
        // memory until the entry cap evicts them). Transitions must be
        // cleared outright: their node ids are per-document, and the new
        // document reuses the same id space.
        #[cfg(feature = "screenshot")]
        {
            st.scroll_offset = (0.0, 0.0);
            st.image_bytes.borrow_mut().clear();
            st.image_order.borrow_mut().clear();
            st.css_transitions.borrow_mut().clear();
        }
    }

    #[cfg_attr(not(test), allow(dead_code))] // used by suspend_js/resume_js lifecycle tests
    pub fn take_dom(&self) -> Option<DomTree> {
        self.state.borrow_mut().dom.take()
    }

    pub fn with_dom<R>(&self, f: impl FnOnce(&DomTree) -> R) -> Option<R> {
        let state = self.state.borrow();
        state.dom.as_ref().map(f)
    }

    /// Read access to the shared JS state (scroll offset mirror, image byte
    /// table, viewport) for the band-paint frame paths. The closure must not
    /// re-enter the runtime (same contract as `with_dom`).
    /// document.currentScript's backing slot, written by the Rust script
    /// runner around each parser script's eval. The typed face replaces
    /// string-injected `globalThis.__currentScriptNid=…` evals — two full
    /// script compilations per parser script just to poke one integer.
    /// JS-side bracketing (dynamic scripts) and the getter read it through
    /// op_current_script_swap/get; one store, no dual state.
    pub fn set_current_script(&self, nid: u32) {
        let state = self.state.borrow();
        *state.current_script.borrow_mut() = nid;
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&JsState) -> R) -> R {
        let state = self.state.borrow();
        f(&state)
    }

    /// Mutating variant of [`with_state`]. Field writes that affect layout
    /// (e.g. the image byte table) must also drop `layout_cache` —
    /// `ops::store_image_bytes` already does.
    #[cfg(feature = "screenshot")]
    pub fn with_state_mut<R>(&self, f: impl FnOnce(&mut JsState) -> R) -> R {
        let mut state = self.state.borrow_mut();
        f(&mut state)
    }

    pub fn set_url(&self, url: &str) {
        self.state.borrow().document.set_url(url);
    }

    /// Commit this realm onto the page's document. Called after
    /// construction (`__diting_init` has already run) so the swap matches
    /// the old setter order: page scripts see the attached document, the
    /// constructor's blank one does not leak out.
    pub fn attach_document(&self, document: std::rc::Rc<crate::Document>) {
        self.state.borrow_mut().document = document;
    }

    /// Record the page's layout posture on a realm that has not painted yet.
    /// `init_js` calls this after construction, so the direct-runtime default
    /// (`OnDemand`) never reaches a `Page`.
    pub fn adopt_layout_policy(&self, policy: crate::LayoutPolicy) {
        self.state.borrow_mut().adopt_layout_policy(policy);
    }

    /// Change the posture of a live realm and drop any memoized box tree.
    pub fn set_layout_policy(&self, policy: crate::LayoutPolicy) {
        self.state.borrow_mut().set_layout_policy(policy);
    }

    pub fn set_scrollbars_hidden(&self, hidden: bool) {
        self.state.borrow().set_scrollbars_hidden(hidden);
    }

    /// Take the session-history jump page JS queued (history.back/forward/
    /// go crossing a document boundary) — an absolute entry index.
    /// Non-consuming peek at [`Self::take_pending_history_jump`].
    pub fn has_pending_history_jump(&self) -> bool {
        self.state.borrow().pending_history_jump.is_some()
    }

    pub fn take_pending_history_jump(&self) -> Option<i32> {
        self.state.borrow_mut().pending_history_jump.take()
    }

    /// Set the document's character encoding (WHATWG canonical name). Backs
    /// `document.characterSet` and the `<a>`/`<area>` URL query encoding
    /// override for legacy-charset documents.
    pub fn set_encoding(&self, encoding: &str) {
        self.state.borrow().document.set_encoding(encoding);
    }

    /// Set the main response's MIME type (lowercased, no parameters). Backs
    /// `document.contentType`. Empty = no Content-Type was delivered.
    pub fn set_content_type(&self, content_type: &str) {
        self.state.borrow().document.set_content_type(content_type);
    }

    pub fn set_title(&self, title: &str) {
        self.state.borrow().document.set_title(title);
    }

    /// Set the source document URL exposed as `document.referrer`
    /// (navigation referrer semantics, upstream edb1785).
    pub fn set_referrer(&self, referrer: &str) {
        self.state.borrow().document.set_referrer(referrer);
    }

    /// Set the Referrer Policy the main response delivered via its
    /// `Referrer-Policy` header; it establishes the document's policy
    /// outright, beating any <meta name=referrer> in the markup.
    pub fn set_referrer_policy(&self, policy: &str) {
        self.state.borrow().document.set_referrer_policy(policy);
    }

    pub fn set_blocked_urls(&self, patterns: Vec<String>) {
        self.state.borrow_mut().blocked_urls = patterns;
    }

    pub fn set_csp(&self, csp: crate::security::CspPolicyList) {
        *self.state.borrow().csp.borrow_mut() = csp;
    }

    pub fn set_csp_report_only_headers(
        &self,
        csp_report_only: String,
        reporting_endpoints: String,
        report_to: String,
    ) {
        *self.state.borrow().csp_report_only_headers.borrow_mut() =
            (csp_report_only, reporting_endpoints, report_to);
    }

    pub fn add_csp_header(&self, header_value: &str) {
        self.state
            .borrow()
            .csp
            .borrow_mut()
            .add_header_value(header_value);
    }

    pub fn add_csp_meta(&self, content: &str) {
        self.state
            .borrow()
            .csp
            .borrow_mut()
            .add_meta_content(content);
    }

    pub fn csp_allows_external_script(&self, script_url: &url::Url, nonce: Option<&str>) -> bool {
        let gs = self.state.borrow();
        let csp = gs.csp.borrow();
        if csp.is_empty() {
            return true;
        }
        let doc_url = url::Url::parse(&gs.document.url()).ok();
        csp.allows_external_script(doc_url.as_ref(), script_url, nonce)
    }

    pub fn csp_allows_inline_script(&self, code: &str, nonce: Option<&str>) -> bool {
        let gs = self.state.borrow();
        let csp = gs.csp.borrow();
        csp.is_empty() || csp.allows_inline_script(code, nonce)
    }

    pub fn csp_allows_external_style(&self, style_url: &url::Url, nonce: Option<&str>) -> bool {
        let gs = self.state.borrow();
        let csp = gs.csp.borrow();
        if csp.is_empty() {
            return true;
        }
        let doc_url = url::Url::parse(&gs.document.url()).ok();
        csp.allows_external_style(doc_url.as_ref(), style_url, nonce)
    }

    pub fn csp_allows_inline_style(&self, css: &str, nonce: Option<&str>) -> bool {
        let gs = self.state.borrow();
        let csp = gs.csp.borrow();
        csp.is_empty() || csp.allows_inline_style(css, nonce)
    }

    pub fn set_bypass_service_worker(&self, bypass: bool) {
        self.state.borrow().bypass_service_worker.set(bypass);
    }

    pub fn set_cache_disabled(&self, disabled: bool) {
        self.state.borrow().cache_disabled.set(disabled);
    }

    #[cfg(feature = "screenshot")]
    pub fn get_image_bytes(&self, url: &str) -> Option<std::sync::Arc<Vec<u8>>> {
        self.state.borrow().image_bytes.borrow().get(url).cloned()
    }

    pub fn sw_registrations(&self) -> Vec<crate::ops::StoredSwRegistration> {
        self.state.borrow().sw_registrations.borrow().clone()
    }

    pub fn set_sw_registrations(&self, regs: Vec<crate::ops::StoredSwRegistration>) {
        self.state.borrow().sw_registrations.replace(regs);
    }

    /// External stylesheet bodies (absolute URL → CSS text) fetched during
    /// navigation. The layout pipeline joins them into the cascade
    /// (getComputedStyle/gBCR see the authored styles) and
    /// `document.styleSheets` builds its rule lists from them.
    pub fn set_ext_sheets(&self, sheets: std::collections::HashMap<String, String>) {
        *self.state.borrow_mut().ext_sheets.borrow_mut() = sheets;
    }

    /// Hand off document-scoped `<link rel="preload" as="script">` and parser
    /// script background fetches into the realm so `<link rel="preload">` and
    /// dynamic `<script src>` reuse the t=0 download instead of re-fetching.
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

    /// Append real per-request fetch timings for the JS resource-timing
    /// buffer (#126). Called from the navigation pipeline as stylesheet
    /// and script fetches complete; the page's fetch/XHR shims record
    /// their own entries in-page, in the resource clock directly.
    pub fn push_resource_timings(&self, recs: Vec<crate::ops::ResourceTimingRecord>) {
        self.state
            .borrow_mut()
            .resource_timings
            .borrow_mut()
            .extend(recs);
    }

    pub fn take_pending_navigation(&self) -> Option<(String, String, String)> {
        self.state.borrow_mut().pending_navigation.take()
    }

    /// Non-consuming peek at [`Self::take_pending_navigation`]: a settle loop
    /// asks this before paying for a drain attempt, so quiet pages never
    /// enter the navigation path at all.
    pub fn has_pending_navigation(&self) -> bool {
        self.state.borrow().pending_navigation.is_some()
    }

    /// Whether page JS ran `document.write()` since the last drain (see
    /// `JsState::pending_write_nav`).
    pub fn take_pending_write_nav(&self) -> bool {
        self.state.borrow_mut().pending_write_nav.replace(false)
    }

    /// Whether any dynamic `<script src>` fetch is still in flight. Dynamic
    /// scripts ride the op-level client cache, invisible to the page-level
    /// http_client's active_requests() counter, so the settle loop asks here
    /// before cutting a page short at its fast-path deadline (upstream
    /// a6bb741).
    pub fn has_pending_dynamic_scripts(&self) -> bool {
        self.state.borrow().dynamic_script_fetches.get() > 0
    }

    /// An ES `import()` whose graph is still loading or evaluating. The
    /// module loader's fetches are not `__inflightFetches` and not the
    /// classic `<script src>` counter, so a settle probe that only looks
    /// at those two reports a SPA shell as quiet while the route chunk is
    /// still on the wire (Arco's `/vue/component/table`).
    pub fn has_pending_dynamic_imports(&self) -> bool {
        self.runtime.has_pending_dynamic_imports()
    }

    /// Classic dynamic scripts and ES `import()` graphs. Either one means
    /// the page still owes a chunk; a shell read before it lands is the
    /// nav, not the document.
    pub fn has_pending_module_load(&self) -> bool {
        self.has_pending_dynamic_scripts() || self.has_pending_dynamic_imports()
    }

    /// Monotonic counter of completed or failed script-initiated network
    /// requests (`fetch()` / `XMLHttpRequest`) on this realm. Used by
    /// `Page::wait_dom_stable` to reset the DOM quiet window when a background
    /// response lands right before its state commit mutates the DOM.
    pub fn network_activity_epoch(&self) -> u64 {
        self.state.borrow().network_response_body_counter
    }

    /// Drain queued console calls (level, message, page URL at log time)
    /// captured by `op_console_msg`. The CDP layer turns each into a
    /// `Runtime.consoleAPICalled` event.
    pub fn take_pending_console_calls(&self) -> Vec<(String, String, String)> {
        std::mem::take(&mut self.state.borrow_mut().pending_console_calls)
    }

    /// Session-side dialog policy for window.confirm/prompt (see
    /// `JsState::dialog_accept`). `prompt_text` is what prompt() returns when
    /// accepted; None leaves the stored text unchanged so callers can flip
    /// the answer without retyping it.
    pub fn set_dialog_policy(&self, accept: bool, prompt_text: Option<String>) {
        let mut state = self.state.borrow_mut();
        state.dialog_accept = accept;
        if let Some(t) = prompt_text {
            state.dialog_prompt_text = Some(t);
        }
    }

    /// Current dialog policy: (accept, prompt_text).
    pub fn dialog_policy(&self) -> (bool, Option<String>) {
        let state = self.state.borrow();
        (state.dialog_accept, state.dialog_prompt_text.clone())
    }

    /// Arm or disarm interactive CDP dialog interception on this realm.
    pub fn set_dialog_intercept(
        &self,
        tx: Option<tokio::sync::mpsc::UnboundedSender<crate::ops::DialogPause>>,
    ) {
        self.state.borrow_mut().dialog_intercept = tx;
    }

    /// Scope `localStorage` to a named partition (CDP BrowserContext isolation).
    pub fn set_storage_partition(&self, partition: Option<String>) {
        self.state.borrow_mut().storage_partition = partition;
    }

    /// Wire up the interception channel without enabling interception.
    /// Use set_intercept_enabled separately. The two were entangled before
    /// and every navigation auto-enabled interception, which made
    /// `fetch()` from page JS hang forever waiting for a CDP client to
    /// answer Fetch.requestPaused events that the client never asked for.
    pub fn set_intercept_tx(
        &self,
        tx: tokio::sync::mpsc::UnboundedSender<crate::ops::InterceptedRequest>,
    ) {
        let mut state = self.state.borrow_mut();
        state.intercept_tx = Some(tx);
    }

    /// Enable/disable interception for the wired channel. Kept separate from
    /// `set_intercept_tx` on purpose: the two were entangled once and every
    /// navigation auto-enabled interception, which made `fetch()` from page JS
    /// hang forever waiting for a CDP client to answer Fetch.requestPaused
    /// events the client never asked for. The CDP bridge now drives both —
    /// but only after the client explicitly calls Fetch.enable.
    pub fn set_intercept_enabled(&self, enabled: bool) {
        let mut state = self.state.borrow_mut();
        state.intercept_enabled = enabled;
    }

    /// Attach the owning page's passive network-observer registry, so
    /// script-initiated fetch()/XHR requests fire its on_request/on_response
    /// callbacks (upstream #408). None detaches (bare runtimes).
    pub fn set_callbacks(&self, callbacks: std::sync::Arc<diting_net::CallbackRegistry>) {
        self.state.borrow_mut().callbacks = Some(callbacks);
    }

    /// Retained response body for a script-initiated request, keyed by its
    /// `fetch-{N}` id. See `JsState::network_response_bodies`.
    pub fn get_network_response_body(
        &self,
        request_id: &str,
    ) -> Option<crate::ops::StoredNetworkResponseBody> {
        self.state
            .borrow()
            .network_response_bodies
            .get(request_id)
            .cloned()
    }

    pub fn clear_network_response_bodies(&self) {
        let mut state = self.state.borrow_mut();
        state.network_response_bodies.clear();
        state.network_response_body_order.clear();
        state.network_response_body_bytes = 0;
    }

    /// Drain network events recorded for script-initiated requests into the
    /// owning Page's event list. Idempotent (the queue is taken), so calling
    /// repeatedly never duplicates events.
    pub fn take_js_network_events(&self) -> Vec<crate::ops::JsNetworkEvent> {
        std::mem::take(&mut self.state.borrow_mut().js_network_events)
    }

    /// Pin or clear the page timezone (`Emulation.setTimezoneOverride`).
    /// The bootstrap reads `globalThis.__diting_tz` per call, so this takes
    /// effect on the live realm without touching process-global ICU.
    pub fn set_timezone(&mut self, tz: Option<&str>) {
        let source = match tz.filter(|tz| !tz.is_empty()) {
            Some(tz) => {
                let escaped = tz.replace('\\', "\\\\").replace('\'', "\\'");
                format!("globalThis.__diting_tz = '{escaped}';")
            }
            None => "delete globalThis.__diting_tz;".to_string(),
        };
        let _ = self.runtime.execute_script("<set-tz>", &source);
    }

    /// Pin or clear the page locale (`Emulation.setLocaleOverride`, #153).
    /// The bootstrap's `__ditingLocaleArg` reads `globalThis.__diting_locale`
    /// per call — the pin outranks the language `__ditingLangList` derives,
    /// so this takes effect on the live realm without destroying the persona
    /// or touching process-global ICU. It moves Intl's default locale and
    /// nothing else: navigator.language reads `__diting_lang`
    /// (`set_navigator_language`), as in Chrome where the two are separate.
    pub fn set_locale(&mut self, locale: Option<&str>) {
        let source = match locale.filter(|l| !l.is_empty()) {
            Some(locale) => {
                let escaped = locale.replace('\\', "\\\\").replace('\'', "\\'");
                format!("globalThis.__diting_locale = '{escaped}';")
            }
            None => "delete globalThis.__diting_locale;".to_string(),
        };
        let _ = self.runtime.execute_script("<set-locale>", &source);
    }

    /// Snapshot cascaded style flags per DOM element for `MarkdownDom`
    /// visibility and layout-boundary projection. On `Mock`-policy pages this
    /// runs only the CSS cascade (no taffy/swash box solve).
    pub fn export_markdown_styles(
        &self,
    ) -> Option<std::collections::HashMap<diting_dom::NodeId, MarkdownStyle>> {
        self.export_markdown_styles_with_frames(&[])
    }

    /// Snapshot cascaded style flags for both the main document and any loaded
    /// `<iframe>` subdocument roots `(doc_node, base_url)`.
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
    /// True when the element is visually clipped to zero/1px area (the WCAG
    /// `.sr-only` / `.visually-hidden` pattern, `clip-path: inset(50%)`, or
    /// zero-dimension `height: 0; overflow: hidden` measure rows).
    pub visually_clipped: bool,
    /// True when an `inline-block` element has explicit width or non-zero
    /// horizontal margin, visually separating it from adjacent inline text.
    pub inline_block_has_box_spacing: bool,
    pub margin_inline_start: bool,
    pub margin_inline_end: bool,
    /// True when an in-flow `::before` / `::after` pseudo-element generates a
    /// visible box (width/margin/padding/border) or separator token, separating
    /// adjacent inline runs (e.g. dot/pipe separators `<span class="sep"></span>`).
    pub pseudo_before_separator: bool,
    pub pseudo_after_separator: bool,
    pub is_sup: bool,
    pub is_sub: bool,
    /// True when an active stylesheet rule explicitly reveals this element
    /// (`display` non-`none` or `visibility: visible`) via an ancestor or
    /// preceding-sibling `:hover` / `:focus-within` trigger.
    pub hover_revealed: bool,
}

#[cfg(feature = "screenshot")]
fn clip_path_collapses(clip_path: Option<&str>) -> bool {
    let Some(raw) = clip_path else {
        return false;
    };
    let s = raw.trim().to_ascii_lowercase();
    if let Some(inner) = s.strip_prefix("inset(").and_then(|r| r.strip_suffix(')')) {
        // `inset(50%)` or `inset(50% 50%)` collapses width and/or height to 0.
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
        // CSS Overflow 3 §2.2: `overflow: hidden`/`clip` clips at the padding
        // edge, so `height: 0; padding-bottom: 56.25%; overflow: hidden`
        // (responsive aspect-ratio boxes) or boxes with positive `min-width` /
        // `min-height` still have a non-empty padding box.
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
        // CSS Containment 2 §4: `content-visibility` does not apply to inline
        // flow boxes, `display: contents`, `display: none`, or table-outer/row
        // boxes (where size containment does not apply).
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
