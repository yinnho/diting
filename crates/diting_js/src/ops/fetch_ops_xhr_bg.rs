//! Shared background Tokio runtime for synchronous XHR and transport-timed
//! asynchronous XHR (`xhr.timeout > 0`).
//!
//! Running transport-timed XHR on this dedicated multi-thread runtime ensures
//! HTTP I/O and timeout deadlines progress even while the page/worker V8 thread
//! is blocked in a synchronous JS long task (WHATWG XHR §4.6.3).

#[cfg(feature = "screenshot")]
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use std::cell::RefCell;
use std::rc::Rc;

use super::super::fetch_intercept::run_sync_walk_with_intercept;
use super::super::fetch_types::{FetchOpPayload, FetchOpResponse};
use super::super::fetch_walk::{fetch_url_walk, FetchFailure, FetchWalkDeps, FetchWalkOutcome};
use super::super::state::SharedState;
use super::{
    push_fetch_settlement, record_failed_fetch, record_fetch_network_event, rekey_js_network_row,
    replay_fetch_failures, FetchSettlement,
};
use diting_runtime::state::OpState;

pub(crate) fn shared_xhr_bg_runtime() -> Result<&'static tokio::runtime::Runtime, String> {
    static SYNC_XHR_RUNTIME: std::sync::OnceLock<Result<tokio::runtime::Runtime, String>> =
        std::sync::OnceLock::new();
    SYNC_XHR_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .max_blocking_threads(16)
                .thread_name("bg-net-rt")
                .enable_all()
                .build()
                .map_err(|e| format!("background fetch transport runtime: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

pub(crate) fn acquire_sync_xhr_permit() -> Result<tokio::sync::OwnedSemaphorePermit, String> {
    static SYNC_XHR_SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let max_sync = std::env::var("DITING_MAX_SYNC_XHR")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 256))
        .unwrap_or(32);
    let sem = std::sync::Arc::clone(
        SYNC_XHR_SEM.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(max_sync))),
    );
    sem.try_acquire_owned()
        .map_err(|_| "Too many concurrent synchronous XMLHttpRequests".to_string())
}

pub(crate) type TimedXhrWalkResult = (
    Result<FetchWalkOutcome, deno_error::JsErrorBox>,
    FetchWalkDeps,
);

pub(crate) type BgFetchHandle = (
    tokio::sync::oneshot::Receiver<TimedXhrWalkResult>,
    Option<tokio::sync::oneshot::Sender<()>>,
);

static BG_KEEPALIVE_SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::OnceLock::new();
const MAX_BG_KEEPALIVE_FETCHES: usize = 64;
const BG_KEEPALIVE_MAX_TIMEOUT_MS: u64 = 60_000;

/// Eagerly spawn `fetch_url_walk` on the multi-thread background network
/// runtime so HTTP/2, TLS, DNS, and response-body I/O never stall while a
/// page's V8/layout worker thread is busy. Pass `cancel_on_drop = false` for
/// `keepalive: true` fetches that must outlive worker/popup/iframe teardown.
pub(crate) fn spawn_bg_fetch_walk(
    mut deps: FetchWalkDeps,
    timeout_ms: Option<u64>,
    cancel_on_drop: bool,
) -> Result<BgFetchHandle, String> {
    let rt = shared_xhr_bg_runtime()?;
    let keepalive_permit = if !cancel_on_drop {
        let sem = std::sync::Arc::clone(BG_KEEPALIVE_SEM.get_or_init(|| {
            std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_BG_KEEPALIVE_FETCHES))
        }));
        Some(
            sem.try_acquire_owned()
                .map_err(|_| "Too many concurrent keepalive fetches".to_string())?,
        )
    } else {
        None
    };
    let effective_timeout_ms = if !cancel_on_drop {
        Some(timeout_ms.map_or(BG_KEEPALIVE_MAX_TIMEOUT_MS, |ms| {
            ms.min(BG_KEEPALIVE_MAX_TIMEOUT_MS)
        }))
    } else {
        timeout_ms
    };
    let (tx, rx) = tokio::sync::oneshot::channel::<TimedXhrWalkResult>();
    let (cancel_tx, cancel_rx) = if cancel_on_drop {
        let (ct, cr) = tokio::sync::oneshot::channel::<()>();
        (Some(ct), Some(cr))
    } else {
        (None, None)
    };
    rt.spawn(async move {
        let _keepalive_permit = keepalive_permit;
        let run_walk = async {
            if let Some(ms) = effective_timeout_ms {
                let budget = std::time::Duration::from_millis(ms.max(1));
                match tokio::time::timeout(budget, fetch_url_walk(&mut deps)).await {
                    Ok(r) => r,
                    Err(_) => Err(deno_error::JsErrorBox::generic(format!(
                        "XHR_TIMEOUT: request timed out after {ms}ms"
                    ))),
                }
            } else {
                fetch_url_walk(&mut deps).await
            }
        };
        let res = match cancel_rx {
            Some(cr) => tokio::select! {
                r = run_walk => r,
                _ = cr => Err(deno_error::JsErrorBox::generic("fetch cancelled")),
            },
            None => run_walk.await,
        };
        let _ = tx.send((res, deps));
    });
    Ok((rx, cancel_tx))
}

fn record_bg_csp_violation(state: &Rc<RefCell<OpState>>, deps: &FetchWalkDeps) {
    if let (Some(blocked_s), Some(kind)) =
        (deps.csp_blocked_url.as_deref(), deps.csp_kind.as_deref())
    {
        if let Ok(target_u) = url::Url::parse(blocked_s) {
            let shared = state.borrow().borrow::<SharedState>().clone();
            let gs = shared.borrow();
            let doc_url_s = gs.document.url();
            let doc_ref_s = gs.document.referrer();
            let doc_u = url::Url::parse(&doc_url_s).ok();
            let ctx = crate::security::ViolationCtx::simple(doc_u.as_ref(), &doc_url_s, &doc_ref_s);
            let orig_u = url::Url::parse(&deps.url).ok();
            let _ = gs.csp.borrow_mut().check_url_redirect_with_orig(
                ctx,
                kind,
                &target_u,
                orig_u.as_ref(),
                deps.csp_nonce.as_deref(),
            );
        }
    }
}

/// Complete an eagerly-spawned background-runtime fetch walk on the V8 thread.
pub(crate) async fn finish_timed_xhr_walk(
    state: Rc<RefCell<OpState>>,
    spawned: Result<BgFetchHandle, String>,
    settle_key: String,
    worker_wid: Option<String>,
    intercept_row_id: Option<String>,
    rt_sec_fetch_dest: Option<&'static str>,
    is_image_dest: bool,
) -> Result<FetchOpPayload, deno_error::JsErrorBox> {
    let (rx, _cancel_guard) = spawned.map_err(deno_error::JsErrorBox::generic)?;
    let (walk_res, mut deps) = rx.await.map_err(|_| {
        deno_error::JsErrorBox::generic("XHR_TIMEOUT: background transport cancelled")
    })?;
    let mut outcome = match walk_res {
        Ok(o) => o,
        Err(e) => {
            record_bg_csp_violation(&state, &deps);
            replay_fetch_failures(
                &state.borrow(),
                &deps.failures,
                worker_wid.as_deref(),
                intercept_row_id.as_deref(),
            );
            push_fetch_settlement(&state, &settle_key, FetchSettlement::Err(e.to_string()));
            return Err(e);
        }
    };
    record_bg_csp_violation(&state, &deps);
    replay_fetch_failures(
        &state.borrow(),
        &deps.failures,
        worker_wid.as_deref(),
        intercept_row_id.as_deref(),
    );
    if let Some(mut ls) = deps.live_stream.take() {
        ls.worker_wid = worker_wid.clone();
        super::super::fetch_stream::register_live_stream(&state, ls, &mut outcome.resp);
    }
    if let Some(ev) = outcome.network.as_ref() {
        let request_id = record_fetch_network_event(&state.borrow(), ev);
        super::super::fetch_stream::tag_row_sec_fetch_dest(
            &state.borrow(),
            &request_id,
            rt_sec_fetch_dest,
        );
        super::super::fetch_stream::tag_row_worker_wid(
            &state.borrow(),
            &request_id,
            worker_wid.as_deref(),
        );
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(&state.borrow(), &request_id, pre);
        }
        #[cfg(feature = "screenshot")]
        if is_image_dest && outcome.resp.status == 200 {
            if let Some(b64) = outcome.resp.body_base64.as_deref() {
                if !b64.is_empty() && b64.len() <= 3 * 1024 * 1024 {
                    if let Ok(bytes) = BASE64.decode(b64.as_bytes()) {
                        if !bytes.is_empty() && bytes.len() <= 2 * 1024 * 1024 {
                            let shared = state.borrow().borrow::<SharedState>().clone();
                            let mut gs = shared.borrow_mut();
                            super::super::storage::store_image_bytes(
                                &mut gs,
                                ev.url.clone(),
                                bytes,
                            );
                        }
                    }
                }
            }
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = is_image_dest;
    }
    if !settle_key.is_empty() {
        push_fetch_settlement(
            &state,
            &settle_key,
            FetchSettlement::ok(outcome.resp.clone()),
        );
    }
    Ok(FetchOpPayload::response(outcome.resp))
}

/// Drive a synchronous XHR walk on the shared background Tokio runtime while
/// parking the calling thread in bounded 100ms slices so script watchdogs and
/// explicit XHR timeouts unwind cleanly.
pub(crate) fn run_sync_xhr_driver(
    state: &OpState,
    mut deps: FetchWalkDeps,
    timeout_ms: u64,
    worker_wid: Option<String>,
    intercept_row_id: Option<String>,
) -> Result<FetchOpResponse, deno_error::JsErrorBox> {
    let (tx, rx) = std::sync::mpsc::channel();
    let abandon_url = deps.url.clone();
    let abandon_method = deps.method.clone();
    let abandon_started = deps.started_unix;
    let isolate = state.try_borrow::<v8::IsolateHandle>().cloned();
    let watchdog_fired = state
        .try_borrow::<crate::runtime::StaleTerminationFlag>()
        .map(|flag| flag.0.clone());
    let permit = acquire_sync_xhr_permit().map_err(deno_error::JsErrorBox::generic)?;
    let rt = shared_xhr_bg_runtime().map_err(deno_error::JsErrorBox::generic)?;

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let walk_budget = std::time::Duration::from_millis(timeout_ms.saturating_add(1_000));
    rt.spawn(async move {
        let _permit = permit;
        let result = tokio::select! {
            r = run_sync_walk_with_intercept(&mut deps) => r,
            _ = cancel_rx => Err(deno_error::JsErrorBox::generic(
                "sync XHR abandoned by the page thread",
            )),
            _ = tokio::time::sleep(walk_budget) => Err(deno_error::JsErrorBox::generic(
                "sync XHR walk timed out",
            )),
        };
        let failures = deps.failures;
        let _ = tx.send((result, failures));
    });
    let _cancel_on_return = cancel_tx;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let (result, failures) = loop {
        if watchdog_fired
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            || isolate
                .as_ref()
                .is_some_and(|handle| handle.is_execution_terminating())
        {
            let recorded = record_failed_fetch(
                state,
                &FetchFailure {
                    url: abandon_url.clone(),
                    method: abandon_method.clone(),
                    reason: "synchronous XHR abandoned: script execution was terminated \
                             — the worker's late result is not logged"
                        .to_string(),
                    kind: diting_net::NetFailure::Other,
                    final_url: abandon_url,
                    redirects: Vec::new(),
                    started: abandon_started,
                },
            );
            super::super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
            if let Some(pre) = &intercept_row_id {
                rekey_js_network_row(state, &recorded, pre);
            }
            return Err(deno_error::JsErrorBox::generic(
                "Synchronous XMLHttpRequest aborted: script execution was terminated",
            ));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            let recorded = record_failed_fetch(
                state,
                &FetchFailure {
                    url: abandon_url.clone(),
                    method: abandon_method.clone(),
                    reason: format!(
                        "synchronous XHR driver timed out after {timeout_ms}ms — \
                         the worker's late result is not logged"
                    ),
                    kind: diting_net::NetFailure::Other,
                    final_url: abandon_url,
                    redirects: Vec::new(),
                    started: abandon_started,
                },
            );
            super::super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
            if let Some(pre) = &intercept_row_id {
                rekey_js_network_row(state, &recorded, pre);
            }
            return Err(deno_error::JsErrorBox::generic(
                "Synchronous XMLHttpRequest timed out or its worker died",
            ));
        }
        let slice =
            std::time::Duration::from_millis(100).min(deadline.saturating_duration_since(now));
        match rx.recv_timeout(slice) {
            Ok(pair) => break pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let recorded = record_failed_fetch(
                    state,
                    &FetchFailure {
                        url: abandon_url.clone(),
                        method: abandon_method.clone(),
                        reason: "synchronous XHR worker died before replying — \
                                 the worker's late result is not logged"
                            .to_string(),
                        kind: diting_net::NetFailure::Other,
                        final_url: abandon_url,
                        redirects: Vec::new(),
                        started: abandon_started,
                    },
                );
                super::super::fetch_stream::tag_row_worker_wid(
                    state,
                    &recorded,
                    worker_wid.as_deref(),
                );
                if let Some(pre) = &intercept_row_id {
                    rekey_js_network_row(state, &recorded, pre);
                }
                return Err(deno_error::JsErrorBox::generic(
                    "Synchronous XMLHttpRequest timed out or its worker died",
                ));
            }
        }
    };
    for f in &failures {
        let recorded = record_failed_fetch(state, f);
        super::super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
    let outcome = result?;
    if let Some(ev) = outcome.network.as_ref() {
        let recorded = record_fetch_network_event(state, ev);
        super::super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
    Ok(outcome.resp)
}
