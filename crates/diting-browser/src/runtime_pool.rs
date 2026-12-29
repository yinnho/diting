//! Unified bounded `IsolateWorkerPool` hosting all V8 page executions across
//! persistent sessions (`SessionActor`) and stateless oneshot handlers
//! (`/fetch`, `/click`, `/eval`, `/screenshot`, `/video`, `/pdf`, `/v1/scrape`).
//!
//! Multiplexes up to `K` (`DITING_CONTEXTS_PER_ISOLATE`, default 4) concurrent
//! V8 tasks onto each worker OS thread's single `current_thread` Tokio runtime,
//! `LocalSet`, and thread-local `SharedIsolateScope` with a 32 MiB native stack
//! (`server::v8_stack_size()`).
//!
//! Each task owns an independent `Page` / `JsRuntime` / `v8::Context` on its
//! worker's shared `v8::OwnedIsolate` (or a dedicated 1:1 worker when
//! `dedicated == true` or `DITING_CONTEXTS_PER_ISOLATE == 1`). When the last
//! task on a worker finishes, the worker removes itself under the pool lock,
//! drains its `LocalSet`, disposes `SharedIsolateScope` (returning V8 pages to
//! `0K`), flushes per-runtime HTTP pools, clears thread-local caches, runs
//! `release_to_os()`, and only then acknowledges any closing session's `oneshot`
//! reply.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::session::{NavFrameShared, SessionCommand};

thread_local! {
    static IN_V8_WORKER: Cell<bool> = const { Cell::new(false) };
}

/// Returns `true` when the current OS thread is an isolate worker (or nested
/// V8 runtime) thread so sync callers can avoid re-entering and deadlocking
/// the worker pool.
pub(crate) fn is_on_v8_worker_thread() -> bool {
    IN_V8_WORKER.with(Cell::get)
}

pub(crate) struct V8WorkerThreadGuard(bool);

impl V8WorkerThreadGuard {
    pub(crate) fn enter() -> Self {
        let prev = IN_V8_WORKER.with(|f| {
            let old = f.get();
            f.set(true);
            old
        });
        Self(prev)
    }
}

impl Drop for V8WorkerThreadGuard {
    fn drop(&mut self) {
        IN_V8_WORKER.with(|f| f.set(self.0));
    }
}

/// Per-session launch overrides applied to `Page` BEFORE the initial
/// `start_url` navigation (user-agent, locale, timezone, native geolocation,
/// viewport/mobile).
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionOverrides {
    pub(crate) user_agent: Option<String>,
    pub(crate) locale: Option<String>,
    pub(crate) timezone: Option<String>,
    pub(crate) geolocation: Option<(f64, f64, f64)>,
    pub(crate) viewport: Option<(Option<u32>, Option<u32>, bool)>,
}

/// Owned parameters required to start one [`crate::session::run_session_actor_task`]
/// on an isolate worker thread.
pub(crate) struct SessionLaunch {
    pub(crate) session_id: String,
    pub(crate) start_url: Option<String>,
    pub(crate) use_proxy: bool,
    pub(crate) strict_direct: bool,
    pub(crate) cookies: Vec<String>,
    pub(crate) cookies_v2: Vec<diting::diting_net::cookies::CookieInfo>,
    pub(crate) storage: Option<Value>,
    pub(crate) account: Option<(String, String)>,
    pub(crate) overrides: SessionOverrides,
    pub(crate) cookie_jar: Option<Arc<diting::diting_net::CookieJar>>,
    pub(crate) http_cache: Option<Arc<diting::diting_net::HttpCache>>,
    pub(crate) origin_ctx: Option<diting::SharedOriginContext>,
    pub(crate) storage_partition: Option<String>,
    pub(crate) proxy_url: Option<String>,
    pub(crate) proxy_bypass_list: Option<String>,
    pub(crate) nav_shared: Arc<NavFrameShared>,
    pub(crate) close_requested: Arc<AtomicBool>,
    pub(crate) close_notify: Arc<tokio::sync::Notify>,
    pub(crate) cmd_rx: mpsc::Receiver<SessionCommand>,
}

type OneshotTask =
    Box<dyn FnOnce(tokio::runtime::Handle) -> Pin<Box<dyn Future<Output = ()>>> + Send + 'static>;

enum WorkerJob {
    Session(Box<SessionLaunch>),
    Oneshot(OneshotTask),
}

/// Lock-free / shared worker metadata exposed to both the pool registry and
/// each `SessionActor` task running on that worker's `LocalSet`.
pub(crate) struct WorkerShared {
    active_atomic: AtomicUsize,
    cordoned: AtomicBool,
    active_session_id: Arc<Mutex<Option<String>>>,
    last_shared_shrink: Mutex<Option<std::time::Instant>>,
}

impl WorkerShared {
    fn new(cordoned: bool) -> Self {
        Self {
            active_atomic: AtomicUsize::new(0),
            cordoned: AtomicBool::new(cordoned),
            active_session_id: Arc::new(Mutex::new(None)),
            last_shared_shrink: Mutex::new(None),
        }
    }

    pub(crate) fn is_cordoned(&self) -> bool {
        self.cordoned.load(Ordering::Acquire)
    }

    pub(crate) fn cordon(&self) {
        self.cordoned.store(true, Ordering::SeqCst);
    }
}

/// Per-task handle into the owning isolate worker, passed to
/// [`crate::session::run_session_actor_task`].
pub(crate) struct WorkerTaskContext {
    shared: Arc<WorkerShared>,
}

impl WorkerTaskContext {
    fn new(shared: Arc<WorkerShared>) -> Self {
        Self { shared }
    }

    /// Lock-free snapshot of concurrent tasks hosted on this worker thread.
    pub(crate) fn active_sessions(&self) -> usize {
        self.shared.active_atomic.load(Ordering::Acquire)
    }

    /// Prevent any new tasks from joining this worker (used on inspector
    /// attachment, wedged isolate detection, or repeated heap-guard strikes).
    pub(crate) fn cordon(&self) {
        self.shared.cordon();
    }

    /// Shared slot naming whichever session currently holds this worker's
    /// synchronous poll/V8 turn (consumed by `pause_eval::terminate_execution`).
    pub(crate) fn active_session_id(&self) -> &Arc<Mutex<Option<String>>> {
        &self.shared.active_session_id
    }

    /// Claim permission to run an isolate-wide STW GC (`low_memory_notification`)
    /// on a shared worker, throttled to at most once per `min_interval` so
    /// sibling sessions going idle back-to-back do not stall each other.
    pub(crate) fn try_claim_shared_shrink(&self, min_interval: Duration) -> bool {
        let mut last = self
            .shared
            .last_shared_shrink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < min_interval) {
            return false;
        }
        *last = Some(std::time::Instant::now());
        true
    }
}

/// Panic-safe swap guard for one synchronous `Future::poll` turn on a worker.
/// Swapping `stashed` with the worker slot avoids per-poll heap allocations
/// and preserves nesting if a poll ever re-enters.
struct ActiveSessionGuard<'a> {
    slot: &'a Mutex<Option<String>>,
    stashed: &'a mut Option<String>,
}

impl<'a> ActiveSessionGuard<'a> {
    fn enter(slot: &'a Mutex<Option<String>>, stashed: &'a mut Option<String>) -> Self {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::swap(&mut *guard, stashed);
        drop(guard);
        Self { slot, stashed }
    }
}

impl Drop for ActiveSessionGuard<'_> {
    fn drop(&mut self) {
        {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(&mut *guard, self.stashed);
        }
        // Any `pause_eval::terminate_execution` targeting this session held
        // `self.slot` until `handle.terminate_execution()` completed; clear any
        // stray isolate-wide termination right after releasing the slot so the
        // next sibling turn on this SharedIsolate always starts clean.
        diting::cancel_current_shared_isolate_termination();
    }
}

struct WithActiveSession<F> {
    slot: Arc<Mutex<Option<String>>>,
    session_id: Option<String>,
    fut: Pin<Box<F>>,
}

impl<F: Future> Future for WithActiveSession<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _guard = ActiveSessionGuard::enter(&this.slot, &mut this.session_id);
        this.fut.as_mut().poll(cx)
    }
}

/// Run `fut` while keeping `slot` set to `Some(session_id)` for every
/// synchronous `Future::poll` turn and automatically clearing it across every
/// `.await` yield, completion, or panic unwind.
pub(crate) fn with_active_session<F: Future>(
    slot: Arc<Mutex<Option<String>>>,
    session_id: String,
    fut: F,
) -> impl Future<Output = F::Output> {
    WithActiveSession {
        slot,
        session_id: Some(session_id),
        fut: Box::pin(fut),
    }
}

struct OneshotPollGuard;

impl Drop for OneshotPollGuard {
    fn drop(&mut self) {
        diting::cancel_current_shared_isolate_termination();
    }
}

struct WithOneshotCleanup<F: ?Sized> {
    fut: Pin<Box<F>>,
}

impl<F: Future + ?Sized> Future for WithOneshotCleanup<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let _guard = OneshotPollGuard;
        self.get_mut().fut.as_mut().poll(cx)
    }
}

const WORKER_LAUNCH_CAPACITY: usize = 64;

struct WorkerEntry<T> {
    id: u64,
    thread_id: std::thread::ThreadId,
    launch_tx: mpsc::Sender<T>,
    active_sessions: usize,
    closing: bool,
    shutdown_tx: Option<oneshot::Sender<()>>,
    shared: Arc<WorkerShared>,
}

struct PoolInner<T> {
    workers: Vec<WorkerEntry<T>>,
}

struct IsolateWorkerPool<T> {
    inner: Mutex<PoolInner<T>>,
}

impl<T> IsolateWorkerPool<T> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(PoolInner {
                workers: Vec::new(),
            }),
        }
    }

    fn checkout_or_spawn<F>(
        &self,
        mut item: T,
        dedicated: bool,
        max_contexts: usize,
        spawn_worker: F,
    ) -> Result<(std::thread::ThreadId, u64), String>
    where
        F: FnOnce(
            u64,
            Arc<WorkerShared>,
            mpsc::Receiver<T>,
            oneshot::Receiver<()>,
            bool,
        ) -> Result<std::thread::ThreadId, String>,
    {
        let force_dedicated = dedicated || max_contexts <= 1;
        if !force_dedicated {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let candidate = inner
                    .workers
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| {
                        !w.closing
                            && !w.shared.is_cordoned()
                            && w.active_sessions < max_contexts
                            && !diting::diting_js::runtime::is_zombie_thread(w.thread_id)
                    })
                    .min_by_key(|(_, w)| w.active_sessions)
                    .map(|(idx, _)| idx);
                let Some(idx) = candidate else {
                    break;
                };
                match inner.workers[idx].launch_tx.try_send(item) {
                    Ok(()) => {
                        let w = &mut inner.workers[idx];
                        w.active_sessions += 1;
                        w.shared
                            .active_atomic
                            .store(w.active_sessions, Ordering::Release);
                        return Ok((w.thread_id, w.id));
                    }
                    Err(mpsc::error::TrySendError::Closed(returned)) => {
                        inner.workers[idx].closing = true;
                        inner.workers.remove(idx);
                        item = returned;
                    }
                    Err(mpsc::error::TrySendError::Full(returned)) => {
                        inner.workers[idx].shared.cordon();
                        item = returned;
                    }
                }
            }
        }

        // Spawn the worker OS thread outside `self.inner.lock()`, then insert
        // its slot and send the initial launch while holding the lock so the
        // worker can never complete its first task before its slot exists.
        let worker_id = NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(WorkerShared::new(force_dedicated));
        shared.active_atomic.store(1, Ordering::Release);
        let (launch_tx, launch_rx) = mpsc::channel(WORKER_LAUNCH_CAPACITY);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let use_shared_isolate = !force_dedicated;
        let thread_id = spawn_worker(
            worker_id,
            Arc::clone(&shared),
            launch_rx,
            shutdown_rx,
            use_shared_isolate,
        )?;

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = WorkerEntry {
            id: worker_id,
            thread_id,
            launch_tx,
            active_sessions: 1,
            closing: false,
            shutdown_tx: Some(shutdown_tx),
            shared,
        };
        if let Err(err) = entry.launch_tx.try_send(item) {
            return Err(format!("isolate worker {worker_id} launch failed: {err}"));
        }
        inner.workers.push(entry);
        Ok((thread_id, worker_id))
    }

    /// Decrement `worker_id`'s active count under the pool lock. When it hits
    /// `0`, marks the worker `closing`, removes it from the pool so no new
    /// task can race in, and returns `Some(shutdown_tx)` to stop the worker
    /// accept loop.
    fn finish_session(&self, worker_id: u64) -> Option<oneshot::Sender<()>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let idx = inner.workers.iter().position(|w| w.id == worker_id)?;
        let w = &mut inner.workers[idx];
        w.active_sessions = w.active_sessions.saturating_sub(1);
        w.shared
            .active_atomic
            .store(w.active_sessions, Ordering::Release);
        if w.active_sessions == 0 {
            w.closing = true;
            let shutdown_tx = w.shutdown_tx.take();
            inner.workers.remove(idx);
            shutdown_tx
        } else {
            None
        }
    }

    fn worker_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .workers
            .len()
    }
}

static NEXT_WORKER_ID: AtomicU64 = AtomicU64::new(1);

static POOL: LazyLock<IsolateWorkerPool<WorkerJob>> = LazyLock::new(IsolateWorkerPool::new);

/// Bounded set of session IDs that tripped the 3-strike heap guard while on a
/// shared isolate worker. If revived, they are quarantined onto a dedicated
/// 1:1 isolate worker so a leaking page cannot starve sibling shops again.
const MAX_QUARANTINED_SESSIONS: usize = 256;

static QUARANTINED_SESSIONS: LazyLock<Mutex<std::collections::VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(std::collections::VecDeque::new()));

pub(crate) fn quarantine_session_for_dedicated_worker(session_id: &str) {
    let mut q = QUARANTINED_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if q.iter().any(|s| s == session_id) {
        return;
    }
    if q.len() >= MAX_QUARANTINED_SESSIONS {
        q.pop_front();
    }
    q.push_back(session_id.to_string());
}

pub(crate) fn is_session_quarantined(session_id: &str) -> bool {
    QUARANTINED_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|s| s == session_id)
}

pub(crate) fn clear_session_quarantine(session_id: &str) {
    QUARANTINED_SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|s| s != session_id);
}

/// Schedule `launch` onto an isolate worker thread and return that OS thread's
/// `(ThreadId, worker_id)` (`diting-iso-w{worker_id}`).
///
/// When `dedicated` is `true` or `DITING_CONTEXTS_PER_ISOLATE <= 1`, spawns a
/// cordoned 1:1 worker thread (exact legacy behavior). Otherwise packs up to
/// `DITING_CONTEXTS_PER_ISOLATE` tasks onto the least-loaded eligible worker.
pub(crate) fn spawn_session(
    launch: SessionLaunch,
    dedicated: bool,
) -> Result<(std::thread::ThreadId, u64), String> {
    let max_contexts = diting::env_knobs::contexts_per_isolate();
    POOL.checkout_or_spawn(
        WorkerJob::Session(Box::new(launch)),
        dedicated,
        max_contexts,
        spawn_worker_thread,
    )
}

/// Number of currently live isolate worker threads (`diting-iso-w*`) in the pool.
pub(crate) fn active_worker_count() -> usize {
    POOL.worker_count()
}

/// Schedule a stateless oneshot V8 page future directly onto the unified
/// isolate worker pool and return an async receiver for its result (zero
/// Tokio `spawn_blocking` hop).
pub(crate) fn spawn_oneshot<F, T>(f: F) -> Result<oneshot::Receiver<anyhow::Result<T>>, String>
where
    F: FnOnce(tokio::runtime::Handle) -> Pin<Box<dyn Future<Output = anyhow::Result<T>>>>
        + Send
        + 'static,
    T: Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    let task: OneshotTask = Box::new(move |handle| {
        Box::pin(async move {
            let res = f(handle).await;
            let _ = tx.send(res);
        })
    });
    let max_contexts = diting::env_knobs::contexts_per_isolate();
    POOL.checkout_or_spawn(
        WorkerJob::Oneshot(task),
        false,
        max_contexts,
        spawn_worker_thread,
    )?;
    Ok(rx)
}

/// Schedule a stateless oneshot V8 page future directly onto the unified
/// isolate worker pool and return a synchronous `std::sync::mpsc::Receiver`
/// for blocking test callers (safe even if invoked from a `current_thread`
/// Tokio test runtime).
#[cfg(test)]
pub(crate) fn spawn_oneshot_sync<F, T>(
    f: F,
) -> Result<std::sync::mpsc::Receiver<anyhow::Result<T>>, String>
where
    F: FnOnce(tokio::runtime::Handle) -> Pin<Box<dyn Future<Output = anyhow::Result<T>>>>
        + Send
        + 'static,
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let task: OneshotTask = Box::new(move |handle| {
        Box::pin(async move {
            let res = f(handle).await;
            let _ = tx.send(res);
        })
    });
    let max_contexts = diting::env_knobs::contexts_per_isolate();
    POOL.checkout_or_spawn(
        WorkerJob::Oneshot(task),
        false,
        max_contexts,
        spawn_worker_thread,
    )?;
    Ok(rx)
}

fn spawn_worker_thread(
    worker_id: u64,
    shared: Arc<WorkerShared>,
    launch_rx: mpsc::Receiver<WorkerJob>,
    shutdown_rx: oneshot::Receiver<()>,
    use_shared_isolate: bool,
) -> Result<std::thread::ThreadId, String> {
    let handle = std::thread::Builder::new()
        .name(format!("diting-iso-w{worker_id}"))
        // Deep stack for the V8 isolate — see server::v8_stack_size.
        // A default 2 MB thread dies on minified SPA recursion
        // (juejin.cn class) before the page renders.
        .stack_size(crate::server::v8_stack_size())
        .spawn(move || {
            run_isolate_worker(
                worker_id,
                shared,
                launch_rx,
                shutdown_rx,
                use_shared_isolate,
            );
        })
        .map_err(|e| format!("failed to spawn isolate worker thread {worker_id}: {e}"))?;
    Ok(handle.thread().id())
}

/// Panic-safe completion guard for one spawned task inside
/// [`run_isolate_worker`]. Guarantees `POOL.finish_session` runs even on task
/// unwind so a worker slot can never leak.
struct SessionCompletionGuard {
    worker_id: u64,
    shared: Arc<WorkerShared>,
    iso_scope: Rc<RefCell<Option<diting::SharedIsolateScope>>>,
    final_reply: Rc<RefCell<Option<oneshot::Sender<()>>>>,
    close_reply: Option<oneshot::Sender<()>>,
    normal_exit: bool,
}

impl Drop for SessionCompletionGuard {
    fn drop(&mut self) {
        let wedged = self
            .iso_scope
            .borrow()
            .as_ref()
            .is_some_and(|scope| scope.is_wedged());
        if !self.normal_exit
            || wedged
            || diting::diting_js::runtime::is_zombie_thread(std::thread::current().id())
        {
            self.shared.cordon();
        }
        let reply = self.close_reply.take();
        if let Some(shutdown_tx) = POOL.finish_session(self.worker_id) {
            if let Some(tx) = reply {
                *self.final_reply.borrow_mut() = Some(tx);
            }
            let _ = shutdown_tx.send(());
        } else {
            // If this task exited abnormally or cordoned the worker (e.g.
            // 3-strike heap guard), reclaim its dead heap immediately so
            // surviving sibling contexts on the shared isolate don't trip the
            // heap ceiling on their very next allocation.
            if (!self.normal_exit || self.shared.is_cordoned())
                && let Some(scope) = self.iso_scope.borrow().as_ref()
            {
                scope.shrink_heap();
            }
            diting::clear_thread_caches();
            crate::release_mem::release_to_os();
            if let Some(tx) = reply {
                let _ = tx.send(());
            }
        }
    }
}

fn run_isolate_worker(
    worker_id: u64,
    shared: Arc<WorkerShared>,
    mut launch_rx: mpsc::Receiver<WorkerJob>,
    mut shutdown_rx: oneshot::Receiver<()>,
    use_shared_isolate: bool,
) {
    let _worker_flag = V8WorkerThreadGuard::enter();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(16)
        .thread_keep_alive(Duration::from_secs(2))
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(
                worker_id,
                "failed to build isolate worker runtime ({err}); cordoning worker"
            );
            shared.cordon();
            // Drain any queued initial launch so its cmd_rx drops cleanly and
            // remove this worker from POOL without panicking the server.
            while launch_rx.try_recv().is_ok() {}
            if let Some(tx) = POOL.finish_session(worker_id) {
                let _ = tx.send(());
            }
            return;
        }
    };

    let rt_handle = rt.handle().clone();
    let final_close_reply: Option<oneshot::Sender<()>> = rt.block_on(async {
        let local = tokio::task::LocalSet::new();
        let iso_scope: Rc<RefCell<Option<diting::SharedIsolateScope>>> = if use_shared_isolate {
            match diting::enter_shared_isolate_scope() {
                Ok(scope) => Rc::new(RefCell::new(Some(scope))),
                Err(err) => {
                    tracing::warn!(
                        worker_id,
                        "failed to enter SharedIsolateScope ({err}); cordoning worker for dedicated fallback"
                    );
                    shared.cordon();
                    Rc::new(RefCell::new(None))
                }
            }
        } else {
            Rc::new(RefCell::new(None))
        };
        let final_reply: Rc<RefCell<Option<oneshot::Sender<()>>>> = Rc::new(RefCell::new(None));

        local
            .run_until(async {
                loop {
                    tokio::select! {
                        biased;
                        maybe_job = launch_rx.recv() => {
                            let Some(job) = maybe_job else {
                                break;
                            };
                            let task_shared = Arc::clone(&shared);
                            let task_iso_scope = Rc::clone(&iso_scope);
                            let task_final_reply = Rc::clone(&final_reply);
                            match job {
                                WorkerJob::Session(launch) => {
                                    tokio::task::spawn_local(async move {
                                        let mut guard = SessionCompletionGuard {
                                            worker_id,
                                            shared: Arc::clone(&task_shared),
                                            iso_scope: task_iso_scope,
                                            final_reply: task_final_reply,
                                            close_reply: None,
                                            normal_exit: false,
                                        };
                                        let worker_ctx = WorkerTaskContext::new(task_shared);
                                        let close_reply =
                                            crate::session::run_session_actor_task(*launch, worker_ctx).await;
                                        guard.close_reply = close_reply;
                                        guard.normal_exit = true;
                                        drop(guard);
                                    });
                                }
                                WorkerJob::Oneshot(task) => {
                                    let handle = rt_handle.clone();
                                    tokio::task::spawn_local(async move {
                                        let mut guard = SessionCompletionGuard {
                                            worker_id,
                                            shared: Arc::clone(&task_shared),
                                            iso_scope: task_iso_scope,
                                            final_reply: task_final_reply,
                                            close_reply: None,
                                            normal_exit: false,
                                        };
                                        WithOneshotCleanup {
                                            fut: task(handle),
                                        }
                                        .await;
                                        guard.normal_exit = true;
                                        drop(guard);
                                    });
                                }
                            }
                        }
                        _ = &mut shutdown_rx => {
                            break;
                        }
                    }
                }
            })
            .await;

        // Drop LocalSet before disposing SharedIsolateScope so every completed
        // task frame has released its context before the OwnedIsolate tears down.
        drop(local);
        let taken_scope = iso_scope.borrow_mut().take();
        drop(taken_scope);

        final_reply.borrow_mut().take()
    });

    // Evict this worker runtime's pooled HTTP/TLS clients before shutting down
    // the runtime so Hyper H2 drivers spawned on this thread are never left
    // behind in `diting_net::client::pool`.
    diting::flush_runtime_pools(rt.handle().id());
    // Wait briefly for short-lived blocking/DNS tasks to finish cleanly
    // instead of keeping blocking pool threads alive for 10s in the background.
    rt.shutdown_timeout(Duration::from_millis(50));
    // Clear thread-local DOM/CSS/text caches BEFORE returning pages to the OS
    // so their heap buffers are purged in the same `mi_collect(true)` pass.
    diting::clear_thread_caches();
    if diting::env_knobs::realm_heap_stats() {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("isolate worker {worker_id} ended\n"),
        );
    }
    crate::release_mem::release_to_os();
    // Acknowledge Close on the last session only after Page, V8 OwnedIsolate,
    // runtime, and TLS caches are dropped and purged so callers observe
    // post-teardown RSS synchronously.
    if let Some(reply) = final_close_reply {
        let _ = reply.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockWorker {
        id: u64,
        thread_id: std::thread::ThreadId,
        shared: Arc<WorkerShared>,
        launch_rx: mpsc::Receiver<String>,
        shutdown_rx: oneshot::Receiver<()>,
        use_shared_isolate: bool,
    }

    fn fresh_thread_id() -> std::thread::ThreadId {
        let h = std::thread::spawn(|| {});
        let id = h.thread().id();
        let _ = h.join();
        id
    }

    fn spawn_mock(
        pool: &IsolateWorkerPool<String>,
        workers: &Arc<Mutex<Vec<MockWorker>>>,
        label: &str,
        dedicated: bool,
        max_contexts: usize,
    ) -> std::thread::ThreadId {
        let workers = Arc::clone(workers);
        pool.checkout_or_spawn(
            label.to_string(),
            dedicated,
            max_contexts,
            move |id, shared, launch_rx, shutdown_rx, use_shared_isolate| {
                let thread_id = fresh_thread_id();
                workers.lock().unwrap().push(MockWorker {
                    id,
                    thread_id,
                    shared,
                    launch_rx,
                    shutdown_rx,
                    use_shared_isolate,
                });
                Ok(thread_id)
            },
        )
        .expect("mock worker spawn must succeed")
        .0
    }

    #[test]
    fn pool_multiplexes_up_to_k_sessions_on_one_worker_and_cleans_up_on_close() {
        let pool = IsolateWorkerPool::<String>::new();
        let workers: Arc<Mutex<Vec<MockWorker>>> = Arc::new(Mutex::new(Vec::new()));
        let k = 3;

        let t1 = spawn_mock(&pool, &workers, "s1", false, k);
        let t2 = spawn_mock(&pool, &workers, "s2", false, k);
        let t3 = spawn_mock(&pool, &workers, "s3", false, k);
        assert_eq!(pool.worker_count(), 1);
        assert_eq!(t1, t2);
        assert_eq!(t2, t3);

        // K+1 overflows onto a second worker.
        let t4 = spawn_mock(&pool, &workers, "s4", false, k);
        assert_eq!(pool.worker_count(), 2);
        assert_ne!(t4, t1);

        let (w0_id, w1_id) = {
            let mut ws = workers.lock().unwrap();
            assert_eq!(ws.len(), 2);
            assert!(ws[0].use_shared_isolate);
            assert!(!ws[0].shared.is_cordoned());
            assert_eq!(ws[0].shared.active_atomic.load(Ordering::Acquire), 3);
            assert_eq!(ws[0].launch_rx.try_recv().unwrap(), "s1");
            assert_eq!(ws[0].launch_rx.try_recv().unwrap(), "s2");
            assert_eq!(ws[0].launch_rx.try_recv().unwrap(), "s3");
            assert!(ws[0].launch_rx.try_recv().is_err());

            assert!(ws[1].use_shared_isolate);
            assert_eq!(ws[1].shared.active_atomic.load(Ordering::Acquire), 1);
            assert_eq!(ws[1].launch_rx.try_recv().unwrap(), "s4");
            (ws[0].id, ws[1].id)
        };

        // Closing the first two sessions on worker 0 keeps it alive.
        assert!(pool.finish_session(w0_id).is_none());
        assert!(pool.finish_session(w0_id).is_none());
        assert_eq!(pool.worker_count(), 2);
        {
            let mut ws = workers.lock().unwrap();
            assert_eq!(ws[0].shared.active_atomic.load(Ordering::Acquire), 1);
            assert!(ws[0].shutdown_rx.try_recv().is_err());
        }

        // Closing the last session on worker 0 removes it and signals shutdown.
        let shutdown_0 = pool
            .finish_session(w0_id)
            .expect("last session must return shutdown_tx");
        assert_eq!(pool.worker_count(), 1);
        shutdown_0.send(()).unwrap();
        {
            let mut ws = workers.lock().unwrap();
            assert_eq!(ws[0].shared.active_atomic.load(Ordering::Acquire), 0);
            assert_eq!(ws[0].shutdown_rx.try_recv(), Ok(()));
        }

        // Closing worker 1 leaves the pool empty; a subsequent session spawns cleanly.
        let shutdown_1 = pool
            .finish_session(w1_id)
            .expect("worker 1 last session must return shutdown_tx");
        shutdown_1.send(()).unwrap();
        assert_eq!(pool.worker_count(), 0);

        let t5 = spawn_mock(&pool, &workers, "s5", false, k);
        assert_eq!(pool.worker_count(), 1);
        assert_ne!(t5, t1);
        assert_ne!(t5, t4);
        let w2_id = workers.lock().unwrap()[2].id;
        assert!(pool.finish_session(w2_id).is_some());
        assert_eq!(pool.worker_count(), 0);
    }

    #[test]
    fn cordoned_worker_routes_new_sessions_to_fresh_worker() {
        let pool = IsolateWorkerPool::<String>::new();
        let workers: Arc<Mutex<Vec<MockWorker>>> = Arc::new(Mutex::new(Vec::new()));
        let k = 4;

        let t1 = spawn_mock(&pool, &workers, "s1", false, k);
        assert_eq!(pool.worker_count(), 1);

        // Cordoning worker 0 isolates all subsequent sessions even while below K.
        {
            let ws = workers.lock().unwrap();
            ws[0].shared.cordon();
        }

        let t2 = spawn_mock(&pool, &workers, "s2", false, k);
        assert_eq!(pool.worker_count(), 2);
        assert_ne!(t2, t1);

        // Additional non-dedicated sessions pack onto the fresh uncordoned worker 1.
        let t3 = spawn_mock(&pool, &workers, "s3", false, k);
        assert_eq!(t3, t2);
        assert_eq!(pool.worker_count(), 2);

        // Dedicated sessions spawn pre-cordoned 1:1 workers without shared isolate.
        let t4 = spawn_mock(&pool, &workers, "s4", true, k);
        assert_ne!(t4, t1);
        assert_ne!(t4, t2);
        assert_eq!(pool.worker_count(), 3);

        // Next shared session joins worker 1 (neither cordoned worker 0 nor dedicated worker 2).
        let t5 = spawn_mock(&pool, &workers, "s5", false, k);
        assert_eq!(t5, t2);
        assert_eq!(pool.worker_count(), 3);

        let (w0_id, w1_id, w2_id) = {
            let ws = workers.lock().unwrap();
            assert_eq!(ws[0].thread_id, t1);
            assert_eq!(ws[0].shared.active_atomic.load(Ordering::Acquire), 1);
            assert!(ws[0].shared.is_cordoned());

            assert_eq!(ws[1].thread_id, t2);
            assert_eq!(ws[1].shared.active_atomic.load(Ordering::Acquire), 3);
            assert!(!ws[1].shared.is_cordoned());
            assert!(ws[1].use_shared_isolate);

            assert_eq!(ws[2].thread_id, t4);
            assert_eq!(ws[2].shared.active_atomic.load(Ordering::Acquire), 1);
            assert!(ws[2].shared.is_cordoned());
            assert!(!ws[2].use_shared_isolate);
            (ws[0].id, ws[1].id, ws[2].id)
        };

        assert!(pool.finish_session(w0_id).is_some());
        assert!(pool.finish_session(w1_id).is_none());
        assert!(pool.finish_session(w1_id).is_none());
        assert!(pool.finish_session(w1_id).is_some());
        assert!(pool.finish_session(w2_id).is_some());
        assert_eq!(pool.worker_count(), 0);
    }

    #[test]
    fn with_active_session_tracks_poll_turns_without_clobbering_siblings() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let slot_a = Arc::clone(&slot);
        let slot_b = Arc::clone(&slot);

        rt.block_on(async {
            let local = tokio::task::LocalSet::new();
            local
                .run_until(async {
                    let h_a = tokio::task::spawn_local(with_active_session(
                        Arc::clone(&slot_a),
                        "s_a".to_string(),
                        async move {
                            for _ in 0..5 {
                                assert_eq!(slot_a.lock().unwrap().as_deref(), Some("s_a"));
                                tokio::task::yield_now().await;
                                assert_eq!(slot_a.lock().unwrap().as_deref(), Some("s_a"));
                            }
                        },
                    ));
                    let h_b = tokio::task::spawn_local(with_active_session(
                        Arc::clone(&slot_b),
                        "s_b".to_string(),
                        async move {
                            for _ in 0..5 {
                                assert_eq!(slot_b.lock().unwrap().as_deref(), Some("s_b"));
                                tokio::task::yield_now().await;
                                assert_eq!(slot_b.lock().unwrap().as_deref(), Some("s_b"));
                            }
                        },
                    ));
                    h_a.await.unwrap();
                    h_b.await.unwrap();
                })
                .await;
        });
        assert_eq!(*slot.lock().unwrap(), None);
    }

    #[test]
    fn try_claim_shared_shrink_throttles_back_to_back_siblings() {
        let shared = Arc::new(WorkerShared::new(false));
        let ctx_a = WorkerTaskContext::new(Arc::clone(&shared));
        let ctx_b = WorkerTaskContext::new(Arc::clone(&shared));

        assert!(ctx_a.try_claim_shared_shrink(Duration::from_secs(10)));
        assert!(
            !ctx_b.try_claim_shared_shrink(Duration::from_secs(10)),
            "sibling on same worker must not trigger immediate back-to-back STW GC"
        );
        assert!(
            ctx_b.try_claim_shared_shrink(Duration::ZERO),
            "elapsed interval allows the next shared shrink"
        );
    }

    #[test]
    fn quarantined_session_forces_dedicated_worker_until_cleared() {
        let sid = "s_wave2_quarantine_test";
        clear_session_quarantine(sid);
        assert!(!is_session_quarantined(sid));

        quarantine_session_for_dedicated_worker(sid);
        assert!(is_session_quarantined(sid));

        // Passing `dedicated = is_session_quarantined(sid)` puts the session
        // onto a cordoned 1:1 dedicated worker instead of sharing an existing pool worker.
        let pool: IsolateWorkerPool<String> = IsolateWorkerPool::new();
        let workers: Arc<Mutex<Vec<MockWorker>>> = Arc::new(Mutex::new(Vec::new()));
        let t_shared = spawn_mock(&pool, &workers, "normal_1", false, 4);
        let t_quarantined = spawn_mock(&pool, &workers, sid, is_session_quarantined(sid), 4);
        assert_ne!(
            t_shared, t_quarantined,
            "quarantined session must be isolated onto its own dedicated worker"
        );
        {
            let ws = workers.lock().unwrap();
            assert!(!ws[0].shared.is_cordoned());
            assert!(ws[1].shared.is_cordoned());
            assert!(!ws[1].use_shared_isolate);
        }

        clear_session_quarantine(sid);
        assert!(!is_session_quarantine_check(sid));
    }

    fn is_session_quarantine_check(sid: &str) -> bool {
        is_session_quarantined(sid)
    }

    #[test]
    fn wave_g_spawn_failure_returns_err_instead_of_panicking() {
        let pool: IsolateWorkerPool<String> = IsolateWorkerPool::new();
        let res = pool.checkout_or_spawn(
            "s_fail".to_string(),
            true,
            4,
            |_id, _shared, _rx, _shutdown, _use_shared| Err("OS thread limit reached".to_string()),
        );
        assert!(res.is_err(), "spawn error must propagate cleanly: {res:?}");
        assert_eq!(pool.worker_count(), 0);
    }

    #[test]
    fn checkout_or_spawn_returns_matching_worker_id_for_diagnostics() {
        let pool = IsolateWorkerPool::<String>::new();
        let workers: Arc<Mutex<Vec<MockWorker>>> = Arc::new(Mutex::new(Vec::new()));
        let w_clone = Arc::clone(&workers);
        let (tid, wid) = pool
            .checkout_or_spawn(
                "s_diag".to_string(),
                true,
                4,
                move |id, shared, launch_rx, shutdown_rx, use_shared_isolate| {
                    let thread_id = fresh_thread_id();
                    w_clone.lock().unwrap().push(MockWorker {
                        id,
                        thread_id,
                        shared,
                        launch_rx,
                        shutdown_rx,
                        use_shared_isolate,
                    });
                    Ok(thread_id)
                },
            )
            .expect("spawn must succeed");
        let w = workers.lock().unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].id, wid);
        assert_eq!(w[0].thread_id, tid);
    }
}
