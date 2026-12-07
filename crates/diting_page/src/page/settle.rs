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
    /// timers tick. A page with nothing pending leaves on the 500ms fast
    /// path (upstream a6bb741). `DITING_DYNAMIC_SCRIPT_SETTLE_MS`
    /// (default 3s) still caps a dynamic script or stylesheet fetch. A
    /// live ES `import()` keeps the loop turning until that graph finishes;
    /// synchronous work inside the pump is bounded separately per task.
    pub(super) async fn settle_pending_work_until(
        &mut self,
        ceiling: Option<tokio::time::Instant>,
    ) {
        let Some(js) = self.js.as_mut() else { return };
        let dynamic_settle_ms = std::env::var("DITING_DYNAMIC_SCRIPT_SETTLE_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(3_000)
            .max(500);
        let started = tokio::time::Instant::now();
        if ceiling.is_some_and(|c| started >= c) {
            return;
        }
        let mut deadline = started + tokio::time::Duration::from_millis(500);
        let mut dynamic_deadline = started + tokio::time::Duration::from_millis(dynamic_settle_ms);
        if let Some(c) = ceiling {
            deadline = deadline.min(c);
            dynamic_deadline = dynamic_deadline.min(c);
        }
        let mut idle_count = 0u32;
        let mut idle_sleep_ms = 1u64;
        let mut import_stall_since: Option<tokio::time::Instant> = None;
        loop {
            let now = tokio::time::Instant::now();
            if ceiling.is_some_and(|c| now >= c) {
                break;
            }
            let import_pending = js.has_pending_dynamic_imports();
            let pending_subwork = js.has_pending_module_load() || js.has_pending_iframe_loads();
            if now >= deadline && !import_pending && (now >= dynamic_deadline || !pending_subwork) {
                break;
            }
            let slice_ms = ceiling
                .map(|c| c.saturating_duration_since(now).as_millis().min(10) as u64)
                .unwrap_or(10);
            if slice_ms == 0 {
                break;
            }
            let idle = js.run_event_loop_until_idle(slice_ms).await;
            if import_pending && idle && self.http_client.active_requests() == 0 {
                let since = *import_stall_since.get_or_insert(now);
                if now.duration_since(since)
                    >= tokio::time::Duration::from_millis(dynamic_settle_ms)
                {
                    break;
                }
            } else {
                import_stall_since = None;
            }
            if idle {
                let subwork_done = !js.has_pending_module_load() && !js.has_pending_iframe_loads();
                if self.http_client.active_requests() == 0 && subwork_done {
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
                let subwork_done = !js.has_pending_module_load() && !js.has_pending_iframe_loads();
                if self.http_client.active_requests() == 0 && subwork_done {
                    let left = deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .as_millis() as u64;
                    if js.settle_quiet(left) {
                        break;
                    }
                }
            }
        }
        js.trim_heap();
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

    /// Wait until rendered body text stops changing (used by `wait_until: "done"`).
    pub async fn settle_content_stable(&mut self, min_ms: u64, tail_budget_ms: u64) {
        self.settle_until_stable(StabilityMode::TextLen, min_ms, tail_budget_ms)
            .await;
    }

    /// Event-driven DOM stability wait (`wait_until: "domstable"`): watches
    /// `dom_epoch()`, pending ES module loads, deep macrotask backlogs, and
    /// queued JS navigations until mutations stay quiet or `tail_budget_ms` expires.
    pub async fn wait_dom_stable(&mut self, min_ms: u64, tail_budget_ms: u64) {
        self.settle_until_stable(StabilityMode::DomEpoch, min_ms, tail_budget_ms)
            .await;
    }

    fn is_settle_busy(&mut self, active_fetch_max_age_ms: u64, elapsed_ms: u64) -> bool {
        const DEEP_MACROTASK_BACKLOG: u64 = 20;
        let now_ms = diting_net::client::epoch_ms();
        self.scripted_in_flight()
            .iter()
            .any(|f| now_ms.saturating_sub(f.dispatched_at_ms) < active_fetch_max_age_ms)
            || self.js.as_mut().is_some_and(|js| {
                js.has_pending_module_load()
                    || js.has_pending_dynamic_scripts()
                    || (elapsed_ms < active_fetch_max_age_ms && js.has_pending_iframe_loads())
                    || js.realm_macrotask_backlog() > DEEP_MACROTASK_BACKLOG
            })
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
        let cap = tokio::time::Instant::now() + tokio::time::Duration::from_millis(tail);
        let runtime_window_ms = mode.runtime_window_ms();
        let slice_ms = mode.poll_slice_ms();
        let fetch_age = mode.active_fetch_max_age_ms();
        let mut saw_runtime_work = self
            .is_settle_busy(fetch_age, started.elapsed().as_millis() as u64)
            || self
                .js
                .as_mut()
                .is_some_and(|js| !js.settle_quiet(runtime_window_ms));
        let mut last = self.stability_sample(mode).await;
        let mut quiet_since: Option<tokio::time::Instant> = None;
        loop {
            let now = tokio::time::Instant::now();
            if now >= cap {
                return;
            }
            let target_window_ms = if saw_runtime_work {
                runtime_window_ms
            } else {
                mode.base_window_ms()
            };
            let target_window = tokio::time::Duration::from_millis(target_window_ms);
            let can_probe_quiet = match mode {
                StabilityMode::TextLen => true,
                // In DomEpoch (`domstable`), allow a 0ms fast-exit only when
                // no post-load runtime/timer activity was ever observed.
                StabilityMode::DomEpoch => !saw_runtime_work && quiet_since.is_none(),
            };
            if can_probe_quiet
                && !self.has_pending_navigation()
                && !self.is_settle_busy(fetch_age, started.elapsed().as_millis() as u64)
                && self
                    .js
                    .as_mut()
                    .is_none_or(|js| js.settle_quiet(runtime_window_ms))
            {
                return;
            }
            let iter_start = tokio::time::Instant::now();
            let step_ms =
                slice_ms.min(cap.saturating_duration_since(iter_start).as_millis() as u64);
            if step_ms == 0 {
                return;
            }
            let idle = self.settle_until_idle(step_ms).await;
            if self.has_pending_navigation() {
                if let Err(e) = self.process_pending_navigation().await {
                    tracing::warn!("{}: JS navigation failed: {}", mode.label(), e);
                }
                saw_runtime_work = true;
                last = self.stability_sample(mode).await;
                quiet_since = None;
                continue;
            }
            let busy = self.is_settle_busy(fetch_age, started.elapsed().as_millis() as u64);
            let sample = self.stability_sample(mode).await;
            let now = tokio::time::Instant::now();
            if sample != last || busy {
                saw_runtime_work = true;
                last = sample;
                quiet_since = None;
                continue;
            }
            let since = *quiet_since.get_or_insert(iter_start);
            let quiet_elapsed = now.saturating_duration_since(since);
            if quiet_elapsed >= target_window {
                return;
            }
            let idle_complete = match mode {
                StabilityMode::TextLen => idle,
                // In DomEpoch (`domstable`), `idle` alone only means the Tokio
                // op driver had no active sleep at the slice boundary; confirm
                // JS also has no timer/fetch/macrotask within the remaining
                // stability window before finishing early.
                StabilityMode::DomEpoch => {
                    let rem_ms = target_window.saturating_sub(quiet_elapsed).as_millis() as u64;
                    idle && self.js.as_mut().is_none_or(|js| js.settle_quiet(rem_ms))
                }
            };
            if idle_complete {
                return;
            }
        }
    }
}
