//! Native WebIDL helper methods bridged onto [`diting_runtime::Vm`].
//!
//! Keeps timer-wheel, macrotask, settle-readiness, and iframe-load probes in
//! `diting_webidl` so `diting_runtime` remains a pure V8 substrate.

use diting_runtime::Vm;

/// Native snapshot of timer-wheel, macrotask, fetch, iframe, and `readyState`
/// signals for settle/readiness polling with zero JS script compilation.
#[derive(Clone, Copy, Debug)]
pub struct SettleStateSnapshot {
    /// `0` = `"loading"`, `1` = `"interactive"`, `2` = `"complete"`.
    pub ready_state_stage: u8,
    pub quiet_now: bool,
    pub quiet_within_window: bool,
    pub heap_len: u32,
    pub intervals: u32,
    pub armed_in_ms: Option<f64>,
    pub pending_iframe_loads: bool,
    pub inflight_fetches: u64,
    pub mt_depth: f64,
    pub mt_armed: bool,
    pub mt_qlen: u32,
}

/// Web-platform extension methods on [`diting_runtime::Vm`].
pub trait VmWebidlExt {
    fn set_mt_host_wait(&mut self, on: bool);
    fn set_timer_background(&mut self, level: u8);
    fn recover_mt_termination(&mut self);
    fn is_event_loop_stalled(&mut self) -> bool;
    fn mt_dump(&mut self) -> Option<String>;
    fn macrotask_backlog(&mut self) -> u64;
    fn inflight_fetches(&mut self) -> u64;
    fn settle_quiet(&mut self, window_ms: u64) -> bool;
    fn has_pending_iframe_loads(&mut self) -> bool;
    fn has_pending_parser_subresources(&mut self) -> bool;
    fn live_iframe_context_count(&mut self) -> usize;
    fn probe_settle_state(&mut self, soon_window_ms: u64) -> SettleStateSnapshot;
}

impl VmWebidlExt for Vm {
    fn set_mt_host_wait(&mut self, on: bool) {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::perf::timer_belt::set_mt_host_wait_native(scope, global, on);
        });
    }

    fn set_timer_background(&mut self, level: u8) {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            crate::webidl::perf::timer_belt::set_timer_background_native(tc, global, level);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    fn recover_mt_termination(&mut self) {
        self.with_active_js_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            crate::webidl::perf::timer_belt::recover_mt_termination_native(tc, global);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    fn is_event_loop_stalled(&mut self) -> bool {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let stalled = crate::webidl::perf::timer_belt::is_event_loop_stalled_native(tc, global);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return false;
            }
            stalled
        })
    }

    fn mt_dump(&mut self) -> Option<String> {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let out = crate::webidl::perf::timer_belt::mt_dump_native(tc, global);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            out
        })
    }

    fn macrotask_backlog(&mut self) -> u64 {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::perf::timer_belt::macrotask_backlog_native(scope, global)
        })
    }

    fn inflight_fetches(&mut self) -> u64 {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::core::async_shims::inflight_fetches_native(scope, global)
        })
    }

    fn settle_quiet(&mut self, window_ms: u64) -> bool {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let q =
                crate::webidl::core::async_shims::settle_quiet_native(tc, global, window_ms as f64);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return false;
            }
            q
        })
    }

    fn has_pending_iframe_loads(&mut self) -> bool {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::core::async_shims::pending_iframe_loads_native(scope, global)
        })
    }

    fn has_pending_parser_subresources(&mut self) -> bool {
        self.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::core::async_shims::pending_parser_subresources_native(scope, global)
        })
    }

    fn live_iframe_context_count(&mut self) -> usize {
        self.with_scope(|scope| crate::webidl::iframe::iframe_context::live_context_count(scope))
    }

    fn probe_settle_state(&mut self, soon_window_ms: u64) -> SettleStateSnapshot {
        self.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let snap = crate::webidl::core::async_shims::probe_settle_state_native(
                tc,
                global,
                soon_window_ms as f64,
            );
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            snap
        })
    }
}
