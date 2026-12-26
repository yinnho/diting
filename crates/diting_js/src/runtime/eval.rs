//! Expression evaluation on a live realm.
//!
//! `evaluate` runs one expression and returns JSON. `evaluate_with_timeout`
//! bounds that with the V8 watchdog. `v8_to_json` is the shared conversion
//! the remote-object path also uses.

use diting_webidl::VmWebidlExt;

fn read_location_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let origin = v8::String::new(tc, "location")
        .and_then(|k| global.get(tc, k.into()))
        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
        .and_then(|loc| {
            let ok = v8::String::new(tc, "origin")?;
            loc.get(tc, ok.into()).filter(|v| v.is_string())
        })
        .map(|v| v.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    origin
}

fn read_storage_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    prop: &str,
) -> std::collections::HashMap<String, String> {
    v8::tc_scope!(let tc, scope);
    let mut store = std::collections::HashMap::new();
    let Some(storage) = v8::String::new(tc, prop)
        .and_then(|k| global.get(tc, k.into()))
        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return store;
    };
    let len = v8::String::new(tc, "length")
        .and_then(|k| storage.get(tc, k.into()))
        .and_then(|v| v.uint32_value(tc))
        .unwrap_or(0);
    if tc.has_caught() {
        tc.reset();
        return store;
    }
    if len == 0 {
        return store;
    }
    store.reserve(len as usize);
    if let (Some(key_fn), Some(get_fn)) = (
        v8::String::new(tc, "key")
            .and_then(|k| storage.get(tc, k.into()))
            .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok()),
        v8::String::new(tc, "getItem")
            .and_then(|k| storage.get(tc, k.into()))
            .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok()),
    ) {
        for i in 0..len {
            let iv: v8::Local<v8::Value> = v8::Integer::new_from_unsigned(tc, i).into();
            let Some(kv) = key_fn
                .call(tc, storage.into(), &[iv])
                .filter(|v| v.is_string())
            else {
                if tc.has_caught() {
                    tc.reset();
                }
                continue;
            };
            if let Some(vv) = get_fn
                .call(tc, storage.into(), &[kv])
                .filter(|v| v.is_string())
            {
                store.insert(kv.to_rust_string_lossy(tc), vv.to_rust_string_lossy(tc));
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
    store
}

fn write_storage_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    prop: &str,
    entries: &std::collections::HashMap<String, String>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(storage) = v8::String::new(tc, prop)
        .and_then(|k| global.get(tc, k.into()))
        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let Some(set_fn) = v8::String::new(tc, "setItem")
        .and_then(|k| storage.get(tc, k.into()))
        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    for (k, v) in entries {
        if let (Some(kv), Some(vv)) = (v8::String::new(tc, k), v8::String::new(tc, v)) {
            let _ = set_fn.call(tc, storage.into(), &[kv.into(), vv.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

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

    /// Whether any parser-discovered load-delaying image subresource (`<img>`,
    /// `<input type="image">`, `<svg><image>`) is still in flight.
    pub fn has_pending_parser_subresources(&mut self) -> bool {
        self.runtime.has_pending_parser_subresources()
    }

    /// Number of live per-iframe child `v8::Context` instances in this realm.
    #[cfg(test)]
    pub(crate) fn live_iframe_context_count(&mut self) -> usize {
        self.runtime.live_iframe_context_count()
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
        self.evaluate_inner(expression, false)
    }

    /// Host-privileged variant of [`Self::evaluate`] for trusted internal
    /// CDP/MCP bridge scripts only (never untrusted user/page expressions).
    pub fn evaluate_privileged(&mut self, expression: &str) -> Result<serde_json::Value, String> {
        self.evaluate_inner(expression, true)
    }

    fn evaluate_inner(
        &mut self,
        expression: &str,
        privileged: bool,
    ) -> Result<serde_json::Value, String> {
        self.recover_heap_limit();
        let run_eval = |rt: &mut crate::runtime::SerializedDropRuntime| {
            rt.with_active_scope(|scope| {
                let f = || {
                    super::remote_inspect::eval_script_native(
                        scope,
                        expression,
                        super::EvalInput::Forgiving,
                    )
                };
                if privileged {
                    diting_runtime::vm::with_cdp_bridge_privileged(f)
                } else {
                    diting_runtime::vm::without_cdp_bridge_privileged(f)
                }
            })
        };
        let exec = run_eval(&mut self.runtime);
        let exec = match exec {
            super::remote_inspect::NativeExecOutcome::Terminated => {
                tracing::warn!("cleared stray V8 termination flag before <eval>");
                self.runtime.revive();
                run_eval(&mut self.runtime)
            }
            other => other,
        };
        match exec {
            super::remote_inspect::NativeExecOutcome::Ok(v) => self.v8_to_json(v),
            super::remote_inspect::NativeExecOutcome::Thrown(_) => Ok(serde_json::Value::Null),
            super::remote_inspect::NativeExecOutcome::NotAFunction
            | super::remote_inspect::NativeExecOutcome::Terminated => {
                Err("JS error: execution terminated".to_string())
            }
        }
    }

    pub fn evaluate_with_timeout(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.evaluate_with_timeout_inner(expression, timeout, false)
    }

    /// Host-privileged variant of [`Self::evaluate_with_timeout`] for trusted
    /// internal CDP/MCP bridge scripts only.
    pub fn evaluate_with_timeout_privileged(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        self.evaluate_with_timeout_inner(expression, timeout, true)
    }

    fn evaluate_with_timeout_inner(
        &mut self,
        expression: &str,
        timeout: std::time::Duration,
        privileged: bool,
    ) -> Result<serde_json::Value, String> {
        if timeout.is_zero() {
            return self.evaluate_inner(expression, privileged);
        }
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let exec = self.runtime.with_active_scope(|scope| {
            let f = || {
                super::remote_inspect::eval_script_native(
                    scope,
                    expression,
                    super::EvalInput::Forgiving,
                )
            };
            if privileged {
                diting_runtime::vm::with_cdp_bridge_privileged(f)
            } else {
                diting_runtime::vm::without_cdp_bridge_privileged(f)
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired || matches!(exec, super::remote_inspect::NativeExecOutcome::Terminated) {
            return Err("eval timed out".to_string());
        }
        match exec {
            super::remote_inspect::NativeExecOutcome::Ok(v) => self.v8_to_json(v),
            super::remote_inspect::NativeExecOutcome::Thrown(_) => Ok(serde_json::Value::Null),
            super::remote_inspect::NativeExecOutcome::NotAFunction
            | super::remote_inspect::NativeExecOutcome::Terminated => {
                Err("eval timed out".to_string())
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
            if let Some(json_obj) = global.get(scope, json_obj_str.into())
                && let Some(json_obj) = json_obj.to_object(scope)
            {
                let stringify_str = v8::String::new(scope, "stringify").unwrap();
                if let Some(stringify_fn) = json_obj.get(scope, stringify_str.into())
                    && let Ok(stringify_fn) = v8::Local::<v8::Function>::try_from(stringify_fn)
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

            let s = local.to_rust_string_lossy(scope);
            Ok(serde_json::Value::String(s))
        })
    }

    /// Set a `globalThis` property to `null` without compiling JS.
    pub fn set_global_null(&mut self, prop: &str) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(k) = v8::String::new(scope, prop) {
                let null_v: v8::Local<v8::Value> = v8::null(scope).into();
                let _ = g.set(scope, k.into(), null_v);
            }
        });
    }

    /// Report an uncaught script error through native `diting#g:reportUncaught`.
    pub fn report_uncaught_error(&mut self, msg: &str, source: &str) {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if let (Some(mv), Some(sv)) = (v8::String::new(tc, msg), v8::String::new(tc, source)) {
                let z: v8::Local<v8::Value> = v8::Integer::new(tc, 0).into();
                let nl: v8::Local<v8::Value> = v8::null(tc).into();
                let _ = diting_webidl::global_priv_call(
                    tc,
                    g,
                    b"diting#g:reportUncaught",
                    &[mv.into(), sv.into(), z, nl, z],
                );
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// Execute a classic `<script>` under the runtime's default watchdog and
    /// report any uncaught JS compile/runtime exception directly with its live
    /// V8 exception object, exact line/column numbers, and HTML §8.1.6.5
    /// `muted errors` suppression.
    pub fn execute_classic_script_and_report(
        &mut self,
        name: &str,
        report_url: &str,
        source: &str,
        muted_errors: bool,
        host_opts: &diting_runtime::modules::ScriptHostOptions,
    ) -> Result<(), String> {
        let timeout_ms = self.script_timeout_ms.get();
        self.execute_classic_script_and_report_with_timeout(
            name,
            report_url,
            source,
            muted_errors,
            host_opts,
            timeout_ms,
        )
    }

    /// Execute a classic `<script>` with an explicit per-script watchdog limit
    /// (`timeout_ms`, clamped to `10..=300_000`) aligned to the caller's phase
    /// budget without mutating `self.script_timeout_ms`.
    pub fn execute_classic_script_and_report_with_timeout(
        &mut self,
        name: &str,
        report_url: &str,
        source: &str,
        muted_errors: bool,
        host_opts: &diting_runtime::modules::ScriptHostOptions,
        timeout_ms: u64,
    ) -> Result<(), String> {
        self.recover_heap_limit();
        let script_name = if name.is_empty() || name == "<inline>" {
            "<script>"
        } else {
            name
        };
        let timeout_ms = timeout_ms.clamp(10, 300_000);
        let timeout = std::time::Duration::from_millis(timeout_ms);
        let token = self.arm_watchdog(timeout);
        let mut terminated = false;
        let mut err_summary: Option<String> = None;

        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let caught = {
                v8::tc_scope!(let tc, scope);
                if let (Some(src_v), Some(name_v)) = (
                    v8::String::new(tc, source),
                    v8::String::new(tc, script_name),
                ) {
                    let opts_v8 = host_opts.to_v8(tc);
                    let origin = v8::ScriptOrigin::new(
                        tc,
                        name_v.into(),
                        0,
                        0,
                        !muted_errors,
                        -1,
                        None,
                        false,
                        false,
                        false,
                        Some(opts_v8),
                    );
                    if let Some(compiled) = diting_runtime::vm::code_cache::compile_classic_cached(
                        tc,
                        source,
                        src_v,
                        Some(&origin),
                    ) {
                        let sid = compiled.script_id();
                        diting_webidl::document::register_script_id_options(
                            tc,
                            sid,
                            host_opts.clone(),
                        );
                        diting_webidl::document::register_script_source(tc, sid, source);
                        let saved_cped = host_opts.enter_cped(tc);
                        let _ = compiled.run(tc);
                        if let Some(prev) = saved_cped {
                            tc.set_continuation_preserved_embedder_data(prev);
                        }
                    }
                }
                if tc.has_terminated() || tc.is_execution_terminating() {
                    terminated = true;
                    None
                } else if tc.has_caught() {
                    let exc = tc.exception();
                    let (line, col) = tc
                        .message()
                        .map(|m| {
                            (
                                m.get_line_number(tc).unwrap_or(0) as i32,
                                (m.get_start_column() as i32).saturating_add(1),
                            )
                        })
                        .unwrap_or((0, 0));
                    let summary = exc
                        .and_then(|e| e.to_string(tc))
                        .map(|s| s.to_rust_string_lossy(tc))
                        .unwrap_or_else(|| "uncaught error".to_string());
                    tc.reset();
                    Some((exc, line, col, summary))
                } else {
                    None
                }
            };

            if let Some((exc_opt, line, col, summary)) = caught {
                err_summary = Some(summary);
                v8::tc_scope!(let tc, scope);
                if muted_errors {
                    if let (Some(mv), Some(sv)) = (
                        v8::String::new(tc, "Script error."),
                        v8::String::new(tc, ""),
                    ) {
                        let z: v8::Local<v8::Value> = v8::Integer::new(tc, 0).into();
                        let nl: v8::Local<v8::Value> = v8::null(tc).into();
                        let _ = diting_webidl::global_priv_call(
                            tc,
                            global,
                            b"diting#g:reportUncaught",
                            &[mv.into(), sv.into(), z, nl, z],
                        );
                    }
                } else if let Some(exc) = exc_opt {
                    let u_v: v8::Local<v8::Value> = v8::String::new(tc, report_url)
                        .unwrap_or_else(|| v8::String::empty(tc))
                        .into();
                    let lv: v8::Local<v8::Value> = v8::Integer::new(tc, line).into();
                    let cv: v8::Local<v8::Value> = v8::Integer::new(tc, col).into();
                    let _ = diting_webidl::global_priv_call(
                        tc,
                        global,
                        b"diting#g:reportUncaughtError",
                        &[exc, u_v, lv, cv],
                    );
                }
                if tc.has_caught() && !tc.has_terminated() {
                    tc.reset();
                }
            }
        });

        let token_fired = token.stop();
        if self
            .watchdog_wedge
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.runtime.mark_isolate_wedged();
            if token_fired || terminated {
                tracing::warn!(
                    "Script killed after {}ms timeout (watchdog wedged)",
                    timeout_ms
                );
                return self.on_script_timeout(timeout_ms);
            }
        }
        let stale_fired = self
            .stale_termination
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        if token_fired || stale_fired || terminated {
            self.runtime.revive();
            self.termination_unwound
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if terminated || (token_fired && self.strict_script_timeout.get()) {
                tracing::warn!("Script killed after {}ms timeout", timeout_ms);
                self.runtime.execute_script("<reset>", "undefined").ok();
                return self.on_script_timeout(timeout_ms);
            }
        }
        match err_summary {
            Some(msg) => Err(format!("JS error: {msg}")),
            None => Ok(()),
        }
    }

    /// Check whether a parser `<script>` was adopted/moved out of its preparation
    /// document without compiling JS.
    pub fn script_moved_from_prep_doc(&mut self, nid: u32) -> bool {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(el) = diting_webidl::wrap_elem_nid(tc, g, nid as i32) else {
                return false;
            };
            let moved = v8::String::new(tc, "_ditingMovedDoc")
                .and_then(|k| el.get(tc, k.into()))
                .is_some_and(|v| v.boolean_value(tc));
            if moved {
                return true;
            }
            let prep = v8::String::new(tc, "_ditingPrepDoc")
                .and_then(|k| el.get(tc, k.into()))
                .filter(|v| v.boolean_value(tc));
            let owner = v8::String::new(tc, "ownerDocument")
                .and_then(|k| el.get(tc, k.into()))
                .filter(|v| v.boolean_value(tc));
            if tc.has_caught() {
                tc.reset();
                return false;
            }
            matches!((prep, owner), (Some(p), Some(o)) if !o.strict_equals(p))
        })
    }

    /// Read and reset the pending JS navigation mode flags natively.
    pub fn take_nav_mode(&mut self) -> &'static str {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let fl: v8::Local<v8::Value> = v8::Boolean::new(scope, false).into();
            let take_flag = |s: &mut v8::PinScope<'_, '_>, key: &[u8]| -> bool {
                let was =
                    diting_webidl::global_priv_get(s, g, key).is_some_and(|v| v.boolean_value(s));
                if was {
                    diting_webidl::global_priv_set(s, g, key, fl);
                }
                was
            };
            let rl = take_flag(scope, b"diting#g:nav_reload");
            let rp = take_flag(scope, b"diting#g:nav_replace");
            let ep = take_flag(scope, b"diting#g:nav_explicit_push");
            if rl {
                "reload"
            } else if rp {
                "replace"
            } else if ep {
                "push"
            } else {
                ""
            }
        })
    }

    /// Read the active same-origin history entry URL natively without compiling JS.
    pub fn current_history_url(&mut self) -> Option<String> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let h = diting_webidl::global_priv_call(tc, g, b"diting#g:history", &[])
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let stack = v8::String::new(tc, "stack")
                .and_then(|k| h.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let idx = v8::String::new(tc, "index")
                .and_then(|k| h.get(tc, k.into()))
                .and_then(|v| v.uint32_value(tc))?;
            let entry = stack
                .get_index(tc, idx)
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let is_cross = v8::String::new(tc, "cross")
                .and_then(|k| entry.get(tc, k.into()))
                .is_some_and(|v| v.boolean_value(tc));
            if is_cross {
                return None;
            }
            let url_v = v8::String::new(tc, "url")
                .and_then(|k| entry.get(tc, k.into()))
                .filter(|v| v.is_string())?;
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            let s = url_v.to_rust_string_lossy(tc);
            (!s.is_empty() && s != "about:blank").then_some(s)
        })
    }

    /// Read `document.title` natively without compiling JS.
    pub fn document_title(&mut self) -> Option<String> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let doc = v8::String::new(tc, "document")
                .and_then(|k| g.get(tc, k.into()))
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let tv = v8::String::new(tc, "title")
                .and_then(|k| doc.get(tc, k.into()))
                .filter(|v| v.is_string())?;
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            Some(tv.to_rust_string_lossy(tc))
        })
    }

    /// Read `location.origin` natively without compiling JS.
    pub fn location_origin(&mut self) -> Option<String> {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            read_location_origin(scope, g)
        })
    }

    /// Snapshot `location.origin` and all `sessionStorage` entries natively without
    /// compiling JS. Fast-paths to an empty map when `sessionStorage.length == 0`.
    pub fn snapshot_session_storage(
        &mut self,
    ) -> Option<(String, std::collections::HashMap<String, String>)> {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let origin = read_location_origin(scope, g)?;
            let store = read_storage_map(scope, g, "sessionStorage");
            Some((origin, store))
        })
    }

    /// Snapshot both `localStorage` and `sessionStorage` natively without
    /// compiling JS. Returns `(local_storage, session_storage)`; opaque origins
    /// where storage access throws `SecurityError` yield empty maps cleanly.
    pub fn snapshot_web_storage(
        &mut self,
    ) -> (
        std::collections::HashMap<String, String>,
        std::collections::HashMap<String, String>,
    ) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let ls = read_storage_map(scope, g, "localStorage");
            let ss = read_storage_map(scope, g, "sessionStorage");
            (ls, ss)
        })
    }

    /// Re-seed `sessionStorage` entries natively when `location.origin == expected_origin`.
    pub fn restore_session_storage(
        &mut self,
        expected_origin: &str,
        entries: &std::collections::HashMap<String, String>,
    ) {
        if entries.is_empty() {
            return;
        }
        let empty = std::collections::HashMap::new();
        let _ = self.restore_web_storage(Some(expected_origin), &empty, entries);
    }

    /// Re-seed `localStorage` and `sessionStorage` natively before page scripts
    /// execute. When `expected_origin` is `Some(want)`, only injects if
    /// `location.origin == want` (returning `false` so the caller can keep the
    /// seed pending for a subsequent matching navigation, issue #141). When
    /// `expected_origin` is `None`, injects unconditionally on the first
    /// landing and returns `true`.
    pub fn restore_web_storage(
        &mut self,
        expected_origin: Option<&str>,
        local_storage: &std::collections::HashMap<String, String>,
        session_storage: &std::collections::HashMap<String, String>,
    ) -> bool {
        if local_storage.is_empty() && session_storage.is_empty() {
            return true;
        }
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(want) = expected_origin
                && read_location_origin(scope, g).as_deref() != Some(want)
            {
                return false;
            }
            if !local_storage.is_empty() {
                write_storage_map(scope, g, "localStorage", local_storage);
            }
            if !session_storage.is_empty() {
                write_storage_map(scope, g, "sessionStorage", session_storage);
            }
            true
        })
    }

    /// Pure-Rust incremental parser CSP sweep up to `ceiling` (replacing the O(N²)
    /// JS `sweepParserCsp(ceiling)` `querySelectorAll('*')` scan per classic script).
    /// Evaluates `<style>`, `on*`, `[style]`, and `<link rel="stylesheet">` directly
    /// against `JsState::csp` and only enters V8 when an element is blocked, has a
    /// violation to dispatch, has markup `on*` handlers, or needs parser-styled set
    /// removal.
    pub fn sweep_parser_csp_incremental(
        &mut self,
        ceiling: u32,
        style_pos: &std::collections::HashMap<u32, (u32, u32)>,
        parser_styled_nids: &std::collections::HashSet<u32>,
        swept_nids: &mut std::collections::HashSet<u32>,
        done_link_nids: &mut Vec<u32>,
        checked_style_urls: &mut std::collections::HashSet<String>,
    ) {
        if self.has_csp_violations() {
            self.flush_csp_violations(None, 0, 0);
        }
        if ceiling == 0 || !self.has_csp() {
            return;
        }
        type StyleItem = (u32, String, Option<String>);
        type HandlerItem = (u32, Vec<(String, String)>);
        type StyledItem = (u32, String, bool);
        type LinkItem = (u32, String, Option<String>);

        let (doc_uri, referrer, base_url, doc_elem_meta_skip, styles, handlers, styled, links) = {
            let gs = self.state.borrow();
            let doc_uri = gs.document.url();
            let referrer = gs.document.referrer();
            let doc_url = url::Url::parse(&doc_uri).ok();
            let Some(dom) = gs.dom.as_ref() else {
                return;
            };
            let base_url = dom
                .query_selector("base[href]")
                .ok()
                .flatten()
                .and_then(|nid| dom.get_node(nid))
                .and_then(|n| n.get_attribute("href").map(str::to_string))
                .and_then(|href| {
                    doc_url
                        .as_ref()
                        .and_then(|d| d.join(&href).ok())
                        .or_else(|| url::Url::parse(&href).ok())
                })
                .or_else(|| doc_url.clone());

            let doc_elem_nid = dom
                .children(dom.document())
                .into_iter()
                .find(|&cid| dom.get_node(cid).is_some_and(|n| n.as_element().is_some()));

            let mut styles: Vec<StyleItem> = Vec::new();
            let mut handlers: Vec<HandlerItem> = Vec::new();
            let mut styled: Vec<StyledItem> = Vec::new();
            let mut links: Vec<LinkItem> = Vec::new();
            let mut saw_doc_elem_style = false;

            for nid in dom.descendants(dom.document()) {
                let raw = nid.raw();
                if raw >= ceiling || !swept_nids.insert(raw) {
                    continue;
                }
                let Some(node) = dom.get_node(nid) else {
                    continue;
                };
                let Some(el) = node.as_element() else {
                    continue;
                };
                let tag = el.local.as_str();
                if tag.eq_ignore_ascii_case("style") {
                    let txt = dom.text_content(nid);
                    let nonce = dom.effective_nonce(nid);
                    styles.push((raw, txt, nonce));
                }
                if let Some(attrs) = node.attrs() {
                    let mut on_attrs: Vec<(String, String)> = Vec::new();
                    for a in attrs {
                        let local = a.name.local.as_str();
                        if local.len() > 2 && local.as_bytes()[..2].eq_ignore_ascii_case(b"on") {
                            on_attrs.push((local.to_ascii_lowercase(), a.value.to_string()));
                        }
                    }
                    if !on_attrs.is_empty() {
                        handlers.push((raw, on_attrs));
                    }
                }
                if parser_styled_nids.contains(&raw)
                    && let Some(sv) = node.get_attribute("style").filter(|s| !s.is_empty())
                {
                    let is_de = doc_elem_nid == Some(nid);
                    if is_de {
                        saw_doc_elem_style = true;
                    }
                    styled.push((raw, sv.to_string(), is_de));
                }
                if tag.eq_ignore_ascii_case("link")
                    && let Some(rel) = node.get_attribute("rel")
                    && rel
                        .split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                    && let Some(href) = node
                        .get_attribute("href")
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                {
                    let nonce = dom.effective_nonce(nid);
                    links.push((raw, href.to_string(), nonce));
                }
            }

            let doc_elem_meta_skip = if saw_doc_elem_style {
                let mut mc = String::new();
                for nid in dom.descendants(dom.document()) {
                    let Some(node) = dom.get_node(nid) else {
                        continue;
                    };
                    let Some(el) = node.as_element() else {
                        continue;
                    };
                    if !el.local.as_str().eq_ignore_ascii_case("meta") {
                        continue;
                    }
                    let is_csp_meta = node
                        .get_attribute("http-equiv")
                        .is_some_and(|h| h.trim().eq_ignore_ascii_case("content-security-policy"));
                    if is_csp_meta
                        && let Some(c) = node
                            .get_attribute("content")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        if !mc.is_empty() {
                            mc.push_str(", ");
                        }
                        mc.push_str(c);
                    }
                }
                let ser = gs.csp.borrow().serialized_enforced();
                !mc.is_empty() && ser.trim() == mc
            } else {
                false
            };

            (
                doc_uri,
                referrer,
                base_url,
                doc_elem_meta_skip,
                styles,
                handlers,
                styled,
                links,
            )
        };

        let doc_url = url::Url::parse(&doc_uri).ok();

        // 1. `<style>` elements
        let mut blocked_style_nids: Vec<u32> = Vec::new();
        for (snid, txt, nonce) in styles {
            let (ok, has_v) = {
                let gs = self.state.borrow();
                let ctx = crate::security::ViolationCtx {
                    doc_url: doc_url.as_ref(),
                    doc_uri: &doc_uri,
                    referrer: &referrer,
                    source_file: "",
                    line: 0,
                    col: 0,
                };
                let mut csp = gs.csp.borrow_mut();
                let ok = csp.check_inline_and_record(ctx, "style", &txt, nonce.as_deref());
                let has_v = csp.has_pending_violations();
                (ok, has_v)
            };
            if !ok {
                blocked_style_nids.push(snid);
            }
            if has_v {
                let (l, c) = style_pos.get(&snid).copied().unwrap_or((0, 0));
                self.flush_csp_violations(Some(snid), l, c);
            }
        }
        if !blocked_style_nids.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                let (Some(k_chk), Some(k_blk)) = (
                    v8::String::new(tc, "_ditingStyleCspChecked"),
                    v8::String::new(tc, "_ditingCspBlockedStyle"),
                ) else {
                    return;
                };
                let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
                for snid in blocked_style_nids {
                    if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, snid as i32) {
                        let _ = el.set(tc, k_chk.into(), tr);
                        let _ = el.set(tc, k_blk.into(), tr);
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            });
        }

        // 2. Markup `on*` event handler attributes (0 elements on modern SPAs)
        if !handlers.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                let ops = diting_webidl::ops_obj(tc, g);
                let chk_fn = ops.and_then(|o| {
                    v8::String::new(tc, "op_csp_check_element")
                        .and_then(|k| o.get(tc, k.into()))
                        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                });
                let flush_fn =
                    diting_webidl::global_priv_get(tc, g, b"diting#g:flushCspViolations")
                        .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok());
                let Some(k_mh) = v8::String::new(tc, "_ditingMarkupHandlerChecked") else {
                    return;
                };
                let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
                let kind_v: v8::Local<v8::Value> =
                    v8::String::new(tc, "script-attr").unwrap().into();
                let empty_v: v8::Local<v8::Value> = v8::String::empty(tc).into();
                for (hnid, on_attrs) in handlers {
                    let Some(el) = diting_webidl::wrap_elem_nid(tc, g, hnid as i32) else {
                        continue;
                    };
                    if el.get(tc, k_mh.into()).is_some_and(|v| v.boolean_value(tc)) {
                        continue;
                    }
                    for (an, av) in on_attrs {
                        let Some(ak) = v8::String::new(tc, &an) else {
                            continue;
                        };
                        if el.has(tc, ak.into()) == Some(true) {
                            let _ = el.set(tc, k_mh.into(), tr);
                            if let (Some(o), Some(cf), Some(av_v)) =
                                (ops, chk_fn, v8::String::new(tc, &av))
                            {
                                let _ = cf.call(tc, o.into(), &[kind_v, empty_v, av_v.into()]);
                            }
                            if let Some(ff) = flush_fn {
                                let _ = ff.call(tc, g.into(), &[el.into()]);
                            }
                        }
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            });
        }

        // 3. Parser-inserted `[style]` attributes
        let mut swept_styled_nids: Vec<u32> = Vec::new();
        for (elnid, sv, is_de) in styled {
            swept_styled_nids.push(elnid);
            if is_de && doc_elem_meta_skip {
                continue;
            }
            let (ok, has_v) = {
                let gs = self.state.borrow();
                let ctx = crate::security::ViolationCtx {
                    doc_url: doc_url.as_ref(),
                    doc_uri: &doc_uri,
                    referrer: &referrer,
                    source_file: "",
                    line: 0,
                    col: 0,
                };
                let mut csp = gs.csp.borrow_mut();
                let ok = csp.check_inline_and_record(ctx, "style-attr", &sv, None);
                let has_v = csp.has_pending_violations();
                if !ok && let Some(dom) = gs.dom.as_ref() {
                    let _ = dom.set_attribute_noted(diting_dom::NodeId::new(elnid), "style", "");
                }
                (ok, has_v)
            };
            if has_v {
                self.flush_csp_violations(Some(elnid), 0, 0);
            }
            let _ = ok;
        }
        if !swept_styled_nids.is_empty() {
            self.runtime.with_scope(|scope| {
                v8::tc_scope!(let tc, scope);
                let g = tc.get_current_context().global(tc);
                if let Some(ps) =
                    diting_webidl::global_priv_get(tc, g, b"diting#g:parserStyledNids")
                        .and_then(|v| v8::Local::<v8::Set>::try_from(v).ok())
                {
                    for elnid in swept_styled_nids {
                        let nv: v8::Local<v8::Value> =
                            v8::Integer::new_from_unsigned(tc, elnid).into();
                        let _ = ps.delete(tc, nv);
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            });
        }

        // 4. `<link rel="stylesheet">` elements
        for (lnid, href, nonce) in links {
            done_link_nids.push(lnid);
            let resolved = url::Url::parse(&href)
                .ok()
                .or_else(|| base_url.as_ref().and_then(|b| b.join(&href).ok()));
            let abs_str = resolved
                .as_ref()
                .map(|u| u.as_str().to_string())
                .unwrap_or_else(|| href.clone());
            if !checked_style_urls.insert(abs_str) {
                continue;
            }
            if let Some(target) = resolved {
                let has_v = {
                    let gs = self.state.borrow();
                    let ctx = crate::security::ViolationCtx {
                        doc_url: doc_url.as_ref(),
                        doc_uri: &doc_uri,
                        referrer: &referrer,
                        source_file: "",
                        line: 0,
                        col: 0,
                    };
                    let mut csp = gs.csp.borrow_mut();
                    let _ =
                        csp.check_url_and_record(ctx, "style", &target, nonce.as_deref(), false);
                    csp.has_pending_violations()
                };
                if has_v {
                    self.flush_csp_violations(Some(lnid), 0, 0);
                }
            }
        }
    }

    /// Mark already-swept `<link rel="stylesheet">` wrappers before `DOMContentLoaded`
    /// so `csp_iframe_d2`'s DCL `sweepParserCsp(0)` does not re-check them.
    pub fn finalize_parser_csp_sweep(&mut self, done_link_nids: &[u32]) {
        if done_link_nids.is_empty() {
            return;
        }
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let Some(k_lk) = v8::String::new(tc, "_ditingLinkCspChecked") else {
                return;
            };
            let tr: v8::Local<v8::Value> = v8::Boolean::new(tc, true).into();
            for &lnid in done_link_nids {
                if let Some(el) = diting_webidl::wrap_elem_nid(tc, g, lnid as i32) {
                    let _ = el.set(tc, k_lk.into(), tr);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
    }

    /// Resolve `document.querySelector(selector)` natively and read the matched
    /// element's DOM node ID directly from V8 `InternalField(0)`.
    pub fn query_selector_nid(&mut self, selector: &str) -> Option<u32> {
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let doc_k = v8::String::new(tc, "document")?;
            let doc_obj = global
                .get(tc, doc_k.into())
                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())?;
            let qs_k = v8::String::new(tc, "querySelector")?;
            let qs_fn = doc_obj
                .get(tc, qs_k.into())
                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())?;
            let sel_v: v8::Local<v8::Value> = v8::String::new(tc, selector)?.into();
            let res = qs_fn.call(tc, doc_obj.into(), &[sel_v]);
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            let el = v8::Local::<v8::Object>::try_from(res?).ok()?;
            let nid = diting_webidl::dom_wrapper::dom_node_nid(tc, el)?;
            u32::try_from(nid).ok()
        })
    }

    /// Collect the document `baseURI` (falling back to `location.href`) and,
    /// when `with_frames` is true, `(iframe_nid, child_doc_nid, child_base_url)`
    /// for all loaded `<iframe>`/`<frame>` elements (including nested frames and
    /// Shadow DOM hosts, BFS-capped) natively via V8 APIs + `dom_node_nid`.
    pub fn collect_frame_map_and_base(
        &mut self,
        with_frames: bool,
    ) -> (Option<String>, Vec<(u32, u32, String)>) {
        fn get_nonempty_str(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
            key: &str,
        ) -> Option<String> {
            v8::tc_scope!(let tc, scope);
            let k = v8::String::new(tc, key)?;
            let v = obj.get(tc, k.into());
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            let v = v?;
            if !v.is_string() {
                return None;
            }
            let s = v.to_rust_string_lossy(tc);
            (!s.is_empty()).then_some(s)
        }

        fn get_obj_prop(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
            key: &str,
        ) -> Option<v8::Global<v8::Object>> {
            v8::tc_scope!(let tc, scope);
            let k = v8::String::new(tc, key)?;
            let v = obj.get(tc, k.into());
            if tc.has_caught() {
                tc.reset();
                return None;
            }
            let o = v8::Local::<v8::Object>::try_from(v?).ok()?;
            Some(v8::Global::new(tc, o))
        }

        fn positive_nid(
            scope: &mut v8::PinScope<'_, '_>,
            obj: v8::Local<'_, v8::Object>,
        ) -> Option<u32> {
            diting_webidl::dom_wrapper::dom_node_nid(scope, obj)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0)
        }

        fn collect_frames_in_doc(
            scope: &mut v8::PinScope<'_, '_>,
            root: v8::Local<'_, v8::Object>,
        ) -> Vec<v8::Global<v8::Object>> {
            let mut out = Vec::new();
            let seen_roots = v8::Set::new(scope);
            let mut rq = std::collections::VecDeque::new();
            rq.push_back(v8::Global::new(scope, root));

            while let Some(r_g) = rq.pop_front() {
                if seen_roots.size() >= 128 {
                    break;
                }
                let r = v8::Local::new(scope, &r_g);
                if seen_roots.has(scope, r.into()).unwrap_or(false) {
                    continue;
                }
                let qsa_g = {
                    v8::tc_scope!(let tc, scope);
                    let Some(k) = v8::String::new(tc, "querySelectorAll") else {
                        continue;
                    };
                    let v = r.get(tc, k.into());
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    let Some(f) = v.and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                    else {
                        continue;
                    };
                    v8::Global::new(tc, f)
                };
                let _ = seen_roots.add(scope, r.into());
                let qsa = v8::Local::new(scope, &qsa_g);

                // 1. Direct iframe/frame elements in this root
                {
                    v8::tc_scope!(let tc, scope);
                    if let Some(sel) = v8::String::new(tc, "iframe, frame") {
                        let res = qsa.call(tc, r.into(), &[sel.into()]);
                        if tc.has_caught() {
                            tc.reset();
                        } else if let Some(fs) =
                            res.and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        {
                            let len = v8::String::new(tc, "length")
                                .and_then(|k| fs.get(tc, k.into()))
                                .and_then(|v| v.uint32_value(tc))
                                .unwrap_or(0);
                            if tc.has_caught() {
                                tc.reset();
                            } else {
                                for i in 0..len {
                                    if let Some(el) = fs
                                        .get_index(tc, i)
                                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                                    {
                                        out.push(v8::Global::new(tc, el));
                                    }
                                    if tc.has_caught() {
                                        tc.reset();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }

                // 2. Shadow DOM roots (BFS up to 4000 elements per root)
                let all_g = {
                    v8::tc_scope!(let tc, scope);
                    let Some(sel) = v8::String::new(tc, "*") else {
                        continue;
                    };
                    let res = qsa.call(tc, r.into(), &[sel.into()]);
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    let Some(all) = res.and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let len = v8::String::new(tc, "length")
                        .and_then(|k| all.get(tc, k.into()))
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    (v8::Global::new(tc, all), len.min(4000))
                };
                let (all_handle, cap) = all_g;
                let all_obj = v8::Local::new(scope, &all_handle);
                for j in 0..cap {
                    v8::tc_scope!(let tc, scope);
                    let Some(el) = all_obj
                        .get_index(tc, j)
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    else {
                        if tc.has_caught() {
                            tc.reset();
                        }
                        continue;
                    };
                    let sr = v8::String::new(tc, "_shadowRoot")
                        .and_then(|k| el.get(tc, k.into()))
                        .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        .or_else(|| {
                            if tc.has_caught() {
                                tc.reset();
                            }
                            v8::String::new(tc, "shadowRoot")
                                .and_then(|k| el.get(tc, k.into()))
                                .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                        });
                    if tc.has_caught() {
                        tc.reset();
                        continue;
                    }
                    if let Some(sr) = sr
                        && !seen_roots.has(tc, sr.into()).unwrap_or(false)
                    {
                        rq.push_back(v8::Global::new(tc, sr));
                    }
                }
            }
            out
        }

        self.runtime.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let Some(doc_g) = get_obj_prop(scope, global, "document") else {
                return (None, Vec::new());
            };
            let doc_obj = v8::Local::new(scope, &doc_g);
            let base = get_nonempty_str(scope, doc_obj, "baseURI").or_else(|| {
                get_obj_prop(scope, global, "location").and_then(|loc_g| {
                    let loc = v8::Local::new(scope, &loc_g);
                    get_nonempty_str(scope, loc, "href")
                })
            });
            if !with_frames {
                return (base, Vec::new());
            }

            let mut frames: Vec<(u32, u32, String)> = Vec::new();
            let seen = v8::Set::new(scope);
            let mut q = std::collections::VecDeque::new();
            q.push_back((doc_g, base.clone().unwrap_or_default(), 0usize));

            while let Some((cur_doc_g, pbase, depth)) = q.pop_front() {
                if frames.len() >= 64 {
                    break;
                }
                if depth > 4 {
                    continue;
                }
                let doc = v8::Local::new(scope, &cur_doc_g);
                if seen.has(scope, doc.into()).unwrap_or(false) {
                    continue;
                }
                let _ = seen.add(scope, doc.into());
                let ifs = collect_frames_in_doc(scope, doc);
                for f_g in ifs {
                    if frames.len() >= 64 {
                        break;
                    }
                    let f = v8::Local::new(scope, &f_g);
                    let Some(fnid) = positive_nid(scope, f) else {
                        continue;
                    };
                    let Some(cd_l) = diting_webidl::get_iframe_doc(scope, f) else {
                        continue;
                    };
                    let cd_g = v8::Global::new(scope, cd_l);
                    let cd = v8::Local::new(scope, &cd_g);
                    if seen.has(scope, cd.into()).unwrap_or(false) {
                        continue;
                    }
                    let dnid = positive_nid(scope, cd)
                        .or_else(|| {
                            get_obj_prop(scope, cd, "_root").and_then(|rg| {
                                let r = v8::Local::new(scope, &rg);
                                positive_nid(scope, r)
                            })
                        })
                        .or_else(|| {
                            get_obj_prop(scope, cd, "documentElement").and_then(|dg| {
                                let de = v8::Local::new(scope, &dg);
                                positive_nid(scope, de)
                            })
                        });
                    let Some(dnid) = dnid else {
                        continue;
                    };
                    let mut cbase = get_nonempty_str(scope, cd, "baseURI")
                        .or_else(|| get_nonempty_str(scope, cd, "_url"))
                        .or_else(|| get_nonempty_str(scope, cd, "URL"))
                        .unwrap_or_default();
                    if cbase.is_empty() || cbase == "about:blank" || cbase == "about:srcdoc" {
                        let src_raw = {
                            v8::tc_scope!(let tc, scope);
                            let mut out = String::new();
                            if let (Some(k_ga), Some(k_src)) = (
                                v8::String::new(tc, "getAttribute"),
                                v8::String::new(tc, "src"),
                            ) && let Some(ga) = f
                                .get(tc, k_ga.into())
                                .and_then(|v| v8::Local::<v8::Function>::try_from(v).ok())
                                && let Some(v) = ga.call(tc, f.into(), &[k_src.into()])
                                && v.is_string()
                            {
                                out = v.to_rust_string_lossy(tc);
                            }
                            if tc.has_caught() {
                                tc.reset();
                            }
                            out
                        };
                        let src = src_raw.trim();
                        if !src.is_empty() && src != "about:blank" {
                            cbase = url::Url::parse(&pbase)
                                .and_then(|b| b.join(src))
                                .or_else(|_| url::Url::parse(src))
                                .map(|u| u.to_string())
                                .unwrap_or_else(|_| pbase.clone());
                        } else {
                            cbase = pbase.clone();
                        }
                    }
                    frames.push((fnid, dnid, cbase.clone()));
                    q.push_back((cd_g, cbase, depth + 1));
                }
            }
            (base, frames)
        })
    }
}
