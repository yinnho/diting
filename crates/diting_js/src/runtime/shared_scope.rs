//! Thread-scoped [`SharedIsolateScope`] binding one snapshot-backed
//! [`diting_runtime::SharedIsolate`] to the current worker thread so multiple
//! [`super::JsRuntime`] browsing contexts share one V8 Isolate cleanly.

use std::cell::RefCell;
use std::rc::Rc;

use super::{ensure_embedder_initialized, snapshot_bytes, ISOLATE_CONSTRUCT_LOCK};

thread_local! {
    static THREAD_SHARED_ISOLATE: RefCell<Option<Rc<RefCell<diting_runtime::SharedIsolate>>>> =
        const { RefCell::new(None) };
}

/// RAII scope that installs a snapshot-backed [`diting_runtime::SharedIsolate`]
/// on the current thread. While this guard is alive (and not wedged), every
/// [`super::JsRuntime`] constructed on the same thread attaches to this shared
/// isolate as an isolated `v8::Context` without allocating a new V8 Isolate or
/// taking `ISOLATE_CONSTRUCT_LOCK`.
///
/// Nesting is supported: dropping an inner scope restores the previous thread-
/// local isolate, and final `OwnedIsolate::Dispose()` is serialized under
/// `ISOLATE_CONSTRUCT_LOCK` (#108).
pub struct SharedIsolateScope {
    shared: Option<Rc<RefCell<diting_runtime::SharedIsolate>>>,
    prev: Option<Rc<RefCell<diting_runtime::SharedIsolate>>>,
}

/// Construct a snapshot-backed [`diting_runtime::SharedIsolate`] under
/// `ISOLATE_CONSTRUCT_LOCK` (#108) and bind it to the calling thread for the
/// lifetime of the returned [`SharedIsolateScope`].
pub fn enter_shared_isolate_scope() -> Result<SharedIsolateScope, String> {
    let shared = {
        let _construct_guard = ISOLATE_CONSTRUCT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_embedder_initialized();
        diting_runtime::SharedIsolate::from_snapshot(snapshot_bytes())
            .map_err(|e| format!("failed to create SharedIsolate from snapshot: {e:?}"))?
    };
    let prev = THREAD_SHARED_ISOLATE.with(|slot| slot.borrow_mut().replace(Rc::clone(&shared)));
    Ok(SharedIsolateScope {
        shared: Some(shared),
        prev,
    })
}

/// Return the calling thread's active [`diting_runtime::SharedIsolate`] if one
/// is installed and healthy (not wedged).
pub(crate) fn current_shared_isolate() -> Option<Rc<RefCell<diting_runtime::SharedIsolate>>> {
    THREAD_SHARED_ISOLATE.with(|slot| {
        let guard = slot.borrow();
        let shared = guard.as_ref()?;
        if shared.borrow().is_wedged() {
            return None;
        }
        Some(Rc::clone(shared))
    })
}

/// Immediately flip the calling thread's active [`diting_runtime::SharedIsolate`]
/// into the #332 wedged state (used when an orphaned `WatchdogToken::drop`
/// blows `WATCHDOG_CANCEL_GRACE` on the isolate's own thread).
pub(crate) fn mark_current_shared_isolate_wedged() {
    let _ = THREAD_SHARED_ISOLATE.try_with(|slot| {
        let shared = match slot.try_borrow() {
            Ok(guard) => guard.as_ref().map(Rc::clone),
            Err(_) => None,
        };
        if let Some(shared) = shared {
            if let Ok(mut iso) = shared.try_borrow_mut() {
                iso.mark_wedged();
            }
        }
    });
}

/// Clear any pending isolate-wide V8 termination on the calling thread's
/// active [`diting_runtime::SharedIsolate`] (no-op when absent or wedged).
/// Called by the worker pool at the end of every synchronous session poll turn
/// so a sibling context polled next cannot inherit a prior session's
/// `terminate_execution()`.
pub fn cancel_current_shared_isolate_termination() {
    let _ = THREAD_SHARED_ISOLATE.try_with(|slot| {
        let shared = match slot.try_borrow() {
            Ok(guard) => guard.as_ref().map(Rc::clone),
            Err(_) => None,
        };
        if let Some(shared) = shared {
            if let Ok(mut iso) = shared.try_borrow_mut() {
                iso.cancel_terminate_execution();
            }
        }
    });
}

impl SharedIsolateScope {
    #[inline]
    fn shared_ref(&self) -> &Rc<RefCell<diting_runtime::SharedIsolate>> {
        self.shared
            .as_ref()
            .expect("SharedIsolateScope is alive until Drop")
    }

    /// True if a watchdog cancel wedged this shared isolate (#332).
    pub fn is_wedged(&self) -> bool {
        self.shared_ref().borrow().is_wedged()
    }

    /// Number of currently live `JsRuntime` / `Vm` contexts attached to this
    /// shared isolate.
    pub fn active_contexts(&self) -> usize {
        self.shared_ref().borrow().active_contexts()
    }

    /// Trigger a full GC + compaction on the shared isolate if it is healthy.
    pub fn shrink_heap(&self) {
        if !self.is_wedged() {
            self.shared_ref().borrow_mut().shrink_heap();
        }
    }
}

impl Drop for SharedIsolateScope {
    fn drop(&mut self) {
        let prev = self.prev.take();
        // Restore TLS first so the TLS-held Rc clone is released before we
        // test whether `self.shared` is the final owner of the `OwnedIsolate`.
        // Return the replaced slot out of `try_with` so the TLS RefCell borrow
        // ends before `old` drops.
        let old =
            THREAD_SHARED_ISOLATE.try_with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev));
        drop(old);

        if let Some(shared) = self.shared.take() {
            let is_last_owner = Rc::strong_count(&shared) == 1;
            let is_wedged = shared.borrow().is_wedged();
            let _construct_guard = if is_last_owner && !is_wedged {
                // #108: serialize final `OwnedIsolate::Dispose()` against
                // concurrent isolate construction on other threads.
                Some(
                    ISOLATE_CONSTRUCT_LOCK
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                )
            } else {
                None
            };
            drop(shared);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::JsRuntime;

    #[test]
    fn two_js_runtimes_in_shared_isolate_scope_share_one_isolate_and_isolate_dom_js() {
        let scope = enter_shared_isolate_scope().expect("enter shared isolate scope");
        let shared_weak = Rc::downgrade(scope.shared_ref());
        assert!(!scope.is_wedged());
        assert_eq!(scope.active_contexts(), 0);

        // Hold `ISOLATE_CONSTRUCT_LOCK` across context creation/teardown:
        // 1. Proves shared-isolate context attach & detach never contend on the
        //    global isolate construction lock (otherwise this would deadlock).
        // 2. Freezes `diting_runtime::live_isolates()` against sibling test
        //    threads so the exact-zero-new-isolate assertion is race-free.
        {
            let _iso_lock = ISOLATE_CONSTRUCT_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let live_with_scope = diting_runtime::live_isolates();
            assert!(live_with_scope >= 1);

            let mut rt_a = JsRuntime::with_base_url("https://alpha.example/");
            let mut rt_b = JsRuntime::with_base_url("https://beta.example/");

            assert_eq!(
                diting_runtime::live_isolates(),
                live_with_scope,
                "attaching 2 JsRuntimes inside SharedIsolateScope must not allocate new isolates"
            );
            assert!(rt_a.is_shared_isolate());
            assert!(rt_b.is_shared_isolate());
            assert_eq!(scope.active_contexts(), 2);
            assert!(
                Rc::ptr_eq(
                    &rt_a.runtime.shared_isolate(),
                    &rt_b.runtime.shared_isolate()
                ),
                "both JsRuntimes must back onto the exact same SharedIsolate"
            );

            // Wire distinct DOM trees, URLs, and titles.
            rt_a.set_dom(diting_dom::parse_html(
                "<html><head><title>Title A</title></head><body><div id='only-a'>A</div></body></html>",
            ));
            rt_a.set_url("https://alpha.example/page");
            rt_a.set_title("Title A");

            rt_b.set_dom(diting_dom::parse_html(
                "<html><head><title>Title B</title></head><body><div id='only-b'>B</div></body></html>",
            ));
            rt_b.set_url("https://beta.example/page");
            rt_b.set_title("Title B");

            // Mutate JS globals, DOM, and console ops independently.
            rt_a.evaluate(
                "window.__tag = 'alpha'; document.title = 'Title A2'; console.log('from-a'); 1",
            )
            .unwrap();
            rt_b.evaluate(
                "window.__tag = 'beta'; document.title = 'Title B2'; console.log('from-b'); 1",
            )
            .unwrap();

            // Verify 100% JS + DOM + op isolation across the shared isolate.
            assert_eq!(
                rt_a.evaluate("window.__tag").unwrap(),
                serde_json::json!("alpha")
            );
            assert_eq!(
                rt_b.evaluate("window.__tag").unwrap(),
                serde_json::json!("beta")
            );
            assert_eq!(
                rt_a.evaluate("document.title").unwrap(),
                serde_json::json!("Title A2")
            );
            assert_eq!(
                rt_b.evaluate("document.title").unwrap(),
                serde_json::json!("Title B2")
            );
            assert_eq!(
                rt_a.evaluate("Boolean(document.getElementById('only-a')) && !document.getElementById('only-b')")
                    .unwrap(),
                serde_json::json!(true)
            );
            assert_eq!(
                rt_b.evaluate("Boolean(document.getElementById('only-b')) && !document.getElementById('only-a')")
                    .unwrap(),
                serde_json::json!(true)
            );

            let logs_a = rt_a.take_pending_console_calls();
            let logs_b = rt_b.take_pending_console_calls();
            assert!(
                logs_a.iter().any(|(_, msg, _)| msg.contains("from-a"))
                    && !logs_a.iter().any(|(_, msg, _)| msg.contains("from-b")),
                "rt_a console ops must stay isolated: {logs_a:?}"
            );
            assert!(
                logs_b.iter().any(|(_, msg, _)| msg.contains("from-b"))
                    && !logs_b.iter().any(|(_, msg, _)| msg.contains("from-a")),
                "rt_b console ops must stay isolated: {logs_b:?}"
            );

            drop(rt_a);
            assert_eq!(scope.active_contexts(), 1);
            assert_eq!(
                rt_b.evaluate("window.__tag").unwrap(),
                serde_json::json!("beta"),
                "dropping sibling rt_a must leave rt_b healthy"
            );
            drop(rt_b);
            assert_eq!(scope.active_contexts(), 0);
            assert_eq!(diting_runtime::live_isolates(), live_with_scope);
        }

        drop(scope);
        assert_eq!(
            shared_weak.strong_count(),
            0,
            "dropping SharedIsolateScope must dispose the SharedIsolate and its OwnedIsolate"
        );
        assert!(current_shared_isolate().is_none());
    }

    #[test]
    fn repeated_realm_replacement_in_shared_scope_reuses_isolate_without_leaks() {
        let scope = enter_shared_isolate_scope().expect("enter shared isolate scope");
        let shared_weak = Rc::downgrade(scope.shared_ref());

        {
            let _iso_lock = ISOLATE_CONSTRUCT_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let live_with_scope = diting_runtime::live_isolates();
            assert!(live_with_scope >= 1);

            for i in 0..16usize {
                let url = format!("https://nav-{i}.example/");
                let mut rt = JsRuntime::with_base_url(&url);
                assert!(rt.is_shared_isolate());
                assert_eq!(scope.active_contexts(), 1);
                assert_eq!(
                    diting_runtime::live_isolates(),
                    live_with_scope,
                    "navigation {i} must reuse the single SharedIsolate"
                );
                rt.set_dom(diting_dom::parse_html(&format!(
                    "<html><head><title>Nav {i}</title></head><body><p>{i}</p></body></html>"
                )));
                rt.set_url(&url);
                assert_eq!(
                    rt.evaluate("window.__prev === undefined").unwrap(),
                    serde_json::json!(true),
                    "navigation {i} must start with a clean global object"
                );
                rt.evaluate(&format!("window.__prev = {i}; document.title"))
                    .unwrap();
                assert_eq!(
                    rt.evaluate("document.title").unwrap(),
                    serde_json::json!(format!("Nav {i}"))
                );
                drop(rt);
                assert_eq!(scope.active_contexts(), 0);
                assert_eq!(diting_runtime::live_isolates(), live_with_scope);
            }
            scope.shrink_heap();
            assert!(!scope.is_wedged());
        }

        drop(scope);
        assert_eq!(
            shared_weak.strong_count(),
            0,
            "dropping SharedIsolateScope after 16 navigations must dispose the isolate cleanly"
        );
        assert!(current_shared_isolate().is_none());
    }

    #[test]
    fn shared_scope_watchdog_recovery_does_not_leak_termination_to_sibling() {
        let scope = enter_shared_isolate_scope().expect("enter shared isolate scope");
        let mut rt_a = JsRuntime::with_base_url("https://spin.example/");
        let mut rt_b = JsRuntime::with_base_url("https://healthy.example/");
        assert_eq!(scope.active_contexts(), 2);

        // Terminate a runaway sync spin in Context A.
        let err = rt_a
            .evaluate_with_timeout("while (true) {}", std::time::Duration::from_millis(50))
            .expect_err("infinite loop must be terminated by watchdog");
        assert!(
            err.contains("timed out") || err.contains("terminated"),
            "unexpected error: {err}"
        );

        // Sibling Context B on the same SharedIsolate must NEVER inherit the
        // isolate-wide termination exception.
        assert_eq!(
            rt_b.evaluate("'sibling-ok'").unwrap(),
            serde_json::json!("sibling-ok")
        );
        // Context A itself also recovered cleanly.
        assert_eq!(
            rt_a.evaluate("'recovered-ok'").unwrap(),
            serde_json::json!("recovered-ok")
        );

        // Shared HeapLimitState: both runtimes share the same isolate state
        // without double-installing `HeapCbSlot`.
        assert!(std::sync::Arc::ptr_eq(
            &rt_a.heap_limit_state,
            &rt_b.heap_limit_state
        ));
        assert_eq!(rt_a.heap_guard_strikes(), 0);
        assert_eq!(rt_b.heap_guard_strikes(), 0);

        drop(rt_a);
        drop(rt_b);
        assert_eq!(scope.active_contexts(), 0);
        assert!(!scope.is_wedged());
        drop(scope);
    }

    #[test]
    fn shared_scope_expired_watchdog_never_terminates_active_sibling() {
        let scope = enter_shared_isolate_scope().expect("enter shared isolate scope");
        let mut rt_a = JsRuntime::with_base_url("https://parked-a.example/");
        let mut rt_b = JsRuntime::with_base_url("https://busy-b.example/");
        assert_eq!(scope.active_contexts(), 2);

        // Simulate Context A arming a short watchdog across an `.await` while
        // Context B holds the shared isolate executing synchronous JS past A's
        // deadline. Context A's expired watchdog MUST NOT terminate Context B.
        let wd_a = rt_a.arm_watchdog(std::time::Duration::from_millis(40));
        let b_res = rt_b.evaluate(
            "(() => { const end = Date.now() + 140; let n = 0; while (Date.now() < end) { n++; } return n > 0 ? 'b-survived' : 'b-empty'; })()",
        );
        assert_eq!(
            b_res.expect("sibling B must never be terminated by parked Context A's watchdog"),
            serde_json::json!("b-survived")
        );
        assert!(
            wd_a.fired(),
            "Context A's watchdog still marks fired=true so A exits cleanly on next poll"
        );
        assert!(rt_a.disarm_watchdog(wd_a));
        assert!(
            !crate::runtime::is_zombie_thread(std::thread::current().id()),
            "parked Context A's watchdog must not mark the shared thread a zombie"
        );

        // Both contexts remain completely healthy after disarming.
        assert_eq!(rt_a.evaluate("'a-ok'").unwrap(), serde_json::json!("a-ok"));
        assert_eq!(rt_b.evaluate("'b-ok'").unwrap(), serde_json::json!("b-ok"));

        drop(rt_a);
        drop(rt_b);
        assert_eq!(scope.active_contexts(), 0);
        assert!(!scope.is_wedged());
        drop(scope);
    }
}
