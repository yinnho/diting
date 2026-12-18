//! Expression evaluation on a live realm.
//!
//! `evaluate` runs one expression and returns JSON. `evaluate_with_timeout`
//! bounds that with the V8 watchdog. `v8_to_json` is the shared conversion
//! the remote-object path also uses.

/// Snapshot of JS runtime readiness signals owned by `diting_js`, keeping
/// internal realm globals (`__diting_settle_quiet`, `__MT_STATE`,
/// `__diting_inflightIframes`) encapsulated inside the engine runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeReadiness {
    pub pending_module: bool,
    pub quiet_within_window: bool,
    pub delayed_oneshot: bool,
    pub pending_iframe_loads: bool,
    pub intervals_only: bool,
}

/// Snapshot of JS timer-wheel deadline and `document.readyState` for Moli-style
/// `domstable` and `networkidle` observation loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettleTimerProbe {
    pub ms_to_next_timeout: Option<u64>,
    pub has_any_timer: bool,
    pub completely_quiet: bool,
    /// `0` = `"loading"`, `1` = `"interactive"`, `2` = `"complete"`.
    pub ready_state_stage: u8,
}

impl Default for SettleTimerProbe {
    fn default() -> Self {
        Self {
            ms_to_next_timeout: None,
            has_any_timer: false,
            completely_quiet: true,
            ready_state_stage: 2,
        }
    }
}

impl super::JsRuntime {
    /// Whether the page has nothing that could fire inside the next
    /// `window_ms` (see `__diting_settle_quiet`). Any failure reads as "not
    /// quiet" so the settle loop keeps its full budget.
    pub fn settle_quiet(&mut self, window_ms: u64) -> bool {
        if self.worker_supervisor.has_active_work() {
            return false;
        }
        self.recover_heap_limit();
        self.runtime.settle_quiet(window_ms)
    }

    /// Whether any `<iframe>` subdocument navigation or script phase is still
    /// in flight (`__diting_inflightIframes > 0`).
    pub fn has_pending_iframe_loads(&mut self) -> bool {
        self.runtime.has_pending_iframe_loads()
    }

    /// Probe the JS timer-wheel (`armedIn`, `heap`), macrotask/fetch quiescence,
    /// and `document.readyState` in one native call for `wait_dom_stable` and
    /// `wait_network_idle`.
    pub fn probe_settle_timers(&mut self) -> SettleTimerProbe {
        let worker_active = self.worker_supervisor.has_active_work();
        self.recover_heap_limit();
        let snap = self.runtime.probe_settle_state(0);
        let stage = snap.ready_state_stage.min(2);
        let has_any_timer = snap.heap_len > 0;
        let completely_quiet = !worker_active && snap.quiet_now && snap.heap_len == 0;
        let ms_to_next_timeout = if has_any_timer {
            snap.armed_in_ms
                .filter(|a| a.is_finite())
                .map(|a| a.floor().clamp(0.0, 600_000.0) as u64)
        } else {
            None
        };
        SettleTimerProbe {
            ms_to_next_timeout,
            has_any_timer,
            completely_quiet,
            ready_state_stage: stage,
        }
    }

    /// Collect all JS-realm readiness signals in a single native call.
    pub fn probe_runtime_readiness(
        &mut self,
        soon_window_ms: u64,
        delayed_max_ms: u64,
    ) -> RuntimeReadiness {
        let pending_module = self.has_pending_module_load() || self.has_pending_dynamic_scripts();
        self.recover_heap_limit();
        let snap = self.runtime.probe_settle_state(soon_window_ms);
        let worker_active = self.worker_supervisor.has_active_work();
        let delayed_oneshot = snap.heap_len > 0
            && snap.heap_len <= 4
            && snap.intervals == 0
            && snap
                .armed_in_ms
                .is_some_and(|a| !a.is_nan() && a <= delayed_max_ms as f64);
        let intervals_only = !worker_active
            && !snap.quiet_within_window
            && !snap.pending_iframe_loads
            && snap.inflight_fetches == 0
            && snap.mt_depth == 0.0
            && !snap.mt_armed
            && snap.mt_qlen == 0
            && snap.intervals > 0
            && snap.heap_len <= snap.intervals;
        RuntimeReadiness {
            pending_module,
            quiet_within_window: !worker_active && snap.quiet_within_window,
            delayed_oneshot,
            pending_iframe_loads: snap.pending_iframe_loads,
            intervals_only,
        }
    }

    pub fn evaluate(&mut self, expression: &str) -> Result<serde_json::Value, String> {
        self.recover_heap_limit();
        let wrapped = Self::wrap_expression(expression);
        let result = self.execute_script_retry_terminated("<eval>", wrapped)?;
        self.v8_to_json(result)
    }

    pub fn evaluate_with_timeout(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        if timeout.is_zero() {
            return self.evaluate(expression);
        }
        self.heal_before_entry();
        let wrapped = Self::wrap_expression(expression);
        let token = self.arm_watchdog(timeout);
        let result = self.runtime.execute_script("<eval>", &wrapped);
        let fired = self.disarm_watchdog(token);
        match result {
            Ok(v) if !fired => self.v8_to_json(v),
            Ok(_) => Err("eval timed out".to_string()),
            Err(e) => {
                let msg = e.to_string();
                if fired || msg.contains("execution terminated") {
                    Err("eval timed out".to_string())
                } else {
                    Err(format!("JS error: {}", msg))
                }
            }
        }
    }

    pub(super) fn v8_to_json(
        &mut self,
        result: v8::Global<v8::Value>,
    ) -> Result<serde_json::Value, String> {
        self.runtime.with_scope(|scope| {
            let local = v8::Local::new(scope, result);

            if local.is_undefined() || local.is_null() {
                return Ok(serde_json::Value::Null);
            }
            if local.is_boolean() {
                return Ok(serde_json::Value::Bool(local.boolean_value(scope)));
            }
            if local.is_number() {
                let n = local.number_value(scope).unwrap_or(0.0);
                return Ok(serde_json::json!(n));
            }
            if local.is_string() {
                let s = local.to_rust_string_lossy(scope);
                return Ok(serde_json::Value::String(s));
            }

            let global = scope.get_current_context().global(scope);
            let json_obj_str = v8::String::new(scope, "JSON").unwrap();
            if let Some(json_obj) = global.get(scope, json_obj_str.into()) {
                if let Some(json_obj) = json_obj.to_object(scope) {
                    let stringify_str = v8::String::new(scope, "stringify").unwrap();
                    if let Some(stringify_fn) = json_obj.get(scope, stringify_str.into()) {
                        if let Ok(stringify_fn) = v8::Local::<v8::Function>::try_from(stringify_fn)
                        {
                            let args = [local];
                            if let Some(result) = stringify_fn.call(scope, json_obj.into(), &args) {
                                let json_str = result.to_rust_string_lossy(scope);
                                if let Ok(val) = serde_json::from_str(&json_str) {
                                    return Ok(val);
                                }
                            }
                        }
                    }
                }
            }

            let s = local.to_rust_string_lossy(scope);
            Ok(serde_json::Value::String(s))
        })
    }
}
