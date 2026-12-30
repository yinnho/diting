//! Realm lifecycle: build, park, and resume the page's JS isolate.
//!
//! `init_js` is the navigation commit. `suspend_js` / `resume_js` park a
//! target switch. Session storage is snapshotted across both teardowns.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use diting_js::runtime::JsRuntime;
use diting_net::CallbackRegistry;

use super::Page;

const MAX_SUSPENDED_CONSOLE: usize = 1000;

/// Per-page strict execution policy (script/pump timeouts + strict heap cap)
/// stored out-of-band keyed by `Page::callbacks` (unique per `Page::new`) so
/// policies survive realm rebuilds across navigations and auto-reap on `Page` drop.
#[derive(Clone, Debug, Default)]
pub(super) struct PageExecutionPolicy {
    pub(super) script_timeout_ms: Option<u64>,
    pub(super) strict_script_timeout: bool,
    pub(super) strict_pump_watchdog_ms: Option<u64>,
    pub(super) strict_heap_cap_bytes: Option<usize>,
    pub(super) raf_frame_ms: Option<i32>,
    pub(super) last_script_timeout_error: Option<String>,
}

type PolicyMap = HashMap<usize, (Weak<CallbackRegistry>, PageExecutionPolicy)>;

static HAS_PAGE_EXECUTION_POLICIES: AtomicBool = AtomicBool::new(false);
static PAGE_EXECUTION_POLICIES: OnceLock<Mutex<PolicyMap>> = OnceLock::new();

fn policy_store() -> &'static Mutex<PolicyMap> {
    PAGE_EXECUTION_POLICIES.get_or_init(|| Mutex::new(HashMap::new()))
}

impl Page {
    #[inline]
    pub(super) fn execution_policy(&self) -> PageExecutionPolicy {
        if !HAS_PAGE_EXECUTION_POLICIES.load(Ordering::Acquire) {
            return PageExecutionPolicy::default();
        }
        let key = Arc::as_ptr(&self.callbacks) as usize;
        let weak_self = Arc::downgrade(&self.callbacks);
        let guard = policy_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&key)
            .filter(|(owner, _)| Weak::ptr_eq(owner, &weak_self) && owner.strong_count() > 0)
            .map(|(_, policy)| policy.clone())
            .unwrap_or_default()
    }

    pub(super) fn update_execution_policy(&self, f: impl FnOnce(&mut PageExecutionPolicy)) {
        let key = Arc::as_ptr(&self.callbacks) as usize;
        let weak_self = Arc::downgrade(&self.callbacks);
        let mut guard = policy_store()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, (owner, _)| owner.strong_count() > 0);
        let entry = guard
            .entry(key)
            .or_insert_with(|| (weak_self.clone(), PageExecutionPolicy::default()));
        if !Weak::ptr_eq(&entry.0, &weak_self) {
            *entry = (weak_self, PageExecutionPolicy::default());
        }
        f(&mut entry.1);
        HAS_PAGE_EXECUTION_POLICIES.store(!guard.is_empty(), Ordering::Release);
    }

    /// Effective synchronous script watchdog timeout (ms) for this page.
    pub(super) fn effective_script_timeout_ms(&self) -> u64 {
        self.execution_policy().script_timeout_ms.unwrap_or(5_000)
    }

    pub(super) fn record_script_timeout_error(&mut self, msg: String) {
        if let Some(js) = &self.js {
            js.push_console_entry("error", &msg);
        }
        self.update_execution_policy(|p| {
            if p.last_script_timeout_error.is_none() {
                p.last_script_timeout_error = Some(msg);
            }
        });
    }

    pub(super) fn has_script_timeout_error(&self) -> bool {
        self.execution_policy().last_script_timeout_error.is_some()
    }

    /// Drain the first strict script-timeout error observed during page load.
    pub fn take_script_timeout_error(&mut self) -> Option<String> {
        let js_flag = self
            .js
            .as_ref()
            .is_some_and(|js| js.take_script_timed_out());
        let mut recorded = None;
        if HAS_PAGE_EXECUTION_POLICIES.load(Ordering::Acquire) {
            self.update_execution_policy(|p| {
                recorded = p.last_script_timeout_error.take();
            });
        }
        recorded.or_else(|| {
            js_flag.then(|| {
                format!(
                    "JS_TIMEOUT: script exceeded {}ms limit",
                    self.effective_script_timeout_ms()
                )
            })
        })
    }

    /// Configure the per-script watchdog timeout (replayed onto future realms).
    pub fn set_script_timeout_ms(&mut self, ms: Option<u64>) {
        self.update_execution_policy(|p| p.script_timeout_ms = ms);
        if let Some(js) = &self.js {
            js.set_script_timeout_ms(ms.unwrap_or(5_000));
        }
    }

    /// Configure strict script-timeout mode (surface `JS_TIMEOUT` instead of
    /// swallowing watchdog fires during script execution; replayed onto future realms).
    pub fn set_strict_script_timeout(&mut self, strict: bool) {
        self.update_execution_policy(|p| p.strict_script_timeout = strict);
        if let Some(js) = &self.js {
            js.set_strict_script_timeout(strict);
        }
    }

    /// Configure a strict sub-500ms event-loop task watchdog (down to 10ms),
    /// replayed onto every future realm.
    pub fn set_strict_pump_task_watchdog_ms(&mut self, ms: Option<u64>) {
        self.update_execution_policy(|p| p.strict_pump_watchdog_ms = ms);
        if let (Some(js), Some(budget)) = (&self.js, ms) {
            js.set_pump_task_watchdog_ms_strict(budget);
        }
    }

    /// Configure a strict per-isolate V8 heap ceiling (bytes). When `Some`,
    /// `init_js` creates a dedicated standalone isolate capped to this budget.
    pub fn set_strict_heap_cap_bytes(&mut self, bytes: Option<usize>) {
        self.update_execution_policy(|p| p.strict_heap_cap_bytes = bytes);
    }

    /// Configure the page's `requestAnimationFrame` cadence (ms), replayed onto
    /// every future realm (default 8ms; pass `Some(16)` for 60 FPS UI surfaces).
    pub fn set_raf_frame_ms(&mut self, ms: Option<i32>) {
        self.update_execution_policy(|p| p.raf_frame_ms = ms);
        if let Some(js) = &self.js {
            js.set_raf_frame_ms(ms.unwrap_or(8));
        }
    }

    /// Drain sandbox denials (offline network blocks and `file://` jail escapes)
    /// recorded on this page's `HttpClient`.
    pub fn take_sandbox_violations(&self) -> Vec<String> {
        self.http_client.take_sandbox_violations()
    }

    /// Arm the offline UI sandbox on this page:
    /// - Offline mode (`http_client.set_offline(true)`) blocking all network egress
    /// - Per-client canonical `file://` jail pinned to `app_root` (without flipping global flags)
    /// - Dedicated standalone V8 isolate capped at `heap_cap_bytes`
    /// - Strict load script watchdog (`load_timeout_ms`) and interaction/timer watchdog (`interact_timeout_ms`).
    pub fn enable_offline_sandbox(
        &mut self,
        app_root: PathBuf,
        heap_cap_bytes: usize,
        load_timeout_ms: u64,
        interact_timeout_ms: u64,
    ) -> Result<PathBuf, String> {
        let canon = self
            .http_client
            .set_file_jail_root(app_root)
            .map_err(|e| e.to_string())?;
        self.http_client.set_offline(true);
        self.update_execution_policy(|p| {
            p.script_timeout_ms = Some(load_timeout_ms);
            p.strict_script_timeout = true;
            p.strict_pump_watchdog_ms = Some(interact_timeout_ms);
            p.strict_heap_cap_bytes = Some(heap_cap_bytes);
            p.last_script_timeout_error = None;
        });
        if let Some(js) = &self.js {
            js.set_script_timeout_ms(load_timeout_ms);
            js.set_strict_script_timeout(true);
            js.set_pump_task_watchdog_ms_strict(interact_timeout_ms);
        }
        Ok(canon)
    }

    pub(super) fn push_suspended_console(&mut self, calls: Vec<(String, String, String)>) {
        if calls.is_empty() {
            return;
        }
        self.suspended_console.extend(calls);
        if self.suspended_console.len() > MAX_SUSPENDED_CONSOLE {
            let excess = self.suspended_console.len() - MAX_SUSPENDED_CONSOLE;
            self.suspended_console.drain(..excess);
        }
    }
    /// Trim idle page/JS caches, optionally skipping V8's isolate-wide STW GC
    /// when a shared worker recently ran one for a sibling context.
    pub fn shrink_js_heap_with_gc(&mut self, run_gc: bool) {
        self.trim_network_memory_idle();
        if let Some(js) = self.js.as_mut() {
            js.shrink_heap_with_gc(run_gc);
        }
    }

    /// #70: put the realm's timers on a background budget — 0 foreground,
    /// 1 wake-ups aligned to 1s, 2 chained timers aligned to 1min (see
    /// `__diting_set_background` in timer_belt_d1n).
    pub fn set_timer_background(&mut self, level: u8) {
        self.timer_background_level = level;
        if let Some(js) = self.js.as_mut() {
            js.set_timer_background(level);
        }
    }

    /// Heap-guard terminations this realm has survived
    /// (hosted-incident 10-14) — see [`JsRuntime::heap_guard_strikes`].
    /// The session actor drops the realm once this crosses its strike
    /// limit. Zero when no runtime is mounted yet.
    pub fn heap_guard_strikes(&self) -> usize {
        self.js.as_ref().map_or(0, JsRuntime::heap_guard_strikes)
    }

    /// Cumulative V8 watchdog terminations observed in this realm.
    pub fn watchdog_fired_total(&self) -> u64 {
        self.js.as_ref().map_or(0, JsRuntime::watchdog_fired_total)
    }

    /// Pin the hardware persona seed (screen/dpr/GPU/canvas all draw from
    /// it). Must run before the first navigation — init_js bakes the seed
    /// into the JS runtime on every navigation, so a pre-goto pin holds for
    /// the page's whole life. The account layer uses this to give each
    /// named identity one stable device.
    pub fn set_fingerprint_seed(&mut self, seed: u64) {
        self.fp_seed = seed;
    }

    pub(super) fn init_js(&mut self) {
        // Any realm construction ends a blank-page deferral: the flag
        // exists only to skip building a realm nobody has touched.
        self.deferred_blank_realm = false;
        // Drop any existing runtime so the JS realm starts clean on
        // every navigation. The old code reused the V8 isolate and
        // only re-bound `globalThis.document`, leaving window.onload,
        // custom window properties and event handlers from the prior
        // page in place. That made it possible for a page to set
        // attacker-controlled state, trigger a navigation, and then
        // run code in the next document's context.
        self.snapshot_session_storage();
        // Same drain as suspend_js: console calls the outgoing document
        // logged since the last pump must survive the realm swap (Chrome
        // preserves per-tab console history across navigations).
        if let Some(js) = self.js.as_mut() {
            js.dispatch_page_unload();
            let calls = js.take_pending_console_calls();
            self.push_suspended_console(calls);
        }
        if let Some(prev_js) = self.js.take() {
            self.sw_registrations = prev_js.sw_registrations();
        }
        // The realm swap IS the navigation's commit point: from here on,
        // the live document is the new one (init_js runs once the response
        // arrived and parsed — #101's phase evidence).
        if self.realm_epoch == 0 || self.navigation_epoch != self.realm_epoch {
            self.committed_scrollbars_hidden =
                self.default_scrollbars_hidden || self.emulated_scrollbars_hidden;
        }
        self.realm_epoch = self.navigation_epoch;
        self.nav_progress.note_committed();

        // Thread the BrowserContext's proxy through to the ES-module loader
        // and op_fetch_url so dynamic imports and JS fetch() honour the
        // configured upstream proxy (#139). When proxy_url is None this is
        // equivalent to with_base_url() (direct connection).
        let policy = self.execution_policy();
        if policy.last_script_timeout_error.is_some() {
            self.update_execution_policy(|p| p.last_script_timeout_error = None);
        }
        let t_construct = std::time::Instant::now();
        let effective_proxy = self
            .proxy_url
            .clone()
            .or_else(|| self.context.proxy_url.clone());
        let mut rt = if let Some(cap) = policy.strict_heap_cap_bytes {
            JsRuntime::with_base_url_proxy_origin_and_strict_heap_cap(
                &self.url_string(),
                effective_proxy,
                self.context.origin_ctx.clone(),
                cap,
            )
        } else {
            JsRuntime::with_base_url_proxy_and_origin_ctx(
                &self.url_string(),
                effective_proxy,
                self.context.origin_ctx.clone(),
            )
        };
        let construct_us = t_construct.elapsed().as_micros();
        let t_replay = std::time::Instant::now();
        // Commit the in-flight document onto this realm. Navigation staged
        // title/referrer/encoding on `pending_document` so the outgoing
        // realm kept its own document; resume (no pending) reattaches the live
        // one. URL and the history seed are page-owned and stamped here,
        // after the constructor — `__diting_init` runs inside it, and the
        // old setters ran after that return too.
        let doc = self
            .pending_document
            .take()
            .unwrap_or_else(|| self.document.clone());
        doc.set_url(&self.url_string());
        // Seed the JS history stack from the REAL session history
        // (obscura#1105): a fresh runtime would report history.length === 1
        // and swallow back(). push_history has not run yet — the cursor
        // still names the outgoing document. The landing entry either
        // appends after it (dedupe miss → doc index = cursor+1) or reuses
        // the cursor's own entry (dedupe hit: re-navigation to the same
        // URL, or a history jump whose cursor was pre-moved by the pump).
        {
            let landing = self.url_string();
            // Keep initial `about:blank` in `self.history` for CDP
            // `Page.getNavigationHistory` (matches Chrome), while hiding that
            // leading placeholder from JS `window.history` per WHATWG HTML §7.4.2.2.
            let blank_offset = usize::from(
                self.history.first().map(String::as_str) == Some("about:blank")
                    && landing != "about:blank",
            );
            let js_slice = &self.history[blank_offset..];
            let js_idx = self.history_index.saturating_sub(blank_offset);
            let dedupe_hit = js_slice.get(js_idx).is_some_and(|u| *u == landing);
            let (pos, total) = if js_slice.is_empty() {
                (0, 1)
            } else if dedupe_hit {
                (js_idx, js_slice.len())
            } else {
                (js_idx + 1, js_idx + 2)
            };
            doc.set_history(pos as i32, total as i32);
            doc.set_history_urls(js_slice.to_vec());
            if let Some(act) = self.pending_nav_activation.take() {
                doc.set_nav_activation(Some(act));
            }
        }
        self.document = doc.clone();
        rt.attach_document(doc);
        rt.adopt_layout_policy(self.layout_policy);
        if self.disable_css {
            rt.set_disable_css(true);
        }
        rt.set_scrollbars_hidden(self.committed_scrollbars_hidden);
        if let Some(ms) = policy.strict_pump_watchdog_ms {
            rt.set_pump_task_watchdog_ms_strict(ms);
        } else if let Some(ms) = self.pump_task_watchdog_ms {
            rt.set_pump_task_watchdog_ms(ms);
        }
        if let Some(ms) = policy.script_timeout_ms {
            rt.set_script_timeout_ms(ms);
        }
        if policy.strict_script_timeout {
            rt.set_strict_script_timeout(true);
        }
        if let Some(ms) = policy.raf_frame_ms {
            rt.set_raf_frame_ms(ms);
        }
        // Re-pin this page's hardware persona before anything else reads it
        // (the fresh realm just drew a throwaway identity at construction).
        rt.set_fingerprint_seed(self.fp_seed);

        // JS-layer UA must match the HTTP-layer UA we advertise (set via
        // DITING_UA / context.user_agent). Hardcoding the stealth
        // client's Linux UA here left navigator.userAgent as Linux while HTTP
        // headers said macOS — anti-bot checks that read navigator (Baidu
        // Wenku's 安全验证) caught the mismatch. Prefer the context UA; fall
        // back to the stealth client's UA only if none is set.
        let ua_to_set = if let Ok(ua) = self.http_client.user_agent.try_read() {
            ua.clone()
        } else {
            {
                if self.context.stealth {
                    diting_net::STEALTH_USER_AGENT.to_string()
                } else {
                    String::new()
                }
            }
        };
        if !ua_to_set.is_empty() {
            rt.set_user_agent(&ua_to_set);
        }
        // Bind language strictly per-realm (`diting#g:lang`): never call
        // `rt.set_language`, which mutates the process-global ICU default via
        // `v8::icu::set_default_locale` (racy across concurrent pages/isolates
        // and panics on embedded NUL). Per-realm `Intl` default locale resolution
        // reads `diting#g:locale` (replayed below via `apply_locale_override`)
        // and otherwise derives from `diting#g:lang`.
        rt.set_navigator_language(&self.navigator_language());

        rt.set_cookie_jar(self.context.cookie_jar.clone());
        rt.set_http_client(self.http_client.clone());

        if let Some(tx) = &self.intercept_tx {
            rt.set_intercept_tx(tx.clone());
            // tx presence == armed: `set_fetch_intercept(None)` clears both,
            // so a realm rebuilt after navigation (init_js runs on every
            // document) resumes intercepting instead of silently passing
            // fetches straight through while the bridge still waits.
            rt.set_intercept_enabled(true);
        }
        if let Some(tx) = &self.dialog_tx {
            rt.set_dialog_intercept(Some(tx.clone()));
        }
        if let Some(part) = &self.storage_partition {
            rt.set_storage_partition(Some(part.clone()));
        }
        if !self.blocked_urls.is_empty() {
            // setBlockedURLs must survive navigation like the intercept arm
            // does — the static loaders read the Page field directly, the
            // JS path (fetch()/XHR) needs it replayed into the fresh realm.
            rt.set_blocked_urls(self.blocked_urls.clone());
        }
        if self.bypass_service_worker {
            rt.set_bypass_service_worker(true);
        }
        if self.fetch_parser_media {
            rt.set_cdp_network_enabled(true);
        }
        if !self.sw_registrations.is_empty() {
            rt.set_sw_registrations(self.sw_registrations.clone());
        }

        // Script-initiated fetch()/XHR fire the page's passive observers too
        // (upstream #408).
        rt.set_callbacks(self.callbacks.clone());

        if let Some(dom) = self.dom.take() {
            rt.set_dom(dom);
        }

        self.js = Some(rt);
        // Publish the freshly constructed isolate handle BEFORE any page
        // storage/override replay or inline `<script>` executes so an external
        // close/terminate signal during initial or cross-document navigation
        // interrupts the new isolate immediately rather than targeting a
        // destroyed predecessor (P1-9).
        if let Some(hook) = self.on_isolate_ready.clone()
            && let Some(js) = self.js.as_mut()
        {
            hook(js);
        }
        // Fresh document ⇒ fresh JS accounting: a busy-freeze from the
        // previous realm must not follow the operator into the new page
        // (#66 — Navigate/SetContent is the documented unfreeze path).
        self.busy_frozen = false;
        self.busy_probe_pending = false;
        self.busy_mark = None;
        self.timer_background_level = 0;
        self.restore_session_storage();
        self.apply_pending_initial_storage();
        self.apply_viewport_override();
        self.apply_emulated_media();
        self.apply_touch_override();
        self.apply_timezone_override();
        self.apply_geolocation_override();
        self.apply_locale_override();
        self.apply_platform_override();
        if diting_env::env_knobs::realm_timing() {
            tracing::info!(
                "init_js timing [{}]: construct {}us replay {}us",
                self.url_string(),
                construct_us,
                t_replay.elapsed().as_micros(),
            );
        }
    }

    /// The language the page reads in `navigator.language(s)`: the
    /// international variant on the routes that speak it — through the
    /// proxy tunnel, or from a variant-table domain that negotiates a zh
    /// shell to zh-CN requests (geo-variant class, LexBench challenge
    /// 2026-11-21: client-side locale pickers read it, and the HTTP legs
    /// already made this same choice) — and the client's language on every
    /// other. A pinned language (`DITING_ACCEPT_LANGUAGE`,
    /// `set_accept_language`) wins on all of them. A realm rebuild pins it;
    /// [`super::Page::set_user_agent_override`] reads it when a language
    /// override is taken off a live realm.
    pub(super) fn navigator_language(&self) -> String {
        let via_proxy = self.proxy_url.is_some()
            || self.context.proxy_url.is_some()
            || (diting_env::env_knobs::proxy_from_env().is_some()
                && diting_env::env_knobs::should_auto_proxy(&self.url_string()));
        if diting_net::client::wants_international_language(&self.url_string(), via_proxy)
            && !self
                .http_client
                .lang_pinned
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return diting_net::client::INTERNATIONAL_LANGUAGE.to_string();
        }
        match self.http_client.accept_language.try_read() {
            Ok(lang) => lang.clone(),
            Err(_) => diting_env::locale::default_accept_language(),
        }
    }

    /// Capture the live realm's `sessionStorage` into the origin-partitioned
    /// `self.session_storage` map before the realm is dropped (navigation
    /// teardown or target switch). Runs natively without compiling JS.
    pub(super) fn snapshot_session_storage(&mut self) {
        const MAX_SESSION_STORAGE_ORIGINS: usize = 64;
        let Some(js) = self.js.as_mut() else {
            return;
        };
        if let Some((origin, store)) = js.snapshot_session_storage() {
            if store.is_empty() {
                self.session_storage.remove(&origin);
            } else {
                if !self.session_storage.contains_key(&origin)
                    && self.session_storage.len() >= MAX_SESSION_STORAGE_ORIGINS
                    && let Some(evict) = self.session_storage.keys().next().cloned()
                {
                    self.session_storage.remove(&evict);
                }
                self.session_storage.insert(origin, store);
            }
        }
    }

    /// Re-seed `sessionStorage` into the freshly rebuilt realm from the
    /// matching origin partition without discarding other origins' entries
    /// (preserving cross-origin SSO roundtrip state in the same tab).
    fn restore_session_storage(&mut self) {
        if self.session_storage.is_empty() {
            return;
        }
        let Some(js) = self.js.as_mut() else {
            return;
        };
        let Some(cur_origin) = js.location_origin() else {
            return;
        };
        if let Some(entries) = self.session_storage.get(&cur_origin)
            && !entries.is_empty()
        {
            js.restore_session_storage(&cur_origin, entries);
        }
    }

    /// Stage initial Web Storage (`localStorage` + `sessionStorage`) to be
    /// injected inside [`Self::init_js`] BEFORE page scripts execute. If the
    /// seed carries an explicit `origin`, it remains pending across `about:blank`
    /// or non-matching redirects until a document of that origin commits (#141).
    pub fn set_pending_initial_storage(
        &mut self,
        origin: Option<String>,
        local_storage: std::collections::HashMap<String, String>,
        session_storage: std::collections::HashMap<String, String>,
    ) {
        if local_storage.is_empty() && session_storage.is_empty() {
            self.pending_initial_storage = None;
            return;
        }
        self.pending_initial_storage = Some(super::PendingInitialStorage {
            origin,
            local_storage,
            session_storage,
        });
    }

    /// Apply any staged initial Web Storage into the freshly initialized realm
    /// before `<script>` tags execute. Consumed once applied.
    fn apply_pending_initial_storage(&mut self) {
        let Some(seed) = self.pending_initial_storage.as_ref() else {
            return;
        };
        let Some(js) = self.js.as_mut() else {
            return;
        };
        if js.restore_web_storage(
            seed.origin.as_deref(),
            &seed.local_storage,
            &seed.session_storage,
        ) {
            self.pending_initial_storage = None;
        }
    }

    /// Capture live `localStorage` and `sessionStorage` natively without
    /// compiling JS. Returns empty maps if no JS realm is active.
    pub fn snapshot_web_storage(
        &mut self,
    ) -> (
        std::collections::HashMap<String, String>,
        std::collections::HashMap<String, String>,
    ) {
        let Some(js) = self.js.as_mut() else {
            return (
                std::collections::HashMap::new(),
                std::collections::HashMap::new(),
            );
        };
        js.snapshot_web_storage()
    }

    pub fn suspend_js(&mut self) {
        self.snapshot_session_storage();
        let pending_calls = if let Some(js) = &self.js {
            self.sw_registrations = js.sw_registrations();
            if let Some(dom) = js.take_dom() {
                self.dom = Some(dom);
            }
            // Drain before the realm drops: console calls logged since the
            // last pump must survive suspension like the DOM does.
            js.take_pending_console_calls()
        } else {
            Vec::new()
        };
        self.push_suspended_console(pending_calls);
        self.js = None;
    }

    pub fn resume_js(&mut self) {
        if self.js.is_some() {
            return;
        }
        self.init_js();
    }

    /// Build the deferred about:blank realm on first JS touch. The wiring
    /// is exactly what an eager blank navigation does — init_js plus the
    /// preload group (puppeteer's `exposeFunction` on a fresh `newPage()`
    /// must exist before the caller's first evaluate) — just deferred
    /// until something actually needs it. No-op unless the live document
    /// is a deferred blank; suspended realms deliberately stay parked
    /// (their owner resumes them).
    pub fn materialize_deferred_realm(&mut self) {
        if !self.deferred_blank_realm {
            return;
        }
        self.init_js();
        if let Some(js) = &mut self.js {
            let now_epoch_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            js.set_navigation_timing(diting_js::NavigationNetworkTiming {
                nav_start_epoch_ms: now_epoch_ms,
                fetch_elapsed_ms: 0.0,
                is_http: false,
                is_https: false,
                response_status: 0,
                nav_type: "navigate",
                ..Default::default()
            });
            js.set_ready_state("loading");
            js.set_ready_state("interactive");
            js.dispatch_lifecycle_event(
                diting_js::LifecycleTarget::Document,
                "DOMContentLoaded",
                true,
                false,
            );
            js.set_ready_state("complete");
            js.dispatch_lifecycle_event(diting_js::LifecycleTarget::Window, "load", false, false);
        }
        let priv_preload_sources = self.privileged_preload_scripts.clone();
        let preload_sources = self.preload_scripts.clone();
        if let Some(js) = &mut self.js {
            for source in &priv_preload_sources {
                if let Err(e) = js.execute_privileged_script_guarded("<preload>", source.as_str()) {
                    tracing::debug!("Privileged preload script error on about:blank: {}", e);
                }
            }
            for source in &preload_sources {
                if let Err(e) = js.execute_script_guarded("<preload>", source.as_str()) {
                    tracing::debug!("Preload script error on about:blank: {}", e);
                }
            }
        }
    }

    /// The live document is a healthy blank page whose realm simply has
    /// not been needed yet — eval-side entry points use this to decide
    /// between materializing (deferred) and reporting the #80 no-runtime
    /// error (failed navigation).
    pub fn has_deferred_blank_realm(&self) -> bool {
        self.deferred_blank_realm
    }

    pub fn has_js(&self) -> bool {
        self.js.is_some()
    }

    /// Drain queued console calls (level, message, page URL at log time)
    /// for CDP `Runtime.consoleAPICalled` and the session console ring.
    /// Returns the suspension buffer first, then the live realm's pending
    /// calls, so ordering across a suspend/resume round-trip is preserved.
    pub fn take_pending_console_calls(&mut self) -> Vec<(String, String, String)> {
        let mut calls = std::mem::take(&mut self.suspended_console);
        if let Some(js) = &self.js {
            calls.extend(js.take_pending_console_calls());
        }
        calls
    }

    /// Set the session-side dialog policy for window.confirm/prompt (see
    /// `JsState::dialog_accept`); None keeps the stored prompt text.
    pub fn set_dialog_policy(&self, accept: bool, prompt_text: Option<String>) {
        if let Some(js) = &self.js {
            js.set_dialog_policy(accept, prompt_text);
        }
    }

    /// Current dialog policy: (accept, prompt_text).
    pub fn dialog_policy(&self) -> (bool, Option<String>) {
        match &self.js {
            Some(js) => js.dialog_policy(),
            None => (false, None),
        }
    }

    /// Arm or disarm interactive CDP dialog interception; survives navigations.
    pub fn set_dialog_intercept(
        &mut self,
        tx: Option<tokio::sync::mpsc::Sender<diting_js::ops::DialogPause>>,
    ) {
        self.dialog_tx = tx.clone();
        if let Some(js) = &self.js {
            js.set_dialog_intercept(tx);
        }
    }

    /// Scope `localStorage` to a named partition; survives navigations.
    pub fn set_storage_partition(&mut self, partition: Option<String>) {
        self.storage_partition = partition.clone();
        if let Some(js) = &self.js {
            js.set_storage_partition(partition);
        }
    }

    /// Attach the native V8 Inspector to this page's live JS realm.
    #[allow(clippy::type_complexity)]
    pub fn attach_inspector(
        &mut self,
        sink: diting_js::NotificationSink,
    ) -> Result<
        (
            std::sync::mpsc::Sender<diting_js::InspectorCommand>,
            std::sync::Arc<std::sync::atomic::AtomicBool>,
        ),
        String,
    > {
        self.materialize_deferred_realm();
        if self.js.is_none() {
            self.init_js();
        }
        let js = self
            .js
            .as_mut()
            .ok_or_else(|| "JS runtime unavailable".to_string())?;
        Ok(js.attach_inspector(sink))
    }

    /// Dispatch a CDP JSON protocol message into the page's V8 Inspector.
    pub fn inspector_dispatch(&mut self, call_id: i32, message: &str) -> Result<String, String> {
        self.materialize_deferred_realm();
        if self.js.is_none() {
            self.init_js();
        }
        let js = self
            .js
            .as_mut()
            .ok_or_else(|| "JS runtime unavailable".to_string())?;
        js.inspector_dispatch(call_id, message)
    }
}

/// Assemble a [`diting_js::NavigationNetworkTiming`] from a committed document
/// response and its task-local [`diting_net::progress::NavWireCapture`].
pub(super) fn build_nav_network_timing(
    nav_start_epoch_ms: f64,
    t_fetch: std::time::Instant,
    fetch_elapsed_ms: f64,
    method: &str,
    response: &diting_net::Response,
    cap: &diting_net::progress::NavWireCapture,
    content_type: Option<&str>,
) -> diting_js::NavigationNetworkTiming {
    let wm = cap.wire_meta.as_ref();
    let elapsed_of = |at: Option<std::time::Instant>| -> Option<f64> {
        at.map(|inst| inst.saturating_duration_since(t_fetch).as_secs_f64() * 1000.0)
    };
    let decoded_len = response.body.len() as u64;
    let encoded_len = wm
        .and_then(|m| m.encoded_body_size)
        .map(|n| n as u64)
        .or_else(|| {
            response
                .header("content-length")
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
        .unwrap_or(decoded_len);
    let is_http = matches!(response.url.scheme(), "http" | "https");
    let nav_type = match method {
        "GET_RELOAD" => "reload",
        "GET_TRAVERSE" => "back_forward",
        _ => "navigate",
    };
    let content_encoding = wm
        .map(|m| m.content_encoding.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            response
                .header("content-encoding")
                .map(|v| v.trim().to_ascii_lowercase())
        })
        .unwrap_or_default();
    diting_js::NavigationNetworkTiming {
        nav_start_epoch_ms,
        fetch_elapsed_ms,
        is_http,
        is_https: response.url.scheme() == "https",
        from_cache: response.from_cache,
        redirect_count: response.redirect_hops.len() as u32,
        encoded_body_size: encoded_len,
        decoded_body_size: decoded_len,
        response_start_elapsed_ms: elapsed_of(wm.and_then(|m| m.final_response_headers_at)),
        redirect_end_elapsed_ms: elapsed_of(cap.redirect_end_at),
        first_interim_elapsed_ms: elapsed_of(wm.and_then(|m| m.first_interim_response_at)),
        response_status: response.status,
        nav_type,
        next_hop_protocol: wm.map(|m| m.next_hop_protocol.clone()).unwrap_or_default(),
        content_type: content_type.unwrap_or_default().to_string(),
        content_encoding,
    }
}

#[cfg(test)]
mod sandbox_policy_tests {
    use super::*;
    use crate::context::BrowserContext;

    #[tokio::test(flavor = "current_thread")]
    async fn enable_offline_sandbox_loads_in_root_app_and_aborts_spinning_script() {
        let base =
            std::env::temp_dir().join(format!("diting_page_sandbox_test_{}", uuid::Uuid::new_v4()));
        let app_root = base.join("app");
        let cards_dir = app_root.join("cards");
        std::fs::create_dir_all(&cards_dir).unwrap();
        let good_html = app_root.join("good.html");
        let spin_html = app_root.join("spin.html");
        std::fs::write(cards_dir.join("weather.html"), "<div>sunny 24C</div>").unwrap();
        std::fs::write(base.join("secret.txt"), "top-secret").unwrap();
        std::fs::write(
            &good_html,
            "<!doctype html><html><body><div id='x'>hi</div><script>window.__ok = 7;</script></body></html>",
        )
        .unwrap();
        std::fs::write(
            &spin_html,
            "<!doctype html><html><body><script>while(true){}</script><script>window.__after = 1;</script></body></html>",
        )
        .unwrap();

        let ctx = Arc::new(BrowserContext::with_storage_and_network(
            "ctx-sandbox".to_string(),
            None,
            false,
            None,
            None,
            false,
            None,
        ));
        let mut page = Page::new("p-sandbox".to_string(), ctx);
        let canon = page
            .enable_offline_sandbox(app_root.clone(), 48 * 1024 * 1024, 200, 50)
            .expect("sandbox should enable");
        assert!(canon.is_dir());

        // 1. Clean in-root file:// app loads with standalone 48 MiB capped isolate.
        let good_url = url::Url::from_file_path(&good_html).unwrap().to_string();
        page.navigate(&good_url)
            .await
            .expect("in-root file:// page should load in offline sandbox");
        assert_eq!(page.evaluate("window.__ok").as_f64(), Some(7.0));
        assert!(page.take_script_timeout_error().is_none());
        let js = page.js.as_ref().expect("js runtime active");
        assert!(!js.is_shared_isolate());
        assert_eq!(js.strict_heap_cap_bytes(), Some(48 * 1024 * 1024));
        assert_eq!(js.script_timeout_ms(), 200);
        assert_eq!(js.pump_task_watchdog_ms(), 50);

        // 1b. Componentized relative fetch inside app_root succeeds, while path-jail
        // escape (`../secret.txt`) and network egress (`https://...`) are blocked and recorded.
        let card_out = page
            .evaluate_remote_outcome_strict(
                "fetch('./cards/weather.html').then(r => r.text())",
                true,
                true,
                1000,
                None,
            )
            .await;
        assert!(
            card_out.exception.is_none(),
            "in-root fetch threw: {:?}",
            card_out.exception
        );
        assert_eq!(
            card_out.info.value,
            Some(serde_json::json!("<div>sunny 24C</div>"))
        );

        let escape_out = page
            .evaluate_remote_outcome_strict(
                "fetch('../secret.txt').then(() => 'escaped', e => 'blocked:' + e.message)",
                true,
                true,
                1000,
                None,
            )
            .await;
        assert!(
            escape_out
                .info
                .value
                .as_ref()
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.starts_with("blocked:")),
            "path escape must be blocked, got {:?}",
            escape_out.info.value
        );

        let net_out = page
            .evaluate_remote_outcome_strict(
                "fetch('https://example.com/').then(() => 'egress', e => 'blocked:' + e.message)",
                true,
                true,
                1000,
                None,
            )
            .await;
        assert!(
            net_out
                .info
                .value
                .as_ref()
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.starts_with("blocked:")),
            "network egress must be blocked, got {:?}",
            net_out.info.value
        );
        let violations = page.take_sandbox_violations();
        assert!(
            violations.len() >= 2,
            "expected >= 2 sandbox violations (jail + offline), got {violations:?}"
        );

        // 2. Spinning inline script is cut at ~200ms, aborts remaining scripts, and surfaces JS_TIMEOUT.
        let spin_url = url::Url::from_file_path(&spin_html).unwrap().to_string();
        let t0 = std::time::Instant::now();
        page.navigate(&spin_url)
            .await
            .expect("navigation completes after strict script abort");
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(2000),
            "spinning script must abort well below 5s default, took {:?}",
            t0.elapsed()
        );
        let err = page
            .take_script_timeout_error()
            .expect("spinning script must record JS_TIMEOUT");
        assert!(err.contains("JS_TIMEOUT"), "got: {err}");
        assert_eq!(
            page.evaluate("typeof window.__after"),
            serde_json::json!("undefined"),
            "subsequent scripts must be aborted after strict script timeout"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
