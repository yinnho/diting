//! Bounded event-loop pumps, split from runtime.rs (#224/#225 ratchet):
//! the run_event_loop* wrappers that enforce a wall-clock budget at task
//! boundaries plus a per-task V8-watchdog spin fence, and the promise-settle
//! helpers built on the same discipline. The raw `run_event_loop` primitive
//! stays in runtime.rs.

use diting_webidl::VmWebidlExt;

impl super::JsRuntime {
    /// Drive the event loop for at most `budget_ms`, bounded against BOTH async
    /// idle (tokio timeout) and synchronous hangs (V8 watchdog). A microtask
    /// storm that pins the thread is terminated only at the pump family's
    /// minute-scale spin fence; a well-behaved page returns as soon as the loop
    /// goes idle.
    /// Override the per-task V8 watchdog budget for bounded/idle event-loop
    /// pumps on this realm. Interactive sessions keep `PUMP_TASK_WATCHDOG_MS`
    /// (5 minutes); stateless `/fetch` lowers this so a runaway JS task is cut
    /// inside the caller's fetch budget instead of pinning the thread.
    pub fn set_pump_task_watchdog_ms(&self, ms: u64) {
        self.pump_task_watchdog_ms.set(ms.max(500));
        diting_webidl::realm_state::set_single_timer_per_turn_ref(&self.runtime, false);
    }

    /// Strict variant of [`Self::set_pump_task_watchdog_ms`] allowing sub-500ms
    /// per-task spin fences (down to 10ms) for interactive UI compositor turns.
    pub fn set_pump_task_watchdog_ms_strict(&self, ms: u64) {
        self.pump_task_watchdog_ms.set(ms.max(10));
        diting_webidl::realm_state::set_single_timer_per_turn_ref(&self.runtime, true);
    }

    pub fn pump_task_watchdog_ms(&self) -> u64 {
        self.pump_task_watchdog_ms.get()
    }

    /// True when the active realm has running CSS animations or transitions
    /// (O(1) read of `WebidlRealmState::active_css_anims`).
    pub fn has_active_css_animations(&self) -> bool {
        diting_webidl::realm_state::has_active_css_animations_ref(&self.runtime)
    }

    /// Configure the realm's `requestAnimationFrame` cadence in milliseconds
    /// (default 8ms for web sessions; 16ms for 60 FPS UI compositor surfaces).
    pub fn set_raf_frame_ms(&self, ms: i32) {
        diting_webidl::realm_state::set_raf_frame_ms_ref(&self.runtime, ms);
    }

    /// Milliseconds until the next native macrotask (`Some(0)`) or earliest
    /// pending timer deadline (`Some(ms)`), or `None` when none are armed.
    pub fn next_timer_delay_ms(&self) -> Option<u64> {
        self.runtime.next_native_timer_delay_ms()
    }

    /// True when any async op, dedicated worker, or ES module load is in flight.
    pub fn has_pending_async_ops(&self) -> bool {
        self.runtime.pending_ops() > 0
            || self.worker_supervisor.has_active_work()
            || self.has_pending_module_load()
    }

    /// Park without busy-spinning until any async op, module load, foreground
    /// task, or worker bridge notification wakes this runtime.
    pub async fn wait_for_async_op_ready(&mut self) {
        use std::future::Future;
        let notify = self.bridge_waker_notify.clone();
        let mut notified = std::pin::pin!(notify.notified());
        std::future::poll_fn(|cx| {
            if notified.as_mut().poll(cx).is_ready() {
                return std::task::Poll::Ready(());
            }
            if self.runtime.poll_async_readiness(cx) {
                return std::task::Poll::Ready(());
            }
            std::task::Poll::Pending
        })
        .await;
    }

    /// Execute one non-blocking reactive event-loop turn: drain currently ready
    /// async ops, worker bridges, due timers/macrotasks, and the microtask
    /// checkpoint. Each individual due timer/macrotask gets its own freshly armed
    /// `task_budget` V8 watchdog window (capped at a bounded batch per paint), and
    /// each `setInterval` ID fires at most once per call so overdue ticks coalesce
    /// instead of bursting back-to-back. Returns `Err("JS_TIMEOUT: ...")` if any
    /// single callback exceeds `task_budget`, else `Ok(did_work)`.
    pub async fn pump_due_event_loop_once(
        &mut self,
        task_budget: std::time::Duration,
    ) -> Result<bool, String> {
        const MAX_REACTIVE_TURN_TASKS: usize = 8;

        self.recover_heap_limit();
        self.heal_termination_at_loop_entry();
        let wd_budget = task_budget.max(std::time::Duration::from_millis(10));
        self.set_host_wait(true);
        let turn_guard = diting_webidl::realm_state::enter_reactive_turn_ref(&self.runtime);
        let stale = self.stale_termination.clone();
        let unwound_flag = self.termination_unwound.clone();

        let mut any_work = false;
        let mut outcome: Result<bool, String> = Ok(false);

        for step in 0..MAX_REACTIVE_TURN_TASKS {
            let fires_before = self.watchdog_fired_total();
            let token = self.arm_watchdog(wd_budget);

            let (poll_result, extra_work) = std::future::poll_fn(|cx| {
                if stale.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    if !self.runtime.shared_isolate().borrow().is_wedged() {
                        self.runtime.revive();
                    }
                    unwound_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let poll_t0 = std::time::Instant::now();
                let bridged = self.runtime.with_scope(|scope| {
                    let b = diting_webidl::webidl::worker_runtime::poll_realm_worker_bridges(scope);
                    let rt = diting_webidl::flush_pending_async_rt(scope);
                    b + rt
                });
                let worker_csp_vs = self.worker_supervisor.drain_creator_csp_violations();
                let csp_count = worker_csp_vs.len();
                if csp_count > 0 {
                    {
                        let state = self.state.borrow();
                        let mut csp = state.csp.borrow_mut();
                        for v in worker_csp_vs {
                            csp.push_violation(v);
                        }
                    }
                    self.flush_csp_violations(None, 0, 0);
                }
                let poll_res = self.runtime.poll_event_loop(cx);
                self.v8_active_ns
                    .set(self.v8_active_ns.get() + poll_t0.elapsed().as_nanos() as u64);
                let has_local_csp = self.state.borrow().csp.borrow().has_pending_violations();
                if has_local_csp {
                    self.flush_csp_violations(None, 0, 0);
                }
                if self.runtime.is_shared_isolate()
                    && !self
                        .watchdog_wedge
                        .load(std::sync::atomic::Ordering::SeqCst)
                    && !self.runtime.shared_isolate().borrow().is_wedged()
                {
                    let was_terminated =
                        matches!(&poll_res, Err(diting_runtime::LoopError::Terminated));
                    let was_stale = stale.swap(false, std::sync::atomic::Ordering::SeqCst);
                    if was_terminated || was_stale {
                        self.runtime.revive();
                        unwound_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                std::task::Poll::Ready((poll_res, bridged > 0 || csp_count > 0 || has_local_csp))
            })
            .await;

            let wd_fired = self.disarm_watchdog(token);
            if wd_fired || self.watchdog_fired_total() > fires_before {
                outcome = Err(format!(
                    "JS_TIMEOUT: event-loop turn exceeded {}ms limit",
                    wd_budget.as_millis()
                ));
                break;
            }
            let step_work = match poll_result {
                Ok(activity) => activity.delivered || extra_work,
                Err(diting_runtime::LoopError::Terminated) => {
                    outcome = Err(format!(
                        "JS_TIMEOUT: event-loop turn exceeded {}ms limit",
                        wd_budget.as_millis()
                    ));
                    break;
                }
                Err(e) => {
                    outcome = Err(format!("Event loop error: {e}"));
                    break;
                }
            };
            if step_work {
                any_work = true;
            }
            outcome = Ok(any_work);
            if !step_work
                || step + 1 >= MAX_REACTIVE_TURN_TASKS
                || self.next_timer_delay_ms() != Some(0)
            {
                break;
            }
        }

        drop(turn_guard);
        self.set_host_wait(false);
        self.sync_external_memory();
        outcome
    }

    /// Drain the active realm's explicit V8 microtask queue bounded by `timeout`.
    pub fn drain_microtasks(&mut self, timeout: std::time::Duration) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        });
        if self.disarm_watchdog(token) {
            return Err("JS_TIMEOUT: microtask checkpoint timed out".to_string());
        }
        Ok(())
    }

    /// Advance the live CSS animation/transition clock on a compositor frame,
    /// returning `true` while any tracked CSS `@keyframes` animation or CSS
    /// transition is actively running.
    pub fn sync_live_css_animations(&mut self) -> bool {
        let now_wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0);
        let (active, best_elapsed) = self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let Some(state) = diting_webidl::global_priv_get(scope, global, b"diting#g:anim_state")
                .and_then(|v| v8::Local::<v8::Array>::try_from(v).ok())
            else {
                return (false, None);
            };
            let tracked = state
                .get_index(scope, 0)
                .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok());
            let trans_tracked = state
                .get_index(scope, 29)
                .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok());
            let anim_n = tracked.as_ref().map_or(0, |m| m.size());
            let trans_n = trans_tracked.as_ref().map_or(0, |m| m.size());
            if anim_n == 0 && trans_n == 0 {
                return (false, None);
            }
            let prop_f64 = |s: &mut v8::PinScope<'_, '_>, o: v8::Local<'_, v8::Object>, k: &str| {
                let key = v8::String::new(s, k)?;
                o.get(s, key.into()).and_then(|v| v.number_value(s))
            };
            let mut best: Option<f64> = None;
            let mut any_running = false;
            if let Some(tracked) = tracked {
                let flat = tracked.as_array(scope);
                let pairs = flat.length() / 2;
                let pk = v8::String::new(scope, "paused");
                for i in 0..pairs {
                    let Some(entry) = flat
                        .get_index(scope, i * 2 + 1)
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    if pk
                        .and_then(|k| entry.get(scope, k.into()))
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        continue;
                    }
                    any_running = true;
                    let sw = prop_f64(scope, entry, "startWall").unwrap_or(now_wall);
                    let se = prop_f64(scope, entry, "startElapsed").unwrap_or(0.0);
                    let el_t = ((now_wall - sw) / 1000.0 + se).max(0.0);
                    best = Some(best.map_or(el_t, |cur| cur.max(el_t)));
                }
            }
            if best.is_none()
                && let Some(trans_tracked) = trans_tracked
                && trans_n > 0
            {
                any_running = true;
                let flat = trans_tracked.as_array(scope);
                let pairs = flat.length() / 2;
                let tk = v8::String::new(scope, "timers");
                for i in 0..pairs {
                    let Some(tr) = flat
                        .get_index(scope, i * 2 + 1)
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let Some(timers) = tk
                        .and_then(|k| tr.get(scope, k.into()))
                        .and_then(|v| v8::Local::<v8::Map>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let tflat = timers.as_array(scope);
                    let tpairs = tflat.length() / 2;
                    for j in 0..tpairs {
                        let Some(t) = tflat
                            .get_index(scope, j * 2 + 1)
                            .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        else {
                            continue;
                        };
                        if let Some(sw) = prop_f64(scope, t, "startWall") {
                            let el_t = ((now_wall - sw) / 1000.0).max(0.0);
                            best = Some(best.map_or(el_t, |cur| cur.min(el_t)));
                        }
                    }
                }
                if best.is_none() {
                    best = Some(0.0);
                }
            }
            (any_running || trans_n > 0, best)
        });
        #[cfg(feature = "screenshot")]
        {
            let valid = best_elapsed.filter(|v| v.is_finite() && *v >= 0.0);
            let gs = self.state.borrow();
            if gs.live_css_time.get() != valid {
                gs.live_css_time.set(valid);
                gs.drop_paint_only();
            }
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = best_elapsed;
        active || self.state.borrow().has_css_transitions.get()
    }

    pub async fn run_event_loop_bounded(&mut self, budget_ms: u64) -> Result<(), String> {
        self.run_event_loop_bounded_with_task_watchdog(
            budget_ms,
            std::time::Duration::from_millis(self.pump_task_watchdog_ms()),
        )
        .await
    }

    /// The busy-freeze (#66) variant of [`Self::run_event_loop_bounded`]: a
    /// ~`budget_ms` burst that throttles a hot realm WITHOUT cutting its
    /// tasks. It used to cap the burst with a symmetric-headroom watchdog
    /// (budget + budget): the macrotask drain ran every queued task in one
    /// JS turn, so a 50ms burst could otherwise pin the thread for the whole
    /// 5s patience (#224's doudian livelock measured ~100% duty while
    /// "frozen") — but that watchdog beheaded whatever task was running every
    /// burst, a thousand times a session on x.com, stranding page state half
    /// set (the #100 poisoning) and severing fetch continuations. Now the
    /// drain yields a loop pass after every task for the burst's length (the
    /// task-boundary hook the eval wait uses), so the tokio budget ends the
    /// burst at the next boundary, and only a single task running past the
    /// pump family's minute-scale spin fence is cut. A Navigate/SetContent
    /// rebuilds the realm and unfreezes as before.
    pub async fn run_event_loop_bounded_throttled(&mut self, budget_ms: u64) -> Result<(), String> {
        self.run_event_loop_bounded_with_task_watchdog(
            budget_ms,
            std::time::Duration::from_millis(self.pump_task_watchdog_ms()),
        )
        .await
    }

    pub(super) async fn run_event_loop_bounded_with_task_watchdog(
        &mut self,
        budget_ms: u64,
        task_budget: std::time::Duration,
    ) -> Result<(), String> {
        if budget_ms == 0 {
            return self.run_event_loop().await;
        }
        let budget = std::time::Duration::from_millis(budget_ms);
        // Plain and throttled pumps share the #224/#100 pump watchdog: the
        // deadline is pushed at every event-loop pass, so it bounds ONE
        // synchronous task rather than the whole initialization window. The
        // host-wait flag makes the macrotask drain yield after each task,
        // which is what makes those passes true task boundaries here.
        self.set_host_wait(true);
        let token = self.arm_watchdog_pump(task_budget);
        let started = std::time::Instant::now();
        let result = {
            let mut heartbeat = |_rt: &mut Self| {
                token.push_deadline(task_budget);
                started.elapsed() >= budget
            };
            tokio::time::timeout(budget, self.run_event_loop_checked(Some(&mut heartbeat))).await
        };
        // Disarm BEFORE resetting host-wait: if the watchdog fired, `disarm_watchdog`
        // calls `revive()` so `set_host_wait(false)` executes instead of silently
        // failing against a still-set V8 termination flag.
        self.disarm_watchdog(token);
        self.set_host_wait(false);
        match result {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) if e.contains("execution terminated") => Ok(()),
            Ok(Err(e)) => Err(e),
            // tokio idle-timeout is the normal "settled" exit, not an error.
            Err(_) => Ok(()),
        }
    }

    /// Drive the event loop until it goes idle (no pending ops, tasks, or
    /// timers), capped at `max_ms`. Returns `true` if the loop actually went
    /// idle within the budget — `false` means work was still in flight (a
    /// long fetch, an interval timer, or a synchronous overrun terminated by
    /// the watchdog). Unlike [`Self::run_event_loop_bounded`], the caller can
    /// tell "settled" from "still busy", which is what click/transition flows
    /// need: a client-side route change is only done when the flight fetch,
    /// parse, render, and pushState have all drained.
    pub async fn run_event_loop_until_idle(&mut self, max_ms: u64) -> bool {
        let budget = std::time::Duration::from_millis(max_ms);
        // Same task-boundary discipline as run_event_loop_bounded: the idle
        // pump calls this with short slices, and short fences terminated
        // legitimate multi-second React commits mid-flight (#100). The watchdog
        // is re-armed at every pass instead of measuring the whole window.
        let task_budget = std::time::Duration::from_millis(self.pump_task_watchdog_ms());
        self.set_host_wait(true);
        let token = self.arm_watchdog_pump(task_budget);
        let started = std::time::Instant::now();
        let result = {
            let mut heartbeat = |_rt: &mut Self| {
                token.push_deadline(task_budget);
                started.elapsed() >= budget
            };
            tokio::time::timeout(budget, self.run_event_loop_checked(Some(&mut heartbeat))).await
        };
        let fired = self.disarm_watchdog(token);
        self.set_host_wait(false);
        matches!(result, Ok(Ok(false))) && !fired
    }

    /// Pump the event loop until `done_check` returns true (e.g. an IIFE
    /// has written its result sentinel), or `max_total_ms` elapses.
    ///
    /// Why this exists: `run_event_loop(default)` only returns when there is
    /// no pending work. Page JS routinely schedules long setTimeouts
    /// (IntersectionObserver re-fires at 7s, requestIdleCallback, etc.) that
    /// the caller does not care about. With the plain timeout we waited 5s
    /// even when the IIFE we cared about resolved in <1ms — the click flow
    /// added ~7s per click because Puppeteer's `isIntersectingViewport`
    /// disconnects its observer in the callback, but our scheduled
    /// re-fires keep the event loop "busy" until they all fire.
    pub async fn resolve_promises_until<F>(&mut self, mut done_check: F, max_total_ms: u64) -> bool
    where
        F: FnMut(&mut Self) -> bool,
    {
        let start = tokio::time::Instant::now();
        let deadline = start + tokio::time::Duration::from_millis(max_total_ms);
        let mut tick_ms: u64 = 1;
        // A synchronous page wall is never cut short for the wait's sake: a
        // terminate mid-task strands whatever the page set without a
        // `finally` (react-dom's executionContext bits, #100), poisoning the
        // realm for good — Chrome runs the task to completion and so do we.
        // (The #63 eval patience watchdog did behead such walls at 500ms;
        // retired.) The only cut is this whole-wait backstop, for a true
        // spin; on fire, exit early (disarm cancels the termination so the
        // isolate stays usable).
        let wd = self.arm_watchdog(std::time::Duration::from_millis(max_total_ms + 500));
        // What the patience bought was latency, and the latency has a
        // different cause: the macrotask drain runs every queued task in one
        // JS turn, so a result the awaited task settled was only seen after
        // the page's NEXT wall too (a 100ms promise behind 1.2s walls read
        // 2.4s). While a host waits, the drain yields a real loop pass after
        // each task (Chrome's task boundary), and every pass below checks
        // the result — one wall, not two.
        self.set_host_wait(true);
        // False on deadline/watchdog: the caller must not read a result slot
        // the script never assigned (that's how a timeout used to become a
        // silent `null`).
        let mut settled = false;
        loop {
            if done_check(self) {
                settled = true;
                break;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            // Pump for a short slice, checking the predicate after every
            // loop pass. If the loop returns idle in <tick_ms we check it
            // again here. #50: the checked loop shares run_event_loop's entry
            // heal, clearing a terminate flag left on a parked isolate.
            let ran = tokio::time::timeout(
                tokio::time::Duration::from_millis(tick_ms),
                self.run_event_loop_checked(Some(&mut done_check)),
            )
            .await;
            if matches!(ran, Ok(Ok(true))) {
                settled = true;
                break;
            }
            if wd.fired() {
                break;
            }
            // When the event loop returned idle immediately (no pending timers
            // or ops) without satisfying `done_check`, `timeout()` never slept.
            // Sleep `tick_ms` (clamped to remaining budget) so an unsettled
            // promise never busy-spins at 100% CPU.
            if matches!(ran, Ok(Ok(false))) {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                tokio::time::sleep(left.min(tokio::time::Duration::from_millis(tick_ms))).await;
            }
            // Backoff so a hung promise doesn't burn CPU. Caps at 50ms;
            // worst case we miss the result by <50ms.
            if tick_ms < 50 {
                tick_ms = (tick_ms * 2).min(50);
            }
        }
        if self.disarm_watchdog(wd) {
            tracing::warn!("promise wait terminated by watchdog (sync spin in event loop)");
        }
        self.set_host_wait(false);
        settled
    }

    /// Clear leaked `host_wait` state if an async pump was cancelled mid-await
    /// (e.g. `tokio::select!` command arrival). Zero JS cost when already off.
    pub fn clear_host_wait(&mut self) {
        if self.host_wait_active.get() {
            self.set_host_wait(false);
        }
    }

    /// Ask the macrotask drain to (or no longer) yield a loop pass between
    /// tasks (`timer_belt_d1n`): while a host waits on a result, and while a
    /// throttled burst needs to end at a task boundary.
    fn set_host_wait(&mut self, on: bool) {
        self.host_wait_active.set(on);
        self.runtime.set_mt_host_wait(on);
    }
}

#[cfg(test)]
mod reactive_pump_tests {
    use super::super::JsRuntime;
    use std::time::Duration;

    #[tokio::test(flavor = "current_thread")]
    async fn pump_due_event_loop_once_runs_timers_and_bounds_spin_with_js_timeout() {
        let mut rt = JsRuntime::new();
        rt.set_pump_task_watchdog_ms_strict(50);
        assert_eq!(rt.pump_task_watchdog_ms(), 50);

        rt.execute_script(
            "<timer>",
            "globalThis.__fired = 0; setTimeout(() => { globalThis.__fired++; }, 25);",
        )
        .unwrap();
        assert!(rt.next_timer_delay_ms().is_some());

        tokio::time::sleep(Duration::from_millis(40)).await;
        let did_work = rt
            .pump_due_event_loop_once(Duration::from_millis(100))
            .await
            .expect("due timer turn should succeed");
        assert!(did_work);
        assert_eq!(
            rt.evaluate("globalThis.__fired").unwrap().as_f64(),
            Some(1.0)
        );

        // Now schedule a spinning timer callback and confirm pump_due_event_loop_once returns JS_TIMEOUT.
        rt.execute_script("<spin>", "setTimeout(() => { while (true) {} }, 0);")
            .unwrap();
        let err = rt
            .pump_due_event_loop_once(Duration::from_millis(60))
            .await
            .expect_err("spinning timer must return JS_TIMEOUT");
        assert!(err.contains("JS_TIMEOUT"), "got: {err}");
        assert!(!rt.sync_live_css_animations());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pump_due_event_loop_once_gives_each_callback_its_own_watchdog() {
        let mut rt = JsRuntime::new();
        rt.set_pump_task_watchdog_ms_strict(50);

        // Two independent timers each taking ~30ms (60ms total > 50ms budget)
        // must BOTH succeed because each callback gets a fresh 50ms watchdog.
        rt.execute_script(
            "<two-timers>",
            r#"
            globalThis.__done = [];
            function busy(ms) {
                const end = Date.now() + ms;
                while (Date.now() < end) {}
            }
            setTimeout(() => { busy(30); globalThis.__done.push(1); }, 0);
            setTimeout(() => { busy(30); globalThis.__done.push(2); }, 0);
            "#,
        )
        .unwrap();

        tokio::time::sleep(Duration::from_millis(5)).await;
        let did_work = rt
            .pump_due_event_loop_once(Duration::from_millis(50))
            .await
            .expect("two independent 30ms timers under 50ms per-callback watchdog must succeed");
        assert!(did_work);
        assert_eq!(
            rt.evaluate("JSON.stringify(globalThis.__done)").unwrap(),
            serde_json::json!("[1,2]")
        );

        // One single callback spinning > 50ms must still fail fast with JS_TIMEOUT.
        rt.execute_script(
            "<single-overrun>",
            "setTimeout(() => { const end = Date.now() + 250; while (Date.now() < end) {} }, 0);",
        )
        .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let err = rt
            .pump_due_event_loop_once(Duration::from_millis(50))
            .await
            .expect_err("single >50ms callback must fail with JS_TIMEOUT");
        assert!(err.contains("JS_TIMEOUT"), "got: {err}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pump_due_event_loop_once_coalesces_overdue_set_interval() {
        let mut rt = JsRuntime::new();
        rt.set_pump_task_watchdog_ms_strict(50);

        // A 20ms interval whose callback takes 25ms (> 20ms period) delayed by 100ms
        // must fire ONCE per reactive turn (no catch-up storm).
        rt.execute_script(
            "<overdue-interval>",
            r#"
            globalThis.__ivCount = 0;
            globalThis.__ivId = setInterval(() => {
                globalThis.__ivCount++;
                const end = Date.now() + 25;
                while (Date.now() < end) {}
            }, 20);
            "#,
        )
        .unwrap();

        tokio::time::sleep(Duration::from_millis(100)).await;
        let did_work = rt
            .pump_due_event_loop_once(Duration::from_millis(50))
            .await
            .expect("coalesced interval tick must succeed within 50ms");
        assert!(did_work);
        assert_eq!(
            rt.evaluate("globalThis.__ivCount").unwrap().as_f64(),
            Some(1.0),
            "overdue setInterval must fire exactly once per pump_due_event_loop_once"
        );
        // Next interval tick must be pushed forward (~20ms), not immediately 0ms overdue.
        assert!(
            rt.next_timer_delay_ms().is_some_and(|d| d >= 5),
            "coalesced interval next delay should be in the future, got {:?}",
            rt.next_timer_delay_ms()
        );

        // After another interval period elapses, it still fires cleanly once more.
        tokio::time::sleep(Duration::from_millis(30)).await;
        let did_work2 = rt
            .pump_due_event_loop_once(Duration::from_millis(50))
            .await
            .expect("second interval tick must succeed");
        assert!(did_work2);
        assert_eq!(
            rt.evaluate("globalThis.__ivCount").unwrap().as_f64(),
            Some(2.0)
        );
        rt.execute_script("<clear>", "clearInterval(globalThis.__ivId);")
            .unwrap();
    }

    #[test]
    fn canvas2d_fill_clear_rect_and_dirty_gen_flush_skip() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><canvas id='c' width='16' height='12'></canvas></body></html>",
        ));

        // Wrap `_OPS.op_canvas_store` to count actual host store invocations.
        rt.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let Some(ops) = diting_webidl::ops_obj(scope, g) else {
                panic!("_OPS must exist");
            };
            let key = v8::String::new(scope, "__storeCalls").unwrap();
            let zero = v8::Integer::new(scope, 0);
            let _ = g.set(scope, key.into(), zero.into());
            let spy = v8::Function::new(
                scope,
                |scope: &mut v8::PinScope<'_, '_>,
                 _args: v8::FunctionCallbackArguments<'_>,
                 mut rv: v8::ReturnValue<'_>| {
                    let g = scope.get_current_context().global(scope);
                    let k = v8::String::new(scope, "__storeCalls").unwrap();
                    let prev = g
                        .get(scope, k.into())
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    let next = v8::Integer::new(scope, prev + 1);
                    let _ = g.set(scope, k.into(), next.into());
                    rv.set_bool(true);
                },
            )
            .unwrap();
            let op_k = v8::String::new(scope, "op_canvas_store").unwrap();
            let _ = ops.set(scope, op_k.into(), spy.into());
        });

        rt.execute_script(
            "<c2d>",
            r#"
            const c = document.getElementById('c');
            const ctx = c.getContext('2d');
            globalThis.__c = c;
            globalThis.__ctx = ctx;

            // Clipped opaque fillRect extending beyond negative & positive bounds.
            ctx.fillStyle = 'rgb(20, 40, 60)';
            ctx.fillRect(-4, -2, 12, 8); // clips to x:[0,8), y:[0,6)

            // Partial alpha fillRect overlapping x:[4,10), y:[2,8)
            ctx.globalAlpha = 0.5;
            ctx.fillStyle = 'rgb(200, 100, 20)';
            ctx.fillRect(4, 2, 6, 6);
            ctx.globalAlpha = 1.0;

            // clearRect punching a hole at x:[5,7), y:[3,5)
            ctx.clearRect(5, 3, 2, 2);

            const px = (x, y) => Array.from(ctx.getImageData(x, y, 1, 1).data);
            globalThis.__pOpaque = px(1, 1);
            globalThis.__pBlend = px(4, 2);
            globalThis.__pCleared = px(5, 3);
            globalThis.__pOutside = px(14, 10);
            "#,
        )
        .unwrap();

        assert_eq!(
            rt.evaluate("JSON.stringify(globalThis.__pOpaque)").unwrap(),
            serde_json::json!("[20,40,60,255]")
        );
        // Blend of rgb(200,100,20,255) at alpha 0.5 over rgb(20,40,60,255) = [110, 70, 40, 255]
        assert_eq!(
            rt.evaluate("JSON.stringify(globalThis.__pBlend)").unwrap(),
            serde_json::json!("[110,70,40,255]")
        );
        assert_eq!(
            rt.evaluate("JSON.stringify(globalThis.__pCleared)")
                .unwrap(),
            serde_json::json!("[0,0,0,0]")
        );
        assert_eq!(
            rt.evaluate("JSON.stringify(globalThis.__pOutside)")
                .unwrap(),
            serde_json::json!("[0,0,0,0]")
        );

        // First flush stores the drawn canvas.
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(1.0));

        // Repeated idle flushes skip op_canvas_store completely.
        rt.flush_canvas_bitmaps();
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(1.0));

        // Zero-alpha fillRect is a no-op and must not mark the canvas dirty.
        rt.execute_script(
            "<noop-draw>",
            "__ctx.fillStyle = 'rgba(255,0,0,0)'; __ctx.fillRect(0, 0, 16, 12);",
        )
        .unwrap();
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(1.0));

        // Real draw bumps dirtyGen -> flushes once, then skips again when idle.
        rt.execute_script(
            "<real-draw>",
            "__ctx.fillStyle = '#ff0000'; __ctx.fillRect(0, 0, 4, 4);",
        )
        .unwrap();
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(2.0));
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(2.0));

        // Resize resets state with dirtyGen=1, flushedGen=0 -> flushes once, then skips.
        rt.execute_script("<resize>", "__c.width = 20;").unwrap();
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(3.0));
        rt.flush_canvas_bitmaps();
        assert_eq!(rt.evaluate("__storeCalls").unwrap().as_f64(), Some(3.0));
    }
}
