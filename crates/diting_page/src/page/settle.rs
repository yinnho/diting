//! Event-loop settle and DOM/content stability waits for [`Page`].
//!
//! Split out of `navigate.rs` so navigation/document-commit stays separated
//! from post-load settling, and `settle_content_stable` / `wait_dom_stable`
//! share one unified stability loop instead of duplicating busy/quiet logic.

use super::Page;

#[derive(Clone, Copy)]
enum StabilityMode {
    /// Compare `document.body.innerText.length` (`wait_until: "done"`).
    TextLen,
    /// Compare the mutation counter `dom_epoch()` (`wait_until: "domstable"`).
    DomEpoch,
}

impl StabilityMode {
    const fn max_tail_ms(self) -> u64 {
        match self {
            Self::TextLen => 9_000,
            Self::DomEpoch => 25_000,
        }
    }

    const fn base_window_ms(self) -> u64 {
        match self {
            Self::TextLen => 600,
            Self::DomEpoch => 350,
        }
    }

    const fn runtime_window_ms(self) -> u64 {
        match self {
            Self::TextLen => 600,
            Self::DomEpoch => 1_200,
        }
    }

    const fn poll_slice_ms(self) -> u64 {
        match self {
            Self::TextLen => 600,
            Self::DomEpoch => 120,
        }
    }

    const fn active_fetch_max_age_ms(self) -> u64 {
        match self {
            Self::TextLen => 4_000,
            Self::DomEpoch => 8_000,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::TextLen => "settle tail",
            Self::DomEpoch => "wait_dom_stable",
        }
    }
}

impl Page {
    /// Pump the event loop until pending work settles: dynamic external
    /// script fetches land and execute, inflight XHR/fetch resolve, and
    /// timers tick. A page with nothing pending leaves on the fast idle path
    /// (350ms ceiling, or `dynamic_cap_ms` when tighter).
    /// `DITING_DYNAMIC_SCRIPT_SETTLE_MS` (default 1.2s) caps dynamic script,
    /// stylesheet, or `import()` fetches so slow third-party telemetry chunks
    /// do not burn extra seconds after `DOMContentLoaded`.
    pub(super) async fn settle_pending_work_until(
        &mut self,
        ceiling: Option<tokio::time::Instant>,
        dynamic_cap_ms: Option<u64>,
        wait_dynamic_imports: bool,
    ) {
        let Some(js) = self.js.as_mut() else { return };
        let env_dynamic_ms = std::env::var("DITING_DYNAMIC_SCRIPT_SETTLE_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok());
        let dynamic_settle_ms = match dynamic_cap_ms {
            Some(cap) => env_dynamic_ms.unwrap_or(1_200).max(100).min(cap.max(50)),
            // Pre-`load` settle (no explicit cap) gives dynamic scripts /
            // trickling subresources up to 3s before firing `window.onload`,
            // while post-load or `domcontentloaded` capped waits stay at 1.2s.
            None => env_dynamic_ms.unwrap_or(3_000).max(100),
        };
        let started = tokio::time::Instant::now();
        if ceiling.is_some_and(|c| started >= c) {
            return;
        }
        let base_ms = dynamic_settle_ms.min(350);
        let import_settle_ms = if wait_dynamic_imports {
            dynamic_settle_ms.max(5_000)
        } else {
            0
        };
        let mut deadline = started + tokio::time::Duration::from_millis(base_ms);
        let mut dynamic_deadline = started + tokio::time::Duration::from_millis(dynamic_settle_ms);
        let mut import_deadline = started + tokio::time::Duration::from_millis(import_settle_ms);
        if let Some(c) = ceiling {
            deadline = deadline.min(c);
            dynamic_deadline = dynamic_deadline.min(c);
            import_deadline = import_deadline.min(c);
        }
        let mut idle_count = 0u32;
        let mut idle_sleep_ms = 1u64;
        let mut import_stall_since: Option<tokio::time::Instant> = None;
        let mut saw_pending_import = false;
        loop {
            if js.has_pending_cdp_binding() {
                break;
            }
            let now = tokio::time::Instant::now();
            if ceiling.is_some_and(|c| now >= c) {
                break;
            }
            let import_pending = js.has_pending_dynamic_imports();
            if import_pending {
                saw_pending_import = true;
            } else if saw_pending_import {
                // Dynamic import graph finished: promote completed preloads and
                // drop any unconsumed speculative `modulepreload` streams so
                // unused trickling hints cannot keep `active_requests() > 0`.
                js.clear_pending_module_preloads();
                saw_pending_import = false;
            }
            let pending_subwork = js.has_pending_dynamic_scripts()
                || js.has_active_workers()
                || js.has_pending_iframe_loads()
                || js.has_pending_parser_subresources();
            // Dynamic scripts/stylesheets/iframes are bounded by `dynamic_deadline`
            // so slow third-party chunks never burn extra seconds; a live ES
            // `import()` graph gets up to `import_deadline` ONLY when
            // `wait_dynamic_imports` is enabled (HTML §8.1.6.5: dynamic `import()`
            // must NOT delay `window.onload`).
            let subwork_keep_waiting = pending_subwork && now < dynamic_deadline;
            let import_keep_waiting =
                wait_dynamic_imports && import_pending && now < import_deadline;
            if now >= deadline && !subwork_keep_waiting && !import_keep_waiting {
                break;
            }
            let slice_ms = if !wait_dynamic_imports && !pending_subwork {
                1
            } else {
                ceiling
                    .map(|c| c.saturating_duration_since(now).as_millis().min(10) as u64)
                    .unwrap_or(10)
            };
            if slice_ms == 0 {
                break;
            }
            let idle = js.run_event_loop_until_idle(slice_ms).await;
            if wait_dynamic_imports
                && import_pending
                && idle
                && self.http_client.active_requests() == 0
            {
                let since = *import_stall_since.get_or_insert(now);
                if now.duration_since(since)
                    >= tokio::time::Duration::from_millis(dynamic_settle_ms)
                {
                    break;
                }
            } else {
                import_stall_since = None;
            }
            if !wait_dynamic_imports {
                // HTML §13.2.7: `window.onload` waits only for parser subresources,
                // dynamic scripts, workers, and iframes — never for arbitrary
                // `fetch()` polling loops or future `setTimeout` timers (which
                // post-load settle drains after `load` fires).
                let subwork_done = !js.has_active_workers()
                    && !js.has_pending_dynamic_scripts()
                    && !js.has_pending_iframe_loads()
                    && !js.has_pending_parser_subresources();
                if subwork_done {
                    break;
                }
                if idle {
                    tokio::time::sleep(tokio::time::Duration::from_millis(idle_sleep_ms)).await;
                    idle_sleep_ms = (idle_sleep_ms * 2).min(16);
                } else {
                    idle_sleep_ms = 1;
                }
                continue;
            }
            if idle {
                let subwork_done = !(wait_dynamic_imports && import_pending)
                    && !js.has_active_workers()
                    && !js.has_pending_dynamic_scripts()
                    && !js.has_pending_iframe_loads()
                    && !js.has_pending_parser_subresources();
                // HTML §13.2.7: arbitrary `fetch()`/`XHR` requests must not delay
                // `window.onload`; when `!wait_dynamic_imports` (pre-load settle),
                // wait only for parser subresources / dynamic scripts / workers /
                // iframes (`subwork_done`). Post-load settle (`wait_dynamic_imports
                // == true`) still drains active `fetch()` requests.
                let net_clear = !wait_dynamic_imports || self.http_client.active_requests() == 0;
                if net_clear && subwork_done {
                    idle_count += 1;
                    if idle_count >= 2 {
                        break;
                    }
                    tokio::task::yield_now().await;
                } else {
                    idle_count = 0;
                    tokio::time::sleep(tokio::time::Duration::from_millis(idle_sleep_ms)).await;
                    idle_sleep_ms = (idle_sleep_ms * 2).min(16);
                }
            } else {
                idle_count = 0;
                idle_sleep_ms = 1;
                let subwork_done = !(wait_dynamic_imports && import_pending)
                    && !js.has_active_workers()
                    && !js.has_pending_dynamic_scripts()
                    && !js.has_pending_iframe_loads()
                    && !js.has_pending_parser_subresources();
                // HTML §13.2.7: arbitrary `fetch()`/`XHR` requests must not delay
                // `window.onload`; when `!wait_dynamic_imports` (pre-load settle),
                // wait only for parser subresources / dynamic scripts / workers /
                // iframes (`subwork_done`). Post-load settle (`wait_dynamic_imports
                // == true`) still drains active `fetch()` requests.
                let net_clear = !wait_dynamic_imports || self.http_client.active_requests() == 0;
                if net_clear && subwork_done {
                    let left = deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .as_millis() as u64;
                    if js.settle_quiet(left) {
                        break;
                    }
                }
            }
        }
    }

    /// Drive the JS event loop for up to `max_ms`, returning early if the
    /// loop goes idle.
    pub async fn settle(&mut self, max_ms: u64) {
        if max_ms == 0 {
            return;
        }
        if let Some(js) = &mut self.js {
            let _ = js.run_event_loop_bounded(max_ms).await;
        }
    }

    /// Drive the JS event loop until it goes idle, capped at `max_ms`.
    /// Returns `true` if the page quiesced within the budget.
    pub async fn settle_until_idle(&mut self, max_ms: u64) -> bool {
        if max_ms == 0 {
            return true;
        }
        if let Some(js) = &mut self.js {
            let fired_before = js.watchdog_fired_total();
            let idle = js.run_event_loop_until_idle(max_ms).await;
            if js.watchdog_fired_total() > fired_before {
                self.storm_backoff_ms = (self.storm_backoff_ms.max(200) * 2).min(5000);
                self.storm_hot_until = Some(
                    tokio::time::Instant::now()
                        + tokio::time::Duration::from_millis(self.storm_backoff_ms),
                );
            } else if idle {
                self.storm_backoff_ms = 0;
                self.storm_hot_until = None;
            }
            return idle;
        }
        true
    }

    /// Post-interaction settle (`click_by_index` / form submit): pumps short
    /// slices until in-flight network requests, dynamic script/module/iframe
    /// loads, macrotasks, and near-term (`<= 250ms`) timers drain, without
    /// stalling on internal 1.5s macrotask patrols or the 5s fetch-probe
    /// `setInterval` heartbeat (`__diting_settle_quiet`).
    pub async fn settle_after_action(&mut self, max_ms: u64) {
        if max_ms == 0 {
            return;
        }
        let now0 = tokio::time::Instant::now();
        let deadline = now0
            .checked_add(tokio::time::Duration::from_millis(max_ms.min(86_400_000)))
            .unwrap_or(now0);
        let mut first_pass = true;
        loop {
            if self.has_pending_navigation() {
                let _ = self.process_pending_navigation().await;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let rem_ms = deadline.saturating_duration_since(now).as_millis() as u64;
            if rem_ms == 0 {
                break;
            }
            let slice_ms = (if first_pass { 4 } else { 15 }).min(rem_ms);
            first_pass = false;
            let idle = self.settle_until_idle(slice_ms).await;
            if self.has_pending_navigation() {
                let _ = self.process_pending_navigation().await;
                continue;
            }
            let active_net =
                self.http_client.active_requests() > 0 || !self.scripted_in_flight().is_empty();
            if active_net {
                continue;
            }
            let quiet_js = self.js.as_mut().is_none_or(|js| {
                !js.has_pending_dynamic_imports()
                    && !js.has_pending_module_load()
                    && !js.has_pending_dynamic_scripts()
                    && !js.has_pending_iframe_loads()
                    && (idle || js.settle_quiet(250))
            });
            if quiet_js {
                break;
            }
        }
    }

    /// Wait until rendered body text stops changing (used by `wait_until: "done"`).
    pub async fn settle_content_stable(&mut self, min_ms: u64, tail_budget_ms: u64) {
        self.settle_until_stable(StabilityMode::TextLen, min_ms, tail_budget_ms)
            .await;
    }

    /// Event-driven DOM stability wait (`wait_until: "domstable"`): watches
    /// `dom_epoch()`, `network_activity_epoch()`, `document.readyState`,
    /// timer-wheel deadlines, pending ES module / dynamic script / iframe loads,
    /// deep macrotask backlogs, and queued JS navigations until mutations stay
    /// quiet across the Moli-aligned stability window (`350ms` base / `1_200ms`
    /// interactive or post-DCL runtime/timer window) or `tail_budget_ms` expires.
    pub async fn wait_dom_stable(&mut self, min_ms: u64, tail_budget_ms: u64) {
        self.settle_until_stable(StabilityMode::DomEpoch, min_ms, tail_budget_ms)
            .await;
    }

    /// Network-idle wait (`wait_until: "networkidle0"` / `"networkidle2"`):
    /// observes a continuous `500ms` quiet window where in-flight scripted
    /// network requests plus pending module/script/child-frame lifecycle loads
    /// stay `<= max_inflight` (and for `max_inflight == 0`, `network_activity_epoch`
    /// does not advance), matching Moli's `NETWORK_IDLE_QUIET_WINDOW`.
    pub async fn wait_network_idle(
        &mut self,
        max_inflight: usize,
        min_ms: u64,
        tail_budget_ms: u64,
    ) {
        const NETWORK_IDLE_QUIET_WINDOW_MS: u64 = 500;
        const NETWORK_IDLE_MAX_TAIL_MS: u64 = 25_000;
        const NETWORK_IDLE_POLL_SLICE_MS: u64 = 120;
        const NETWORK_IDLE_FETCH_MAX_AGE_MS: u64 = 8_000;

        let started = tokio::time::Instant::now();
        let initial_wait_ms = min_ms.min(tail_budget_ms);
        if initial_wait_ms > 0 {
            self.settle(initial_wait_ms).await;
        }
        let rem_budget_ms = tail_budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
        let tail = NETWORK_IDLE_MAX_TAIL_MS.min(rem_budget_ms);
        if tail == 0 {
            return;
        }
        let now0 = tokio::time::Instant::now();
        let cap = now0
            .checked_add(tokio::time::Duration::from_millis(tail.min(86_400_000)))
            .unwrap_or(now0);
        let quiet_target = tokio::time::Duration::from_millis(NETWORK_IDLE_QUIET_WINDOW_MS);
        let mut observed_activity_epoch: Option<u64> = None;
        let mut quiet_since: Option<tokio::time::Instant> = None;

        loop {
            if self
                .js
                .as_ref()
                .is_some_and(|js| js.has_pending_cdp_binding())
            {
                return;
            }
            let now = tokio::time::Instant::now();
            if now >= cap {
                return;
            }
            if self.has_pending_navigation() {
                let rem_ms = cap.saturating_duration_since(now).as_millis() as u64;
                let prev_timeout = self.navigation_timeout_ms;
                self.set_navigation_timeout(Some(rem_ms.max(500)));
                let nav_res = self.process_pending_navigation().await;
                self.set_navigation_timeout(prev_timeout);
                if let Err(e) = nav_res {
                    tracing::warn!("wait_network_idle: JS navigation failed: {e}");
                }
                observed_activity_epoch = None;
                quiet_since = None;
                continue;
            }

            let elapsed_ms = started.elapsed().as_millis() as u64;
            let pending_idle_work =
                self.pending_network_idle_work(NETWORK_IDLE_FETCH_MAX_AGE_MS, elapsed_ms);
            let activity_epoch = self.js.as_ref().map_or(0, |js| js.network_activity_epoch());
            let probe = self
                .js
                .as_mut()
                .map(|js| js.probe_settle_timers())
                .unwrap_or_default();

            let activity_changed =
                max_inflight == 0 && observed_activity_epoch.is_some_and(|e| e != activity_epoch);
            if pending_idle_work == 0
                && !activity_changed
                && probe.completely_quiet
                && !probe.has_any_timer
                && probe.ready_state_stage == 2
            {
                return;
            }

            let quiet_remaining_ms = if pending_idle_work <= max_inflight {
                if max_inflight == 0 && observed_activity_epoch != Some(activity_epoch) {
                    observed_activity_epoch = Some(activity_epoch);
                    quiet_since = Some(now);
                } else if observed_activity_epoch.is_none() {
                    observed_activity_epoch = Some(activity_epoch);
                }
                let since = *quiet_since.get_or_insert(now);
                let quiet_elapsed = now.saturating_duration_since(since);
                if quiet_elapsed >= quiet_target {
                    return;
                }
                quiet_target.saturating_sub(quiet_elapsed).as_millis() as u64
            } else {
                observed_activity_epoch = Some(activity_epoch);
                quiet_since = None;
                NETWORK_IDLE_QUIET_WINDOW_MS
            };

            let cap_rem_ms = cap.saturating_duration_since(now).as_millis() as u64;
            if cap_rem_ms == 0 {
                return;
            }
            let step_ms = settle_sleep_slice_ms(
                probe.ms_to_next_timeout,
                NETWORK_IDLE_POLL_SLICE_MS,
                quiet_remaining_ms,
                cap_rem_ms,
            );
            if step_ms == 0 {
                return;
            }
            let _ = self.settle_until_idle(step_ms).await;
        }
    }

    fn pending_network_idle_work(
        &mut self,
        active_fetch_max_age_ms: u64,
        elapsed_ms: u64,
    ) -> usize {
        let now_ms = diting_net::client::epoch_ms();
        let active_fetches = self
            .scripted_in_flight()
            .iter()
            .filter(|f| now_ms.saturating_sub(f.dispatched_at_ms) < active_fetch_max_age_ms)
            .count();
        let active_http = if elapsed_ms < active_fetch_max_age_ms {
            self.http_client.active_requests() as usize
        } else {
            0
        };
        let pending_lifecycle = self.js.as_mut().is_some_and(|js| {
            js.has_pending_module_load()
                || js.has_pending_dynamic_imports()
                || js.has_pending_dynamic_scripts()
                || (elapsed_ms < active_fetch_max_age_ms && js.has_pending_iframe_loads())
        });
        active_fetches.max(active_http) + usize::from(pending_lifecycle)
    }

    /// True when the live DOM currently has a visible, non-inert element marked
    /// `aria-busy="true"` (WAI-ARIA hydration / skeleton-loading state).
    pub(super) fn has_active_aria_busy(&self) -> bool {
        self.with_dom(|dom| {
            let Ok(nodes) = dom.query_selector_all("[aria-busy=\"true\"]") else {
                return false;
            };
            for nid in nodes {
                let hidden_self = dom
                    .with_node(nid, |n| {
                        n.get_attribute("hidden").is_some()
                            || n.get_attribute("inert").is_some()
                            || n.get_attribute("style")
                                .and_then(diting_dom::export::inline_display_is_none)
                                .unwrap_or(false)
                    })
                    .unwrap_or(true);
                if hidden_self {
                    continue;
                }
                let hidden_anc = dom.ancestors(nid).into_iter().any(|anc| {
                    dom.with_node(anc, |n| {
                        n.get_attribute("hidden").is_some()
                            || n.get_attribute("inert").is_some()
                            || n.get_attribute("style")
                                .and_then(diting_dom::export::inline_display_is_none)
                                .unwrap_or(false)
                    })
                    .unwrap_or(false)
                });
                if !hidden_anc {
                    return true;
                }
            }
            false
        })
        .unwrap_or(false)
    }

    fn is_settle_busy(&mut self, active_fetch_max_age_ms: u64, elapsed_ms: u64) -> bool {
        const DEEP_MACROTASK_BACKLOG: u64 = 20;
        self.pending_network_idle_work(active_fetch_max_age_ms, elapsed_ms) > 0
            || self
                .js
                .as_mut()
                .is_some_and(|js| js.realm_macrotask_backlog() > DEEP_MACROTASK_BACKLOG)
    }

    async fn stability_sample(&mut self, mode: StabilityMode) -> u64 {
        match mode {
            StabilityMode::TextLen => {
                let text_len = self
                    .with_dom(|dom| {
                        let root = dom
                            .query_selector("body")
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| dom.document());
                        dom.text_content(root).len() as u64
                    })
                    .unwrap_or(0);
                text_len ^ self.dom_epoch().rotate_left(24)
            }
            StabilityMode::DomEpoch => {
                let net_epoch = self.js.as_ref().map_or(0, |js| js.network_activity_epoch());
                self.dom_epoch().wrapping_add(net_epoch.rotate_left(32))
            }
        }
    }

    async fn settle_until_stable(&mut self, mode: StabilityMode, min_ms: u64, tail_budget_ms: u64) {
        let started = tokio::time::Instant::now();
        let initial_wait_ms = min_ms.min(tail_budget_ms);
        if initial_wait_ms > 0 {
            self.settle(initial_wait_ms).await;
        }
        let rem_budget_ms = tail_budget_ms.saturating_sub(started.elapsed().as_millis() as u64);
        let tail = mode.max_tail_ms().min(rem_budget_ms);
        if tail == 0 {
            return;
        }
        let now0 = tokio::time::Instant::now();
        let cap = now0
            .checked_add(tokio::time::Duration::from_millis(tail.min(86_400_000)))
            .unwrap_or(now0);
        let base_window_ms = mode.base_window_ms();
        let runtime_window_ms = mode.runtime_window_ms();
        let slice_ms = mode.poll_slice_ms();
        let fetch_age = mode.active_fetch_max_age_ms();
        let init_probe = self
            .js
            .as_mut()
            .map(|js| js.probe_settle_timers())
            .unwrap_or_default();
        let mut saw_runtime_work = self
            .is_settle_busy(fetch_age, started.elapsed().as_millis() as u64)
            || !init_probe.completely_quiet
                && init_probe
                    .ms_to_next_timeout
                    .is_none_or(|ms| ms <= runtime_window_ms);
        let mut saw_long_timeout_for_obs = init_probe
            .ms_to_next_timeout
            .is_some_and(|ms| ms > base_window_ms);
        const ARIA_BUSY_MAX_WAIT_MS: u64 = 3_000;
        let mut last = self.stability_sample(mode).await;
        let mut quiet_since: Option<tokio::time::Instant> = None;
        let mut delayed_shell_window_ms: Option<u64> = None;

        loop {
            if self
                .js
                .as_ref()
                .is_some_and(|js| js.has_pending_cdp_binding())
            {
                return;
            }
            let now = tokio::time::Instant::now();
            if now >= cap {
                return;
            }
            if self.has_pending_navigation() {
                let rem_ms = cap.saturating_duration_since(now).as_millis() as u64;
                let prev_timeout = self.navigation_timeout_ms;
                self.set_navigation_timeout(Some(rem_ms.max(500)));
                let nav_res = self.process_pending_navigation().await;
                self.set_navigation_timeout(prev_timeout);
                if let Err(e) = nav_res {
                    tracing::warn!("{}: JS navigation failed: {}", mode.label(), e);
                }
                saw_runtime_work = true;
                saw_long_timeout_for_obs = false;
                last = self.stability_sample(mode).await;
                quiet_since = None;
                delayed_shell_window_ms = None;
                continue;
            }

            let elapsed_ms = started.elapsed().as_millis() as u64;
            let probe = self
                .js
                .as_mut()
                .map(|js| js.probe_settle_timers())
                .unwrap_or_default();
            let busy = self.is_settle_busy(fetch_age, elapsed_ms);
            let runtime_can_mutate = busy
                || !probe.completely_quiet
                || probe.has_any_timer
                || probe.ready_state_stage < 2;
            let aria_busy = elapsed_ms < ARIA_BUSY_MAX_WAIT_MS
                && runtime_can_mutate
                && self.has_active_aria_busy();

            match mode {
                StabilityMode::TextLen => {
                    if !busy
                        && !aria_busy
                        && self
                            .js
                            .as_mut()
                            .is_none_or(|js| js.settle_quiet(runtime_window_ms))
                    {
                        return;
                    }
                }
                StabilityMode::DomEpoch => {
                    // Only take a 0ms fast-exit when the document is complete
                    // and has zero timers, zero macrotasks, and zero in-flight
                    // fetches/subwork — nothing can ever fire later.
                    if !saw_runtime_work
                        && quiet_since.is_none()
                        && !busy
                        && !aria_busy
                        && probe.completely_quiet
                        && !probe.has_any_timer
                        && probe.ready_state_stage == 2
                    {
                        return;
                    }
                }
            }

            let quiet_elapsed_ms = quiet_since
                .map(|since| now.saturating_duration_since(since).as_millis() as u64)
                .unwrap_or(0);
            let target_window_opt = match mode {
                StabilityMode::TextLen => Some(if saw_runtime_work || aria_busy {
                    runtime_window_ms
                } else {
                    base_window_ms
                }),
                StabilityMode::DomEpoch => {
                    let base_win = dom_stable_window_ms(
                        probe.ready_state_stage,
                        saw_runtime_work || aria_busy,
                        saw_long_timeout_for_obs
                            || probe
                                .ms_to_next_timeout
                                .is_some_and(|ms| ms > base_window_ms),
                    );
                    extend_dom_stable_for_delayed_shell(
                        base_win,
                        probe.ms_to_next_timeout,
                        elapsed_ms,
                        quiet_elapsed_ms,
                        self.body_text_is_short_shell(),
                        &mut delayed_shell_window_ms,
                    )
                }
            };
            let stable_remaining_ms = match (target_window_opt, quiet_since) {
                (Some(win_ms), Some(since)) => {
                    let elapsed = now.saturating_duration_since(since);
                    let win = tokio::time::Duration::from_millis(win_ms);
                    if !busy && !aria_busy && elapsed >= win {
                        return;
                    }
                    win.saturating_sub(elapsed).as_millis() as u64
                }
                (Some(win_ms), None) => win_ms,
                (None, _) => slice_ms,
            };

            let iter_start = tokio::time::Instant::now();
            let cap_rem_ms = cap.saturating_duration_since(iter_start).as_millis() as u64;
            if cap_rem_ms == 0 {
                return;
            }
            let step_ms = match mode {
                StabilityMode::TextLen => slice_ms.min(cap_rem_ms),
                StabilityMode::DomEpoch => settle_sleep_slice_ms(
                    probe.ms_to_next_timeout,
                    slice_ms,
                    stable_remaining_ms,
                    cap_rem_ms,
                ),
            };
            if step_ms == 0 {
                return;
            }
            let idle = self.settle_until_idle(step_ms).await;
            if self.has_pending_navigation() {
                let rem_ms = cap
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64;
                if rem_ms == 0 {
                    return;
                }
                let prev_timeout = self.navigation_timeout_ms;
                self.set_navigation_timeout(Some(rem_ms));
                let nav_res = self.process_pending_navigation().await;
                self.set_navigation_timeout(prev_timeout);
                if let Err(e) = nav_res {
                    tracing::warn!("{}: JS navigation failed: {}", mode.label(), e);
                }
                saw_runtime_work = true;
                saw_long_timeout_for_obs = false;
                last = self.stability_sample(mode).await;
                quiet_since = None;
                delayed_shell_window_ms = None;
                continue;
            }

            let post_elapsed_ms = started.elapsed().as_millis() as u64;
            let busy = self.is_settle_busy(fetch_age, post_elapsed_ms);
            let post_probe = self
                .js
                .as_mut()
                .map(|js| js.probe_settle_timers())
                .unwrap_or_default();
            let post_can_mutate = busy
                || !post_probe.completely_quiet
                || post_probe.has_any_timer
                || post_probe.ready_state_stage < 2;
            let post_aria_busy = post_elapsed_ms < ARIA_BUSY_MAX_WAIT_MS
                && post_can_mutate
                && self.has_active_aria_busy();
            let has_long_timeout = post_probe
                .ms_to_next_timeout
                .is_some_and(|ms| ms > base_window_ms);
            let sample = self.stability_sample(mode).await;
            let now = tokio::time::Instant::now();
            if sample != last || busy || post_aria_busy {
                saw_runtime_work = true;
                saw_long_timeout_for_obs = has_long_timeout;
                last = sample;
                quiet_since = None;
                delayed_shell_window_ms = None;
                continue;
            }
            saw_long_timeout_for_obs |= has_long_timeout;

            let post_quiet_elapsed_ms = quiet_since
                .map(|since| now.saturating_duration_since(since).as_millis() as u64)
                .unwrap_or_else(|| now.saturating_duration_since(iter_start).as_millis() as u64);
            let Some(win_ms) = (match mode {
                StabilityMode::TextLen => Some(if saw_runtime_work {
                    runtime_window_ms
                } else {
                    base_window_ms
                }),
                StabilityMode::DomEpoch => {
                    let base_win = dom_stable_window_ms(
                        post_probe.ready_state_stage,
                        saw_runtime_work,
                        saw_long_timeout_for_obs,
                    );
                    extend_dom_stable_for_delayed_shell(
                        base_win,
                        post_probe.ms_to_next_timeout,
                        post_elapsed_ms,
                        post_quiet_elapsed_ms,
                        self.body_text_is_short_shell(),
                        &mut delayed_shell_window_ms,
                    )
                }
            }) else {
                quiet_since = None;
                delayed_shell_window_ms = None;
                continue;
            };
            let target_window = tokio::time::Duration::from_millis(win_ms);
            let since = *quiet_since.get_or_insert(iter_start);
            let quiet_elapsed = now.saturating_duration_since(since);
            if quiet_elapsed >= target_window {
                return;
            }
            let idle_complete = match mode {
                StabilityMode::TextLen => {
                    idle && !post_aria_busy
                        && post_probe.completely_quiet
                        && !post_probe.has_any_timer
                }
                // In DomEpoch (`domstable`), only finish early before
                // `target_window` closes when the realm is 100% drained (zero
                // timers in the wheel, zero macrotasks, zero fetches, and
                // `readyState === "complete"`). If any timer remains armed,
                // observe the full Moli stability window (`350ms` / `1_200ms`).
                StabilityMode::DomEpoch => {
                    idle && !post_aria_busy
                        && post_probe.completely_quiet
                        && !post_probe.has_any_timer
                        && post_probe.ready_state_stage == 2
                }
            };
            if idle_complete {
                return;
            }
        }
    }

    /// True when the document body currently holds fewer than 200 non-whitespace
    /// text bytes (an empty or skeleton SPA shell waiting for a delayed timer).
    fn body_text_is_short_shell(&self) -> bool {
        const SHORT_SHELL_BYTES: usize = 200;
        self.with_dom(|dom| {
            let root = dom
                .query_selector("body")
                .ok()
                .flatten()
                .unwrap_or_else(|| dom.document());
            let mut non_ws = 0usize;
            let mut stack = vec![root];
            let mut steps = 0usize;
            while let Some(nid) = stack.pop() {
                steps += 1;
                if steps > 4_096 {
                    return false;
                }
                let Some((is_text, text, skip)) = dom.with_node(nid, |n| match &n.data {
                    diting_dom::NodeData::Text { contents } => (true, contents.clone(), false),
                    diting_dom::NodeData::Element { name, .. } => {
                        let skip = matches!(
                            name.local.as_ref(),
                            "script" | "style" | "template" | "noscript" | "head"
                        );
                        (false, String::new(), skip)
                    }
                    _ => (false, String::new(), false),
                }) else {
                    continue;
                };
                if is_text {
                    for b in text.bytes() {
                        if !b.is_ascii_whitespace() {
                            non_ws += 1;
                            if non_ws >= SHORT_SHELL_BYTES {
                                return false;
                            }
                        }
                    }
                    continue;
                }
                if skip {
                    continue;
                }
                for child in dom.children(nid).into_iter().rev() {
                    stack.push(child);
                }
            }
            true
        })
        .unwrap_or(true)
    }
}

/// When a `domstable` wait observes an unhydrated short shell (`< 200` visible
/// bytes) with a pending timer due within `5_000ms` of settle start (e.g.
/// `setTimeout(render, 3000)`), latch the stability window past that timer for
/// the current quiet spell so delayed hydration runs before export (instead of
/// snapping back to `1_200ms` once the countdown drops below `1_200ms`). Using
/// `elapsed_ms + next_ms` keeps distant timers (e.g. a 7s no-op timer) from
/// masquerading as <= 5s once 2s have elapsed. Populated pages and repeating
/// short intervals keep the standard `350ms` / `1_200ms` window.
fn extend_dom_stable_for_delayed_shell(
    base_win: Option<u64>,
    ms_to_next_timeout: Option<u64>,
    elapsed_ms: u64,
    quiet_elapsed_ms: u64,
    short_shell: bool,
    latched_win: &mut Option<u64>,
) -> Option<u64> {
    const MAX_DELAYED_SHELL_TIMER_MS: u64 = 5_000;
    const MAX_DELAYED_SHELL_WIN_MS: u64 = 5_500;
    let win = base_win?;
    if !short_shell {
        *latched_win = None;
        return Some(win);
    }
    if latched_win.is_none()
        && let Some(next_ms) = ms_to_next_timeout
    {
        let total_due_ms = elapsed_ms.saturating_add(next_ms);
        if next_ms > win && total_due_ms <= MAX_DELAYED_SHELL_TIMER_MS {
            let needed = quiet_elapsed_ms
                .saturating_add(next_ms)
                .saturating_add(300)
                .min(MAX_DELAYED_SHELL_WIN_MS);
            *latched_win = Some(needed);
        }
    }
    Some(latched_win.map_or(win, |l| win.max(l)))
}

fn dom_stable_window_ms(
    ready_state_stage: u8,
    saw_runtime_work: bool,
    has_long_pending_timeout: bool,
) -> Option<u64> {
    match ready_state_stage {
        2 => Some(if saw_runtime_work || has_long_pending_timeout {
            1_200
        } else {
            350
        }),
        1 => Some(1_200),
        _ => None,
    }
}

fn settle_sleep_slice_ms(
    ms_to_next: Option<u64>,
    poll_slice_ms: u64,
    window_remaining_ms: u64,
    cap_remaining_ms: u64,
) -> u64 {
    let timer_slice = ms_to_next.map(|ms| ms.max(10)).unwrap_or(cap_remaining_ms);
    timer_slice
        .min(poll_slice_ms)
        .min(window_remaining_ms.max(1))
        .min(cap_remaining_ms)
}
