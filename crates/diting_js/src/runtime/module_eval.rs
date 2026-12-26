//! ES module load and evaluation on a live realm.
//!
//! `load_module` fetches a graph; `load_inline_module` evaluates source the
//! page already has. Both drive the evaluation to completion rather than
//! waiting for the event loop to go idle.

use diting_runtime::ModuleId;

use super::JsRuntime;

/// Extract a display message from a caught panic payload (`&str`, `String`,
/// or anything else reduced to "unknown panic").
fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s.to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

impl JsRuntime {
    pub async fn load_module(&mut self, url: &str, budget_ms: u64) -> Result<(), String> {
        let specifier =
            url::Url::parse(url).map_err(|e| format!("Invalid module URL {}: {}", url, e))?;

        // Fetch the module source. The old impl registered an empty string
        // and called it loaded, so every Vite / Next module bundle "loaded"
        // in 1ms with zero code and the SPA never mounted (issue #205).
        // Failures now propagate (upstream be700f5): a 404/500 must not be
        // evaluated as an empty module and reported as loaded.
        let client = self.state.borrow().http_client.clone();
        let source_code = match client {
            Some(c) => {
                let resp = c
                    .fetch_with_callbacks(
                        &specifier,
                        None,
                        diting_net::ResourceType::ModuleScript,
                        Some(self.module_loader.base_url.as_str()),
                    )
                    .await
                    .map_err(|e| format!("Module fetch failed ({}): {}", url, e))?;
                if !(200..=299).contains(&resp.status) {
                    return Err(format!("Module {} returned HTTP {}", url, resp.status));
                }
                diting_runtime::modules::decode_utf8_bom_only(&resp.body)
            }
            None => {
                return Err(format!(
                    "No http_client wired to runtime; cannot fetch module {}",
                    url
                ));
            }
        };

        self.load_module_from_source(url, source_code, budget_ms)
            .await
    }

    /// Evaluate module source the page already fetched. The specifier stays
    /// the real script URL so its imports resolve against that file, not an
    /// inline fragment. Parser `<script type=module>` tags are downloaded
    /// in parallel first; this is the ordered eval half.
    pub async fn load_module_from_source(
        &mut self,
        url: &str,
        source_code: String,
        budget_ms: u64,
    ) -> Result<(), String> {
        let budget = tokio::time::Duration::from_millis(budget_ms.min(3_600_000));
        let specifier =
            url::Url::parse(url).map_err(|e| format!("Invalid module URL {}: {}", url, e))?;
        // Bound the graph fetch: submodules resolve recursively through the
        // module loader, so a slow import chain must not hang page load.
        let module_id = match tokio::time::timeout(
            budget,
            self.runtime
                .load_side_es_module_from_code(specifier.as_str(), source_code),
        )
        .await
        {
            Ok(r) => r.map_err(|e| format!("Module load error: {}", e))?,
            Err(_) => {
                return Err(format!(
                    "Module graph load timed out after {}ms: {}",
                    budget_ms, url
                ));
            }
        };

        self.drive_module_eval(module_id, budget_ms, &format!("Module {}", url), None)
            .await
    }

    /// Drive a just-started module evaluation to completion, or up to
    /// `budget_ms`. Returns as soon as the module finishes rather than waiting
    /// for the event loop to go idle: a page timer (Vite's HMR client installs
    /// a setInterval) keeps the loop busy forever, and waiting for idle burned
    /// the whole budget on an early module and starved the one that mounts the
    /// app, leaving #root empty (upstream #374). The outcome is cached per
    /// ModuleId: browsers evaluate a module exactly once per document; our
    /// module map no-ops a second evaluation (Evaluated short-circuit), and
    /// the cache hands the FIRST outcome back for duplicate roots and roots
    /// already evaluated as another graph's dependency.
    async fn drive_module_eval(
        &mut self,
        module_id: ModuleId,
        budget_ms: u64,
        what: &str,
        onload_nid: Option<u32>,
    ) -> Result<(), String> {
        if let Some(Ok(())) = self.module_evaluations.get(&module_id) {
            if let Some(nid) = onload_nid {
                let flush = self.has_csp_violations();
                self.fire_parser_script_event(nid, "load", flush, false);
            }
            return Ok(());
        }

        let budget = tokio::time::Duration::from_millis(budget_ms.min(3_600_000));
        // Backstop for the whole drive, not just the async half. `mod_evaluate`
        // runs the module's top-level code SYNCHRONOUSLY inside the call, and
        // the event-loop poll below runs ready page callbacks — either can pin
        // the thread inside V8, where the tokio budget cannot fire (and neither
        // can the 30s navigation deadline: the current-thread runtime worker
        // itself is blocked, so the HTTP caller gets no answer at all —
        // weixin's appmsg.js did exactly this, hung >2min with no response).
        // Same shape as the post-script settle loop: watchdog 250ms past the
        // budget; disarm cancels/heals a fired termination so the phases after
        // this module still run. Chrome semantics: a killed module ends the
        // module, never the page's load lifecycle.
        self.heal_before_entry();
        let eval_wd = self.arm_watchdog(budget + tokio::time::Duration::from_millis(250));
        // Contained-panic belt (module machinery panics stay module errors,
        // never page-process deaths). The deno_core 0.350 "Module already
        // evaluated" panic face is gone with the host — our map no-ops —
        // but a panic here is still success-shaped when it IS a repeat.
        let evaluation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.runtime.mod_evaluate(module_id)
        }));
        let result = match evaluation {
            Ok(result) => result,
            Err(payload) => {
                let _ = self.disarm_watchdog(eval_wd);
                let message = panic_payload_message(payload);
                let outcome = if message.contains("Module already evaluated") {
                    Ok(())
                } else {
                    Err(format!("{} evaluation panicked: {}", what, message))
                };
                self.module_evaluations.insert(module_id, outcome.clone());
                return outcome;
            }
        };
        tokio::pin!(result);

        // HTML §8.1.6.5: synchronous (non-TLA) ES modules settle during
        // `mod_evaluate`'s microtask checkpoint. Check readiness immediately
        // before pumping the host event loop so back-to-back deferred
        // `<script type="module">` tags do not interleave full timer/macrotask
        // turns between every synchronous module.
        let immediate = {
            use std::future::Future;
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            match result.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(r) => Some(r.map_err(|err| err.to_string())),
                std::task::Poll::Pending => None,
            }
        };

        // HTML §8.1.6.5 ("execute a script element"): for an external module
        // script, fire `load` right after the synchronous portion of module
        // evaluation and its microtask checkpoint complete, WITHOUT waiting
        // for a top-level `await` promise to settle.
        if let Some(nid) = onload_nid {
            let flush = self.has_csp_violations();
            self.fire_parser_script_event(nid, "load", flush, false);
        }

        // The event-loop arm is polled first (biased): a ready loop error
        // must surface instead of being discarded while awaiting the result.
        // #50: Self::run_event_loop clears a stale watchdog termination at
        // every poll; both arms map to String so the match below is unchanged.
        let outcome = match immediate {
            Some(r) => Ok(r),
            None if self.has_pending_cdp_binding() => Ok(Ok(())),
            None => {
                tokio::time::timeout(budget, async {
                    let mut stop_on_binding = |rt: &mut Self| rt.has_pending_cdp_binding();
                    let event_loop = self.run_event_loop_checked(Some(&mut stop_on_binding));
                    tokio::pin!(event_loop);
                    tokio::select! {
                        biased;
                        e = &mut event_loop => {
                            let stopped_on_binding = e?;
                            if stopped_on_binding {
                                return Ok(());
                            }
                            use std::future::Future;
                            let mut cx =
                                std::task::Context::from_waker(std::task::Waker::noop());
                            match result.as_mut().poll(&mut cx) {
                                std::task::Poll::Ready(r) => r.map_err(|err| err.to_string()),
                                // HTML §8.1.6.5: a top-level `await` waiting on an
                                // external browser/user event (e.g. `test_driver`
                                // input or a never-settling promise) must not deadlock
                                // navigation once the event loop goes idle; subsequent
                                // CDP events/tasks will resume it.
                                std::task::Poll::Pending => Ok(()),
                            }
                        }
                        r = &mut result => r.map_err(|err| err.to_string()),
                    }
                })
                .await
            }
        };
        let wd_fired = self.disarm_watchdog(eval_wd);
        if wd_fired {
            tracing::warn!(
                "{} evaluation watchdog fired; isolate recovered for later scripts",
                what
            );
        }

        // An eval error or timeout is returned to the page lifecycle. The
        // caller may keep rendering, but must not report the module as loaded.
        let outcome = match outcome {
            Ok(Ok(())) => Ok(()),
            // A fired watchdog makes the eval unwind with "execution
            // terminated" — report the timeout, not the termination symptom.
            Ok(Err(_)) if wd_fired => Err(format!(
                "{} evaluation timed out after {}ms",
                what, budget_ms
            )),
            Ok(Err(e)) => Err(format!("{} eval error: {}", what, e)),
            Err(_) => Err(format!(
                "{} evaluation timed out after {}ms",
                what, budget_ms
            )),
        };
        self.module_evaluations.insert(module_id, outcome.clone());
        outcome
    }

    pub fn next_inline_module_specifier(&mut self, base_url: &str) -> String {
        let specifier = url::Url::parse(&format!(
            "{}#inline-module-{}",
            base_url, self.object_counter
        ))
        .unwrap_or_else(|_| url::Url::parse("about:blank").unwrap());
        self.object_counter += 1;
        specifier.to_string()
    }

    /// Preload and instantiate multiple ES module dependency graphs in
    /// parallel over the shared document module map and singleflight loader
    /// cache. Already-instantiated roots survive if `budget_ms` expires while
    /// stragglers are still fetching.
    pub async fn preload_module_graphs(
        &mut self,
        roots: Vec<(String, Option<String>)>,
        budget_ms: u64,
    ) -> Vec<Result<ModuleId, String>> {
        if roots.is_empty() {
            return Vec::new();
        }
        let sleep =
            tokio::time::sleep(tokio::time::Duration::from_millis(budget_ms.min(3_600_000)));
        tokio::pin!(sleep);
        self.runtime
            .load_side_es_modules_batch(roots, sleep.as_mut())
            .await
            .into_iter()
            .map(|r| r.map_err(|e| format!("Module load error: {}", e)))
            .collect()
    }

    /// Evaluate a previously loaded and instantiated [`ModuleId`].
    pub async fn evaluate_loaded_module(
        &mut self,
        module_id: ModuleId,
        budget_ms: u64,
        what: &str,
    ) -> Result<(), String> {
        self.drive_module_eval(module_id, budget_ms, what, None)
            .await
    }

    /// Evaluate a loaded module script and dispatch `load` on `script_nid`
    /// right after the synchronous evaluation turn + microtask checkpoint
    /// (before awaiting any top-level `await`).
    pub async fn evaluate_loaded_module_for_script(
        &mut self,
        module_id: ModuleId,
        budget_ms: u64,
        what: &str,
        script_nid: Option<u32>,
    ) -> Result<(), String> {
        self.drive_module_eval(module_id, budget_ms, what, script_nid)
            .await
    }

    pub async fn load_inline_module(
        &mut self,
        code: &str,
        base_url: &str,
        budget_ms: u64,
    ) -> Result<(), String> {
        let budget = tokio::time::Duration::from_millis(budget_ms.min(3_600_000));
        let specifier = self.next_inline_module_specifier(base_url);

        let module_id = match tokio::time::timeout(
            budget,
            self.runtime
                .load_side_es_module_from_code(&specifier, code.to_string()),
        )
        .await
        {
            Ok(r) => r.map_err(|e| format!("Inline module load error: {}", e))?,
            Err(_) => {
                return Err(format!(
                    "Inline module graph load timed out after {}ms",
                    budget_ms
                ));
            }
        };

        // Same completion-not-idle semantics as load_module (upstream #374):
        // an inline preamble module that installs a timer must not burn the
        // whole budget waiting for an idle that never comes.
        self.drive_module_eval(module_id, budget_ms, "Inline module", None)
            .await
    }
}
