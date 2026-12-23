//! SharedWorker lifecycle, cross-origin-isolation (COI) propagation, and
//! auxiliary helpers split out of `worker_thread.rs` to stay well under the
//! god-file cap.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use diting_runtime::vm::Vm;
use diting_webidl::worker_bridge::WorkerSpawnSpec;

use crate::worker_thread::{JsWorkerSupervisor, JsWorkerSupervisorHandle};

pub(crate) type CdpEvalReply = Box<dyn FnOnce(Result<String, String>) + Send>;

pub(crate) struct PendingCdpEval {
    pub promise: v8::Global<v8::Promise>,
    pub reply: Option<CdpEvalReply>,
}

pub(crate) fn check_pending_cdp_evals(vm: &mut Vm, pending: &mut Vec<PendingCdpEval>) {
    if pending.is_empty() {
        return;
    }
    vm.with_scope(|scope| {
        pending.retain_mut(|item| {
            let local_p = v8::Local::new(scope, &item.promise);
            match local_p.state() {
                v8::PromiseState::Pending => true,
                v8::PromiseState::Fulfilled => {
                    let s = local_p.result(scope).to_rust_string_lossy(scope);
                    if let Some(reply) = item.reply.take() {
                        reply(Ok(s));
                    }
                    false
                }
                v8::PromiseState::Rejected => {
                    let s = local_p.result(scope).to_rust_string_lossy(scope);
                    if let Some(reply) = item.reply.take() {
                        reply(Err(s));
                    }
                    false
                }
            }
        });
    });
}

pub(crate) fn apply_env_overrides(
    vm: &mut Vm,
    navigator_lang: Option<&str>,
    timezone: Option<&str>,
    locale: Option<&str>,
) {
    vm.with_scope(|scope| {
        let g = scope.get_current_context().global(scope);
        for (key, val) in [
            (&b"diting#g:lang"[..], navigator_lang),
            (&b"diting#g:tz"[..], timezone),
            (&b"diting#g:locale"[..], locale),
        ] {
            match val.filter(|s| !s.is_empty()) {
                Some(s) => {
                    if let Some(v) = v8::String::new(scope, s) {
                        diting_webidl::global_priv_set(scope, g, key, v.into());
                    }
                }
                None => {
                    diting_webidl::global_priv_delete(scope, g, key);
                }
            }
        }
    });
}

/// HTML §10.2.5 / COEP: a worker is cross-origin isolated when its creator is
/// cross-origin isolated AND either its script is local-scheme (`blob:` / `data:`)
/// or its HTTP response carries `Cross-Origin-Embedder-Policy: require-corp`
/// or `credentialless`.
pub(crate) fn compute_worker_coi(
    parent_coi: bool,
    effective_url: &str,
    resp_coep: Option<&str>,
) -> bool {
    if !parent_coi {
        return false;
    }
    let low = effective_url.trim_start().to_ascii_lowercase();
    if low.starts_with("blob:") || low.starts_with("data:") {
        return true;
    }
    resp_coep.is_some_and(|raw| {
        let tok = raw.split(';').next().unwrap_or("").trim();
        tok.eq_ignore_ascii_case("require-corp") || tok.eq_ignore_ascii_case("credentialless")
    })
}

/// Create a standalone supervisor for a threaded `SharedWorker` so it outlives
/// its creator page/popup (and can spawn nested DedicatedWorkers after the
/// creator closes) while still sharing the same `BrowserContext`'s
/// `SharedOriginContext` and network environment snapshot.
pub(crate) fn clone_standalone_supervisor_for_shared_worker(
    parent: &JsWorkerSupervisor,
) -> Arc<JsWorkerSupervisorHandle> {
    let env = parent.snapshot_env();
    let handle = JsWorkerSupervisor::new_shared(
        parent.origin_ctx().clone(),
        Arc::new(tokio::sync::Notify::new()),
        env.proxy_url.clone(),
    );
    handle.update_env(|e| *e = env);
    handle
}

pub(crate) fn on_shared_worker_boot_result(
    sup: &JsWorkerSupervisor,
    spec: &WorkerSpawnSpec,
    ok: bool,
) {
    if !spec.is_shared {
        return;
    }
    if ok {
        if let Some(ref lc) = spec.shared_lifecycle {
            lc.mark_bootstrap_ok();
        }
    } else {
        if let Some(ref key) = spec.shared_key {
            sup.origin_ctx()
                .shared_workers
                .remove_if_wid(key, &spec.wid);
        }
        if let Some(ref lc) = spec.shared_lifecycle {
            lc.mark_bootstrap_failed();
        }
    }
}

pub(crate) fn poll_shared_worker_grace(
    spec: &WorkerSpawnSpec,
    grace_sleep: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    cx: &mut Context<'_>,
) -> bool {
    let Some(ref lc) = spec.shared_lifecycle else {
        return false;
    };
    match lc.check_exit_or_deadline(Instant::now()) {
        Ok(true) => {
            *grace_sleep = None;
            true
        }
        Ok(false) => {
            *grace_sleep = None;
            false
        }
        Err(deadline) => {
            let target = tokio::time::Instant::from_std(deadline);
            let need_new = grace_sleep
                .as_ref()
                .is_none_or(|s| s.as_ref().deadline() != target);
            if need_new {
                *grace_sleep = Some(Box::pin(tokio::time::sleep_until(target)));
            }
            if let Some(sleep) = grace_sleep.as_mut() {
                if matches!(sleep.as_mut().poll(cx), Poll::Ready(())) {
                    *grace_sleep = None;
                    return matches!(lc.check_exit_or_deadline(Instant::now()), Ok(true));
                }
            }
            false
        }
    }
}

pub(crate) fn on_shared_worker_exit(sup: &JsWorkerSupervisor, spec: &WorkerSpawnSpec) {
    if !spec.is_shared {
        return;
    }
    if let Some(ref key) = spec.shared_key {
        sup.origin_ctx()
            .shared_workers
            .remove_if_wid(key, &spec.wid);
    }
    sup.shutdown_all_bounded(Duration::from_millis(150));
}
