//! Shared background Tokio runtime for synchronous XHR and transport-timed
//! asynchronous XHR (`xhr.timeout > 0`).
//!
//! Running transport-timed XHR on this dedicated multi-thread runtime ensures
//! HTTP I/O and timeout deadlines progress even while the page/worker V8 thread
//! is blocked in a synchronous JS long task (WHATWG XHR §4.6.3).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::super::fetch_intercept::run_sync_walk_with_intercept;
use super::super::fetch_types::{FetchOpPayload, FetchOpResponse};
use super::super::fetch_walk::{FetchFailure, FetchWalkDeps, FetchWalkOutcome, fetch_url_walk};
use super::super::state::SharedState;
use super::{
    FetchSettlement, push_fetch_settlement, record_failed_fetch, record_fetch_network_event,
    rekey_js_network_row, replay_fetch_failures,
};
use diting_runtime::state::OpState;

/// Process-wide live telemetry for the shared `bg-net-rt` background Tokio
/// runtime so `/health` and diagnostics can tell whether `bg-net-rt` is actively
/// pumping streaming fetches or walks even after response headers dropped
/// `in_flight` to zero.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct BgNetStats {
    pub active_walks: usize,
    pub active_sync_xhr: usize,
    pub active_streams: usize,
    pub total_walks: u64,
    pub total_sync_xhr: u64,
    pub total_streams: u64,
    pub total_stream_chunks: u64,
    pub total_stream_bytes: u64,
    pub empty_chunks_seen: u64,
    pub empty_chunk_aborts: u64,
}

static BG_NET_ACTIVE_WALKS: AtomicUsize = AtomicUsize::new(0);
static BG_NET_ACTIVE_SYNC_XHR: AtomicUsize = AtomicUsize::new(0);
static BG_NET_ACTIVE_STREAMS: AtomicUsize = AtomicUsize::new(0);
static BG_NET_TOTAL_WALKS: AtomicU64 = AtomicU64::new(0);
static BG_NET_TOTAL_SYNC_XHR: AtomicU64 = AtomicU64::new(0);
static BG_NET_TOTAL_STREAMS: AtomicU64 = AtomicU64::new(0);
static BG_NET_TOTAL_STREAM_CHUNKS: AtomicU64 = AtomicU64::new(0);
static BG_NET_TOTAL_STREAM_BYTES: AtomicU64 = AtomicU64::new(0);
static BG_NET_EMPTY_CHUNKS_SEEN: AtomicU64 = AtomicU64::new(0);
static BG_NET_EMPTY_CHUNK_ABORTS: AtomicU64 = AtomicU64::new(0);

pub struct BgNetActiveGuard(&'static AtomicUsize);

impl BgNetActiveGuard {
    fn enter(active: &'static AtomicUsize, total: &'static AtomicU64) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        total.fetch_add(1, Ordering::Relaxed);
        Self(active)
    }

    pub(crate) fn enter_stream() -> Self {
        Self::enter(&BG_NET_ACTIVE_STREAMS, &BG_NET_TOTAL_STREAMS)
    }
}

impl Drop for BgNetActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_bg_stream_chunk(len: usize) {
    BG_NET_TOTAL_STREAM_CHUNKS.fetch_add(1, Ordering::Relaxed);
    BG_NET_TOTAL_STREAM_BYTES.fetch_add(len as u64, Ordering::Relaxed);
}

pub(crate) fn record_bg_stream_empty_chunk() {
    BG_NET_EMPTY_CHUNKS_SEEN.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_bg_stream_empty_abort() {
    BG_NET_EMPTY_CHUNK_ABORTS.fetch_add(1, Ordering::Relaxed);
}

pub fn bg_net_stats() -> BgNetStats {
    BgNetStats {
        active_walks: BG_NET_ACTIVE_WALKS.load(Ordering::Relaxed),
        active_sync_xhr: BG_NET_ACTIVE_SYNC_XHR.load(Ordering::Relaxed),
        active_streams: BG_NET_ACTIVE_STREAMS.load(Ordering::Relaxed),
        total_walks: BG_NET_TOTAL_WALKS.load(Ordering::Relaxed),
        total_sync_xhr: BG_NET_TOTAL_SYNC_XHR.load(Ordering::Relaxed),
        total_streams: BG_NET_TOTAL_STREAMS.load(Ordering::Relaxed),
        total_stream_chunks: BG_NET_TOTAL_STREAM_CHUNKS.load(Ordering::Relaxed),
        total_stream_bytes: BG_NET_TOTAL_STREAM_BYTES.load(Ordering::Relaxed),
        empty_chunks_seen: BG_NET_EMPTY_CHUNKS_SEEN.load(Ordering::Relaxed),
        empty_chunk_aborts: BG_NET_EMPTY_CHUNK_ABORTS.load(Ordering::Relaxed),
    }
}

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
    Result<FetchWalkOutcome, diting_runtime::JsErrorBox>,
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct InFlightImgKey {
    cache_ptr: usize,
    cookie_fp: Option<u64>,
    page_origin: String,
    url: String,
    mode: String,
    credentials: u8,
    redirect_mode: String,
    referrer_policy: String,
    referrer_init: String,
    site_chain: Vec<String>,
    initiator_url: Option<String>,
    headers: Vec<(String, String)>,
}

#[derive(Clone)]
enum InFlightImgOutcome {
    Shared(Arc<FetchOpResponse>),
    Fallback,
}

type InFlightImgMap =
    HashMap<InFlightImgKey, tokio::sync::watch::Receiver<Option<InFlightImgOutcome>>>;

fn in_flight_img_map() -> &'static Mutex<InFlightImgMap> {
    static MAP: OnceLock<Mutex<InFlightImgMap>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

struct InFlightImgLeaderGuard {
    key: InFlightImgKey,
    tx: tokio::sync::watch::Sender<Option<InFlightImgOutcome>>,
    published: bool,
}

impl InFlightImgLeaderGuard {
    fn publish(mut self, outcome: InFlightImgOutcome) {
        self.published = true;
        {
            let mut map = in_flight_img_map()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(&self.key);
        }
        let _ = self.tx.send(Some(outcome));
    }
}

impl Drop for InFlightImgLeaderGuard {
    fn drop(&mut self) {
        if !self.published {
            let mut map = in_flight_img_map()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.remove(&self.key);
            drop(map);
            let _ = self.tx.send(Some(InFlightImgOutcome::Fallback));
        }
    }
}

fn build_in_flight_img_key(deps: &FetchWalkDeps) -> Option<InFlightImgKey> {
    if !deps.method.eq_ignore_ascii_case("GET")
        || !deps.body_bytes.is_empty()
        || deps.cache_disabled
        || deps.intercept_tx.is_some()
        || deps.allow_stream
        || deps.force_stream
        || deps.explicit_basic_auth.is_some()
        || deps.force_preflight
        || (!deps.cache_mode.is_empty() && deps.cache_mode != "default")
        || diting_net::cache_policy::request_forbids_cache_lookup(Some(&deps.custom_headers))
        || diting_net::cache_policy::request_requires_validation(Some(&deps.custom_headers))
    {
        return None;
    }
    let parsed_url = url::Url::parse(&deps.url).ok()?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return None;
    }
    let cookie_fp = if deps.credentials.allows(&deps.page_origin, &deps.url)
        && let Some(ref jar) = deps.cookie_jar
    {
        let fetch_init = deps
            .initiator_url
            .as_deref()
            .filter(|s| *s != "null")
            .and_then(|s| url::Url::parse(s).ok())
            .or_else(|| url::Url::parse(&deps.document_url).ok())
            .or_else(|| url::Url::parse(&deps.page_origin).ok())
            .unwrap_or_else(|| url::Url::parse("about:blank").unwrap());
        let cross_site = deps.initiator_url.as_deref() == Some("null")
            || !diting_net::site::is_same_site(&fetch_init, &parsed_url)
            || deps.site_chain.iter().any(|anc| {
                anc == "null"
                    || url::Url::parse(anc)
                        .ok()
                        .is_some_and(|u| !diting_net::site::is_same_site(&u, &parsed_url))
            });
        let send_ctx = diting_net::cookies::SendContext::subresource(cross_site);
        let ck_hdr = jar.get_cookie_header_for(&parsed_url, &send_ctx);
        let ck_val = diting_net::cookies::cookie_header_value(&ck_hdr);
        diting_net::cache_policy::cookie_fingerprint_bytes(
            ck_val.as_ref().map(|v| v.as_bytes()).or_else(|| {
                diting_net::cache_policy::get_header_ci(&deps.custom_headers, "cookie")
                    .map(str::as_bytes)
            }),
        )
    } else {
        diting_net::cache_policy::cookie_fingerprint_bytes(
            diting_net::cache_policy::get_header_ci(&deps.custom_headers, "cookie")
                .map(str::as_bytes),
        )
    };
    let mut headers: Vec<(String, String)> = deps
        .custom_headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    headers.sort();
    let creds_u8 = match deps.credentials {
        super::super::FetchCredentials::Omit => 0,
        super::super::FetchCredentials::SameOrigin => 1,
        super::super::FetchCredentials::Include => 2,
    };
    Some(InFlightImgKey {
        cache_ptr: Arc::as_ptr(&deps.http_cache) as usize,
        cookie_fp,
        page_origin: deps.page_origin.clone(),
        url: deps.url.clone(),
        mode: deps.mode.clone(),
        credentials: creds_u8,
        redirect_mode: deps.redirect_mode.clone(),
        referrer_policy: deps.referrer_policy.clone(),
        referrer_init: deps.referrer_init.clone(),
        site_chain: deps.site_chain.clone(),
        initiator_url: deps.initiator_url.clone(),
        headers,
    })
}

fn is_coalesce_shareable_image_response(deps: &FetchWalkDeps, resp: &FetchOpResponse) -> bool {
    if resp.status != 200
        || resp.blocked
        || resp.cors_blocked
        || resp.body_decode_error.is_some()
        || resp.redirected == Some(true)
        || deps.live_stream.is_some()
        || deps.csp_blocked_url.is_some()
        || !deps.failures.is_empty()
    {
        return false;
    }
    if diting_net::cache_policy::get_header_ci(&resp.headers, "set-cookie").is_some()
        || diting_net::cache_policy::get_header_ci(&resp.headers, "vary").is_some()
    {
        return false;
    }
    let pol = diting_net::cache_policy::parse_response_cache_policy(&resp.headers, false);
    if !pol.store || pol.requires_validation || pol.max_age_secs == Some(0) {
        return false;
    }
    if diting_net::cache_policy::get_header_ci(&resp.headers, "pragma")
        .is_some_and(|v| v.to_ascii_lowercase().contains("no-cache"))
    {
        return false;
    }
    if diting_net::cache_policy::get_header_ci(&resp.headers, "cache-control")
        .is_some_and(|v| v.to_ascii_lowercase().contains("must-revalidate"))
    {
        return false;
    }
    true
}

/// Coalesce concurrent identical cacheable `GET` image subresource fetches
/// (matching Chromium `MemoryCache` / HTML §4.8.4.3.5 in-flight deduplication):
/// when a page renders dozens of `<img src="same.jpg">` elements in one turn,
/// only the leader opens a TCP connection; followers await the leader's result
/// and fall back to independent wire fetches whenever the response carries
/// `no-store`/`no-cache`/`max-age=0`/`Set-Cookie`/`Vary`/redirect/error.
async fn run_bg_fetch_walk_maybe_coalesced(
    deps: &mut FetchWalkDeps,
    is_image_dest: bool,
) -> Result<FetchWalkOutcome, diting_runtime::JsErrorBox> {
    if !is_image_dest {
        return fetch_url_walk(deps).await;
    }
    let has_obs = match deps.callbacks.as_ref() {
        Some(cbs) => cbs.has_request_callbacks().await || cbs.has_response_callbacks().await,
        None => false,
    };
    let Some(key) = (!has_obs).then(|| build_in_flight_img_key(deps)).flatten() else {
        return fetch_url_walk(deps).await;
    };

    enum SlotRole {
        Leader(Box<InFlightImgLeaderGuard>),
        Follower(tokio::sync::watch::Receiver<Option<InFlightImgOutcome>>),
    }
    let role = {
        let mut map = in_flight_img_map()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rx) = map.get(&key) {
            SlotRole::Follower(rx.clone())
        } else {
            let (tx, rx) = tokio::sync::watch::channel(None);
            map.insert(key.clone(), rx);
            SlotRole::Leader(Box::new(InFlightImgLeaderGuard {
                key,
                tx,
                published: false,
            }))
        }
    };

    match role {
        SlotRole::Follower(mut rx) => {
            if let Ok(guard) = rx.wait_for(|v| v.is_some()).await
                && let Some(InFlightImgOutcome::Shared(shared)) = guard.as_ref()
            {
                return Ok(FetchWalkOutcome {
                    resp: (**shared).clone(),
                    network: None,
                });
            }
            fetch_url_walk(deps).await
        }
        SlotRole::Leader(leader) => {
            let res = fetch_url_walk(deps).await;
            match &res {
                Ok(outcome) if is_coalesce_shareable_image_response(deps, &outcome.resp) => {
                    let mut shared_resp = outcome.resp.clone();
                    shared_resp.from_cache = Some(true);
                    shared_resp.redirect_start_ms = Some(0.0);
                    shared_resp.redirect_end_ms = Some(0.0);
                    shared_resp.response_start_ms = Some(0.0);
                    shared_resp.first_interim_response_start_ms = None;
                    shared_resp.final_response_headers_start_ms = None;
                    leader.publish(InFlightImgOutcome::Shared(Arc::new(shared_resp)));
                }
                _ => {
                    leader.publish(InFlightImgOutcome::Fallback);
                }
            }
            res
        }
    }
}

/// Eagerly spawn `fetch_url_walk` on the multi-thread background network
/// runtime so HTTP/2, TLS, DNS, and response-body I/O never stall while a
/// page's V8/layout worker thread is busy. Pass `cancel_on_drop = false` for
/// `keepalive: true` fetches that must outlive worker/popup/iframe teardown.
pub(crate) fn spawn_bg_fetch_walk(
    mut deps: FetchWalkDeps,
    timeout_ms: Option<u64>,
    cancel_on_drop: bool,
    is_image_dest: bool,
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
        let _active_guard = BgNetActiveGuard::enter(&BG_NET_ACTIVE_WALKS, &BG_NET_TOTAL_WALKS);
        let _keepalive_permit = keepalive_permit;
        let run_walk = async {
            if let Some(ms) = effective_timeout_ms {
                let budget = std::time::Duration::from_millis(ms.max(1));
                match tokio::time::timeout(
                    budget,
                    run_bg_fetch_walk_maybe_coalesced(&mut deps, is_image_dest),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => Err(diting_runtime::JsErrorBox::generic(format!(
                        "XHR_TIMEOUT: request timed out after {ms}ms"
                    ))),
                }
            } else {
                run_bg_fetch_walk_maybe_coalesced(&mut deps, is_image_dest).await
            }
        };
        let res = match cancel_rx {
            Some(cr) => tokio::select! {
                r = run_walk => r,
                _ = cr => Err(diting_runtime::JsErrorBox::generic("fetch cancelled")),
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
        && let Ok(target_u) = url::Url::parse(blocked_s)
    {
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

/// Complete an eagerly-spawned background-runtime fetch walk on the V8 thread.
pub(crate) async fn finish_timed_xhr_walk(
    state: Rc<RefCell<OpState>>,
    spawned: Result<BgFetchHandle, String>,
    settle_key: String,
    worker_wid: Option<String>,
    intercept_row_id: Option<String>,
    rt_sec_fetch_dest: Option<&'static str>,
    is_image_dest: bool,
) -> Result<FetchOpPayload, diting_runtime::JsErrorBox> {
    let (rx, _cancel_guard) = spawned.map_err(diting_runtime::JsErrorBox::generic)?;
    let (walk_res, mut deps) = rx.await.map_err(|_| {
        diting_runtime::JsErrorBox::generic("XHR_TIMEOUT: background transport cancelled")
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
    if let Some(ev) = outcome.network.as_mut() {
        let preserve_raw = cfg!(feature = "screenshot") && is_image_dest;
        let request_id = record_fetch_network_event(&state.borrow(), ev, preserve_raw);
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
        if is_image_dest
            && outcome.resp.status == 200
            && !ev.raw_bytes.is_empty()
            && ev.raw_bytes.len() <= 2 * 1024 * 1024
        {
            let bytes = std::mem::take(&mut ev.raw_bytes);
            let shared = state.borrow().borrow::<SharedState>().clone();
            let mut gs = shared.borrow_mut();
            super::super::storage::store_image_bytes(&mut gs, ev.url.clone(), bytes);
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
) -> Result<FetchOpResponse, diting_runtime::JsErrorBox> {
    let (tx, rx) = std::sync::mpsc::channel();
    let abandon_url = deps.url.clone();
    let abandon_method = deps.method.clone();
    let abandon_started = deps.started_unix;
    let isolate = state.try_borrow::<v8::IsolateHandle>().cloned();
    let watchdog_fired = state
        .try_borrow::<crate::runtime::StaleTerminationFlag>()
        .map(|flag| flag.0.clone());
    let permit = acquire_sync_xhr_permit().map_err(diting_runtime::JsErrorBox::generic)?;
    let rt = shared_xhr_bg_runtime().map_err(diting_runtime::JsErrorBox::generic)?;

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let walk_budget = std::time::Duration::from_millis(timeout_ms.saturating_add(1_000));
    rt.spawn(async move {
        let _active_guard =
            BgNetActiveGuard::enter(&BG_NET_ACTIVE_SYNC_XHR, &BG_NET_TOTAL_SYNC_XHR);
        let _permit = permit;
        let result = tokio::select! {
            r = run_sync_walk_with_intercept(&mut deps) => r,
            _ = cancel_rx => Err(diting_runtime::JsErrorBox::generic(
                "sync XHR abandoned by the page thread",
            )),
            _ = tokio::time::sleep(walk_budget) => Err(diting_runtime::JsErrorBox::generic(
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
            return Err(diting_runtime::JsErrorBox::generic(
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
            return Err(diting_runtime::JsErrorBox::generic(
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
                return Err(diting_runtime::JsErrorBox::generic(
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
    let mut outcome = result?;
    if let Some(ev) = outcome.network.as_mut() {
        let recorded = record_fetch_network_event(state, ev, false);
        super::super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
    Ok(outcome.resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn make_img_deps(
        url: &str,
        http_client: Arc<diting_net::HttpClient>,
        http_cache: Arc<diting_net::HttpCache>,
    ) -> FetchWalkDeps {
        let origin = url::Url::parse(url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        FetchWalkDeps {
            url: url.to_string(),
            method: "GET".to_string(),
            custom_headers: HashMap::new(),
            body_bytes: Vec::new(),
            page_origin: origin,
            mode: "no-cors".to_string(),
            redirect_mode: "follow".to_string(),
            credentials: super::super::super::FetchCredentials::Include,
            cookie_jar: Some(Arc::clone(&http_client.cookie_jar)),
            in_flight: None,
            in_flight_list: None,
            http_client: Some(http_client),
            proxy_url: None,
            document_url: url.to_string(),
            referrer_policy: String::new(),
            referrer_init: "about:client".to_string(),
            callbacks: None,
            failures: Vec::new(),
            started_unix: 0.0,
            allow_stream: false,
            force_stream: false,
            has_explicit_signal: false,
            cache_mode: "default".to_string(),
            live_stream: None,
            intercept_tx: None,
            intercept_row_id: None,
            intercept_resource_type: "Image".to_string(),
            sw_initial_hop: None,
            base_custom_headers: HashMap::new(),
            hop_headers_replaced: false,
            cache_disabled: false,
            preflight_cache: Arc::new(Mutex::new(
                super::super::super::cors::CorsPreflightCache::default(),
            )),
            http_cache,
            basic_auth_store: Arc::new(Mutex::new(
                super::super::super::fetch_auth::BasicAuthStore::default(),
            )),
            explicit_basic_auth: None,
            force_preflight: false,
            is_stream_upload: false,
            require_b64: true,
            csp_policy: None,
            csp_kind: None,
            csp_nonce: None,
            csp_blocked_url: None,
            skip_doc_csp: true,
            upgrade_insecure_requests: false,
            site_chain: Vec::new(),
            initiator_url: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_image_fetches_coalesce_and_respect_no_store_and_non_image() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let img_hits = Arc::new(AtomicUsize::new(0));
        let nostore_hits = Arc::new(AtomicUsize::new(0));
        let non_img_hits = Arc::new(AtomicUsize::new(0));
        let img_hits_srv = Arc::clone(&img_hits);
        let nostore_hits_srv = Arc::clone(&nostore_hits);
        let non_img_hits_srv = Arc::clone(&non_img_hits);

        let srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let ih = Arc::clone(&img_hits_srv);
                let nh = Arc::clone(&nostore_hits_srv);
                let fh = Arc::clone(&non_img_hits_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    // Brief hold so concurrent requests overlap in-flight.
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                    let resp = if first_line.contains("/nostore.jpg") {
                        nh.fetch_add(1, Ordering::SeqCst);
                        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nCache-Control: no-store\r\nContent-Length: 4\r\nConnection: close\r\n\r\nIMG!"
                    } else if first_line.contains("/api.json") {
                        fh.fetch_add(1, Ordering::SeqCst);
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                    } else {
                        ih.fetch_add(1, Ordering::SeqCst);
                        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\nConnection: close\r\n\r\nIMG!"
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let jar = Arc::new(diting_net::CookieJar::new());
        let hc = Arc::new(diting_net::HttpClient::with_full_options(jar, None, true));
        let cache = hc.http_cache();

        // 1. 8 concurrent identical image GETs coalesce into 1 wire request.
        let img_url = format!("http://127.0.0.1:{port}/placeholder.jpg");
        let mut handles = Vec::new();
        for _ in 0..8 {
            let deps = make_img_deps(
                &img_url,
                Arc::new(hc.clone_for_other_runtime()),
                Arc::clone(&cache),
            );
            handles.push(spawn_bg_fetch_walk(deps, None, true, true).unwrap());
        }
        for (rx, _cancel) in handles {
            let (res, _) = rx.await.unwrap();
            let out = res.unwrap();
            assert_eq!(out.resp.status, 200);
            assert_eq!(out.resp.body_base64.as_deref(), Some("SU1HIQ=="));
        }
        assert_eq!(
            img_hits.load(Ordering::SeqCst),
            1,
            "8 concurrent identical image GETs must coalesce into 1 wire hit"
        );

        // 2. Cache-Control: no-store must NOT share across followers (all 4 hit wire).
        let nostore_url = format!("http://127.0.0.1:{port}/nostore.jpg");
        let mut ns_handles = Vec::new();
        for _ in 0..4 {
            let deps = make_img_deps(
                &nostore_url,
                Arc::new(hc.clone_for_other_runtime()),
                Arc::clone(&cache),
            );
            ns_handles.push(spawn_bg_fetch_walk(deps, None, true, true).unwrap());
        }
        for (rx, _cancel) in ns_handles {
            let (res, _) = rx.await.unwrap();
            assert_eq!(res.unwrap().resp.status, 200);
        }
        assert_eq!(
            nostore_hits.load(Ordering::SeqCst),
            4,
            "no-store image responses must fall back to independent wire fetches"
        );

        // 3. Non-image fetches (is_image_dest = false) must never coalesce.
        let api_url = format!("http://127.0.0.1:{port}/api.json");
        let mut api_handles = Vec::new();
        for _ in 0..4 {
            let deps = make_img_deps(
                &api_url,
                Arc::new(hc.clone_for_other_runtime()),
                Arc::clone(&cache),
            );
            api_handles.push(spawn_bg_fetch_walk(deps, None, true, false).unwrap());
        }
        for (rx, _cancel) in api_handles {
            let (res, _) = rx.await.unwrap();
            assert_eq!(res.unwrap().resp.status, 200);
        }
        assert_eq!(
            non_img_hits.load(Ordering::SeqCst),
            4,
            "non-image fetches must never coalesce"
        );

        srv.abort();
    }
}
