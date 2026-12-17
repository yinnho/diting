//! Idle-pump slice machinery: the session loop's event-loop slices, the #66
//! busy-window accounting, the command-probe token bucket and the wall-clock
//! burst rate limit. Split from navigate.rs (11f) when it crossed the
//! god-file cap; behavior unchanged.

use super::Page;

impl Page {
    /// Default quiet grace parked after `settle_until_idle` reports quiescence
    /// with no in-flight fetches or pending async module/script/worker work.
    /// Short enough that post-RPC idle layout release fires in ~200ms rather
    /// than sleeping out a 1.5s drain budget, long enough that polling callers
    /// never spin.
    const DEFAULT_QUIET_IDLE_GRACE_MS: u64 = 120;

    /// One background event-loop slice for the idle session loop: pump the
    /// JS event loop for up to `ms`; once the loop goes quiescent with no
    /// in-flight network/module work, park for at most the quiet grace
    /// (`DEFAULT_QUIET_IDLE_GRACE_MS`, capped by `ms`). Cancellation-safe at
    /// slice boundaries - the caller drops this future via `select!` when a
    /// command arrives, same as the `settle_until_idle` timeout path.
    pub async fn pump_event_loop_slice(&mut self, ms: u64) {
        self.pump_event_loop_slice_with_grace(ms, Self::DEFAULT_QUIET_IDLE_GRACE_MS)
            .await;
    }

    /// Like [`Self::pump_event_loop_slice`], capping the post-quiescence park
    /// to `quiet_grace_ms` (and returning `true` when the event loop settled
    /// idle with no pending timers, ops, fetches, or async module/worker work).
    pub async fn pump_event_loop_slice_with_grace(&mut self, ms: u64, quiet_grace_ms: u64) -> bool {
        if ms == 0 {
            return false;
        }
        let clamped_ms = ms.min(86_400_000);
        let now0 = tokio::time::Instant::now();
        let deadline = now0
            .checked_add(tokio::time::Duration::from_millis(clamped_ms))
            .unwrap_or(now0);
        if self.busy_frozen {
            // Token-bucket weighting of the command probe (11f). The probe
            // used to lift the freeze outright until the trailing window
            // re-tripped — and the window needs a fresh 30s measurement, so
            // EVERY command bought the realm 30s+ of full speed: a polling
            // client (waitForFunction, an agent loop) held a burner at 98%
            // indefinitely, the hours-long spin incident. Now a probe slice
            // spends wall time 1:1 from a budget that re-accrues at only a
            // quarter of wall while frozen: the lift's aggregate share of
            // wall time caps at 25% no matter how fast commands arrive,
            // while sparse interactive commands (tmall's clicks) still find
            // a full budget waiting. 250ms minimum grant: below that the
            // slice cannot even finish a meaningful burst, so the command
            // waits for the budget instead of running a useless probe.
            const PROBE_CAP_NS: u64 = 4_000_000_000;
            const PROBE_MIN_NS: u64 = 250_000_000;
            let now = tokio::time::Instant::now();
            let tick = self.probe_tick.unwrap_or(now);
            self.probe_tick = Some(now);
            let wall_ns = (now - tick).as_nanos() as u64;
            self.probe_budget_ns = (self.probe_budget_ns + wall_ns / 4).min(PROBE_CAP_NS);
            if self.busy_probe_pending && self.probe_budget_ns >= PROBE_MIN_NS {
                // #66 command probe (2026-11-02, tmall publish): the freeze
                // only throttles the idle pump, but a command's async
                // afterlife — fetch → callback → setState → dialog render —
                // runs entirely in these slices. tmall's publish editor
                // (6.4s flush() queues, sustained >40% duty, five freezes in
                // one edit session) re-feeds its queue, so the #240
                // cool-burst never fired and the realm sat at 25% for life:
                // clicks dispatched, the 图片空间 picker never rendered.
                // Chrome never throttles a page the user is driving; neither
                // do we — the command buys full speed, priced by the bucket.
                self.busy_probe_pending = false;
                tracing::info!("#66: command on a frozen realm — full-speed probe window");
                // Priced upfront, cancellation-safe: the session loop drops
                // this future when the next command preempts the slice, so
                // settling the cost after the await would never run — and a
                // polling client would grant itself an undrained budget
                // (measured: steady 77% duty with the trailing deduction).
                // The price is the slice's full length; a burner never goes
                // quiescent inside it, so wall time is the honest measure.
                let price = tokio::time::Duration::from_millis(ms).as_nanos() as u64;
                self.probe_budget_ns = self.probe_budget_ns.saturating_sub(price);
                return self.pump_slice_unthrottled(deadline, quiet_grace_ms).await;
            }
            // Fall through to the throttled burst below — a pending probe
            // stays armed so a later slice grants it once the budget fills.
            // #66: the busy window tripped for this realm. Throttle, don't
            // park: a parking freeze turned heavy-but-legitimate SPAs into
            // vegetables (doudian's create page measures 83-88% duty for 30s+
            // after boot — real work, just slow in this engine) because a
            // parked realm never runs the JS that completes module loads, so
            // the page stuck half-rendered and every later fetch hung (#203).
            // Chrome throttles heavy pages rather than killing them: a 50ms
            // bounded work burst, then park out the rest of the slice ≈ 25%
            // duty. Forward progress continues (~4× slower); a burner is
            // contained to a quarter core. Each burst stays inside the
            // watchdog-guarded path, and commands still preempt via the
            // session select!.
            //
            // #240: the freeze used to be sticky until Navigate/SetContent
            // rebuilt the realm — once tripped (often during a heavy boot),
            // the session stayed at 25% for life even after the page cooled.
            // A cool burst (V8 active ≪ the 50ms budget) means the burner
            // stopped self-feeding; clear without a document swap. A still-
            // hot burner saturates the budget and stays throttled.
            // 11f wall-clock rate limit: the burst/park ratio only shapes
            // 25% duty when slices complete, and a preempted slice dies
            // after the burst but before the park — polling clients turned
            // the throttle into a burst-only loop at ~75% duty (measured).
            // One burst per 200ms of wall whatever the slicing: 50ms work
            // over a 200ms spacing is the same quarter core, churn-proof.
            let burst_due = self
                .throttled_burst_mark
                .is_none_or(|m| m.elapsed() >= tokio::time::Duration::from_millis(200));
            let work_ms = 50u64.min(ms);
            if burst_due {
                self.throttled_burst_mark = Some(tokio::time::Instant::now());
            }
            if burst_due {
                if let Some(js) = &mut self.js {
                    // Throttled variant (#224): the 50ms host budget ends at
                    // the next task boundary; only one never-ending task hits
                    // the pump family's spin fence.
                    let before = js.v8_active_ns();
                    let _ = js.run_event_loop_bounded_throttled(work_ms).await;
                    let gained = js.v8_active_ns().saturating_sub(before);
                    // 10ms: well under a saturated 50ms burst, well above a quiet
                    // page's housekeeping. Matches the "cool window clears storm
                    // backoff" posture — recovery without realm rebuild.
                    if gained < 10_000_000 {
                        self.busy_frozen = false;
                        self.busy_mark = None;
                        tracing::info!(
                        "#66: realm cooled (burst used {}µs) — unfreezing without document swap",
                        gained / 1_000
                    );
                    }
                }
            }
            tokio::time::sleep_until(deadline).await;
            return false;
        }
        if let Some(hot_until) = self.storm_hot_until {
            if hot_until > tokio::time::Instant::now() {
                // Storming page (watchdog-terminated earlier): throttle, not
                // park. A zero-pump slice starved the page's OWN timers —
                // and the wait loop rides this pump, so a flow polling a
                // predicate killed exactly the fire-and-forget work it was
                // waiting on (doudian's abort timer and fetch callback never
                // delivered, xhs CAS's post-success navigation stuck; the
                // eval-await path pumps through resolve_promises_until and
                // never sees this branch, which is why it stayed immune —
                // #240). One bounded 50ms burst, same shape as the freeze
                // below, keeps a re-fed runaway capped at 100ms of spin; the
                // session command loop still preempts at the slice's await
                // points.
                let work_ms = 50u64.min(ms);
                if let Some(js) = &mut self.js {
                    let _ = js.run_event_loop_bounded_throttled(work_ms).await;
                }
                tokio::time::sleep_until(deadline).await;
                return false;
            }
        }
        self.pump_slice_unthrottled(deadline, quiet_grace_ms).await
    }

    /// The unthrottled body of one pump slice: feed the JS event loop until
    /// the deadline, returning early after a short quiet grace once the page
    /// goes quiescent with no in-flight fetches or async loads.
    async fn pump_slice_unthrottled(
        &mut self,
        deadline: tokio::time::Instant,
        quiet_grace_ms: u64,
    ) -> bool {
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let remaining = (deadline - now).as_millis() as u64;
            if remaining == 0 {
                // Sub-millisecond tail: `settle_until_idle(0)` would time out
                // immediately without sleeping and spin until `deadline`.
                tokio::time::sleep_until(deadline).await;
                return false;
            }
            let idle = self.settle_until_idle(remaining).await;
            if self.track_busy_window() {
                // Frozen mid-slice: stop feeding the loop for this slice.
                return false;
            }
            if idle {
                // Quiescent: when no fetches or async module/script/worker
                // loads remain in flight, park only for `quiet_grace_ms`
                // (capped at `deadline`) instead of sleeping out a full 1.5s
                // drain budget.
                if !self.has_pending_async_work() {
                    let quiet_until = tokio::time::Instant::now()
                        + tokio::time::Duration::from_millis(quiet_grace_ms);
                    tokio::time::sleep_until(deadline.min(quiet_until)).await;
                    return true;
                }
                tokio::time::sleep_until(deadline).await;
                return false;
            }
        }
    }

    /// Whether the live JS realm currently retains any memoized layout, style,
    /// stylesheet-parse, or XPath caches that [`Self::release_layout`] reclaims.
    #[cfg(feature = "screenshot")]
    pub fn has_layout_caches(&self) -> bool {
        self.js
            .as_ref()
            .is_some_and(|js| js.with_state(|st| st.has_layout_caches()))
    }

    /// Pure-Rust check for in-flight HTTP requests or async JS module/script/
    /// worker loads (zero V8 evaluation).
    pub fn has_pending_async_work(&self) -> bool {
        self.http_client.active_requests() > 0
            || self
                .js
                .as_ref()
                .is_some_and(|js| js.has_pending_module_load())
    }

    /// #66 busy accounting for the idle pump: diff the runtime's cumulative
    /// `v8_active_ns` over a trailing window of `js_busy_limit_secs()`
    /// (default 30s, 0 disables). Freeze when ≥40% of the window's wall
    /// time was spent inside `poll_event_loop` — that is a realm whose JS
    /// never yields and never overruns, i.e. a burner tuned to sit under
    /// every watchdog budget. Returns `true` when this call tripped the
    /// freeze. Parked-waiting time (a page polling on a slow timer) doesn't
    /// count toward the budget, so ordinary self-refreshing pages stay up.
    pub fn track_busy_window(&mut self) -> bool {
        let limit_secs = diting_env::env_knobs::js_busy_limit_secs();
        if limit_secs == 0 {
            return false;
        }
        let Some(js) = &self.js else { return false };
        let now = tokio::time::Instant::now();
        let active = js.v8_active_ns();
        let Some((t0, a0)) = self.busy_mark else {
            self.busy_mark = Some((now, active));
            return false;
        };
        let elapsed = now - t0;
        if elapsed < tokio::time::Duration::from_secs(limit_secs) {
            return false;
        }
        let gained = active.saturating_sub(a0);
        // 40%, not 80: an interval burner's in-engine duty tops out around
        // 46-60% (measured — each 40ms tick lands ~78ms apart once timer
        // dispatch latency is paid), so a peak-shaped threshold never fires
        // on the very storm it exists for. The signal is SUSTAINED duty:
        // two-fifths of a 30s window inside poll_event_loop is half a core
        // burned for half a minute, which no legitimate idle page does.
        let hot = gained as u128 >= elapsed.as_nanos() * 2 / 5;
        self.busy_mark = Some((now, active));
        // Duty % rides every freeze (and near-freeze) line: the threshold is
        // tuned against real page measurements, and this number is the only
        // way to see how close a legitimate heavy page came to the cliff.
        let duty_pct = (gained as u128 * 100 / elapsed.as_nanos().max(1)) as u64;
        tracing::warn!(
            "#66 busy window: {duty_pct}% duty over {}s",
            elapsed.as_secs()
        );
        if hot {
            // Work-conservation exemption (2026-11-29 buyertrade probe): a
            // boot storm's macrotask backlog sits hundreds deep while a
            // self-chaining burner's queue never exceeds a handful — the
            // burner consumes each item as fast as it re-feeds. Freezing a
            // realm with real queued work stretches its storm ~4x in wall
            // time (measured: median delivery 374ms frozen vs 159ms exempt,
            // over-5s completions 65 vs 16 on the same page), and the
            // stretch itself feeds the next window's duty — a metastable
            // amplifier. Real browsers never throttle a foreground page
            // that is still chewing through loading work; neither do we.
            // A queue-flooding burner can evade, but the nesting clamp
            // floors its re-feed at 4ms and the watchdog still bounds each
            // task — the exemption costs at most one hot core, never a
            // wedge.
            if self.realm_has_deep_backlog() {
                tracing::warn!(
                    "#66: {duty_pct}% duty but macrotask backlog is deep — real work, not a burner; exempting"
                );
                return false;
            }
            if !self.busy_frozen {
                // A fresh trip starts the probe meter empty: the first
                // command accrues its window out of the frozen slices that
                // follow. A re-trip inside a probe slice must NOT reseed —
                // that would zero the very budget the probe is spending.
                self.probe_budget_ns = 0;
                self.probe_tick = None;
            }
            self.busy_frozen = true;
            let secs = elapsed.as_secs();
            tracing::error!(
                "#66: throttling realm to 25% duty after {secs}s at {duty_pct}% V8 busy \
                 (DITING_JS_BUSY_LIMIT_SECS={limit_secs}); \
                 navigate/setContent to unfreeze"
            );
            if let Some(js) = &self.js {
                js.push_console_entry(
                    "error",
                    "diting: JS throttled to 25% duty after sustained busy loop \
                     (see DITING_JS_BUSY_LIMIT_SECS); navigate or setContent to \
                     restart the page, or send another session command for a \
                     full-speed window",
                );
            }
        }
        hot
    }

    /// The #66 exemption witness: true when the realm's macrotask queue is
    /// deep enough that only real delivery work explains it. One eval per
    /// window check (30s cadence) — negligible against the freeze itself.
    fn realm_has_deep_backlog(&mut self) -> bool {
        let Some(js) = &mut self.js else { return false };
        // Queue depth alone misses a storm that is KEEPING UP with its
        // queue — measured live: taobao's boot ran 99% duty with the queue
        // shallow at the decision instant because the drain was chewing
        // fine, and the freeze still tripped. The loading half of the
        // witness is what no burner fakes: network in flight.
        js.realm_macrotask_backlog() > 20 || js.realm_inflight_fetches() > 0
    }

    /// Whether the busy window (#66) is throttling this realm's idle pump.
    /// Throttled realms run bounded 50ms bursts (≈25% duty); a cool burst
    /// clears the flag, a session command arms a full-speed probe window,
    /// and a document swap still rebuilds the realm.
    pub fn js_busy_frozen(&self) -> bool {
        self.busy_frozen
    }

    /// The runtime's cumulative nanoseconds inside `poll_event_loop` — the
    /// single counter every pump path feeds, idle slices and command-driven
    /// eval pumping alike (11f: the command path consumes duty too, and the
    /// session actor prices it against the freeze out of this counter).
    pub fn v8_active_ns(&self) -> u64 {
        self.js.as_ref().map_or(0, |js| js.v8_active_ns())
    }

    /// Arm the #66 command probe: the session actor calls this on every
    /// command arrival. Cheap on a healthy realm (a flag check); on a
    /// frozen one it buys the next pump slice at full speed, because the
    /// async work a command kicks off (dialog mounts, module loads) runs in
    /// the idle pump, not in the command itself.
    pub fn note_command_arrived(&mut self) {
        if self.busy_frozen {
            self.busy_probe_pending = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "current_thread")]
    async fn pump_slice_returns_early_after_quiet_grace_when_quiescent() {
        let mut page = super::super::tests::test_page();
        page.navigate("about:blank").await.unwrap();

        let t0 = Instant::now();
        let quiescent = page.pump_event_loop_slice_with_grace(1500, 100).await;
        let elapsed = t0.elapsed();
        assert!(quiescent, "empty about:blank must report quiescence");
        assert!(
            elapsed < Duration::from_millis(600),
            "quiescent 1500ms slice must return after quiet grace instead of sleeping 1500ms (took {elapsed:?})"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn page_has_layout_caches_tracks_population_release_and_rebound() {
        let mut page = super::super::tests::test_page();
        page.set_layout_policy(diting_js::LayoutPolicy::OnDemand);
        page.navigate(
            "data:text/html,%3Cdiv%20id%3Dx%20style%3D%22width%3A100px%22%3Ehi%3C%2Fdiv%3E",
        )
        .await
        .unwrap();
        page.release_layout();
        assert!(!page.has_layout_caches());

        let _ = page.evaluate("document.getElementById('x').getBoundingClientRect().width");
        assert!(
            page.has_layout_caches(),
            "layout query must populate caches"
        );

        page.release_layout();
        assert!(
            !page.has_layout_caches(),
            "release_layout must clear caches"
        );

        let _ = page.evaluate("getComputedStyle(document.getElementById('x')).color");
        assert!(
            page.has_layout_caches(),
            "subsequent style/layout read must re-arm has_layout_caches"
        );
    }
}
