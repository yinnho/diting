//! Paused-V8 Inspector evaluation bypass, active-JS isolate interrupt registry,
//! and FIFO enqueue signaling for the CDP command lane.
//!
//! When V8 is synchronously parked inside `run_message_loop_on_pause`, the
//! session actor thread is blocked pumping `InspectorCommand` messages rather
//! than its `SessionCommand` channel. Routing read/mutation `Eval`,
//! `EvalRemote`, `CallOn`, and `PageMetrics` helpers through the live
//! `V8InspectorSession` via `Runtime.evaluate` lets `DOM.*`, `CSS.*`,
//! `Page.getLayoutMetrics`, `Runtime.getProperties`, `Runtime.callFunctionOn`,
//! and paused page-mutation commands complete in-place without resuming the
//! outer script.
//!
//! When V8 is actively executing non-yielding JavaScript (`for (;;) {}`), the
//! per-session `ISOLATE_INTERRUPTS` registry lets IO-lane CDP commands
//! (`Debugger.*`, `Profiler.*`, `Runtime.terminateExecution`, `Page.crash`,
//! teardown) interrupt or terminate the isolate via `IsolateHandle` without
//! queuing behind the blocked session actor.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use diting::diting_js::runtime::{
    EvalOutcome, ExceptionInfo, InspectorInterruptHandle, RemoteObjectInfo, TerminationHandle,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::super::commands::{InspectorHandle, SessionCommand};
use super::super::state::SessionError;

static PAUSE_EVAL_CALL_ID: AtomicI32 = AtomicI32::new(1_000_000_000);
static PAUSE_OID_SEQ: AtomicU64 = AtomicU64::new(1_000_000);
static NEXT_ACTOR_GEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_actor_gen() -> u64 {
    NEXT_ACTOR_GEN.fetch_add(1, Ordering::Relaxed)
}

type PauseEntry = (InspectorHandle, Arc<AtomicBool>, u64);
static PAUSE_HANDLES: LazyLock<RwLock<HashMap<String, PauseEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

type WorkerActiveSession = Arc<Mutex<Option<String>>>;

struct IsolateInterruptEntry {
    actor_gen: u64,
    realm_id: i64,
    isolate_handle: TerminationHandle,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
    inspector: Option<InspectorInterruptHandle>,
    worker_active_session: Option<WorkerActiveSession>,
}

static ISOLATE_INTERRUPTS: LazyLock<RwLock<HashMap<String, IsolateInterruptEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

static WORKER_ACTIVE_SESSIONS: LazyLock<RwLock<HashMap<String, (u64, WorkerActiveSession)>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

const PAUSED_LAYOUT_METRICS: &str = "(function(){\
    var vv = window.visualViewport || {};\
    var root = document.documentElement || document.body;\
    var iw = window.innerWidth || 0, ih = window.innerHeight || 0;\
    var sx = window.scrollX || 0, sy = window.scrollY || 0;\
    return {\
        iw: iw, ih: ih, sx: sx, sy: sy,\
        vw: vv.width || iw, vh: vv.height || ih,\
        ox: vv.offsetLeft || 0, oy: vv.offsetTop || 0, scale: vv.scale || 1,\
        cw: Math.max(iw, root ? root.scrollWidth || 0 : 0),\
        ch: Math.max(ih, root ? root.scrollHeight || 0 : 0)\
    };\
})()";

tokio::task_local! {
    /// Optional one-shot signal fired by [`super::send_command`] immediately
    /// after a command is enqueued onto the session actor's FIFO channel.
    /// Used by the CDP `SocketDispatcher` so `awaitPromise: true` evaluations
    /// hand off the lane only after their `SessionCommand` is strictly ordered
    /// ahead of any subsequent command.
    pub(crate) static ENQUEUED_SIGNAL: Mutex<Option<oneshot::Sender<()>>>;
}

pub(crate) fn notify_enqueued() {
    let _ = ENQUEUED_SIGNAL.try_with(|cell| {
        if let Ok(mut guard) = cell.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
    });
}

pub(crate) fn register_worker_active_session_gen(
    engine_session: &str,
    actor_gen: u64,
    active_session: WorkerActiveSession,
) {
    if let Ok(mut map) = WORKER_ACTIVE_SESSIONS.write() {
        map.insert(
            engine_session.to_string(),
            (actor_gen, Arc::clone(&active_session)),
        );
    }
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write()
        && let Some(entry) = map.get_mut(engine_session)
        && (entry.actor_gen == actor_gen || entry.actor_gen == 0)
    {
        entry.actor_gen = actor_gen;
        entry.worker_active_session = Some(active_session);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn register_worker_active_session(
    engine_session: &str,
    active_session: WorkerActiveSession,
) {
    register_worker_active_session_gen(engine_session, 0, active_session);
}

pub(crate) fn clear_worker_active_session_if_gen(engine_session: &str, actor_gen: u64) {
    if let Ok(mut map) = WORKER_ACTIVE_SESSIONS.write()
        && map
            .get(engine_session)
            .is_some_and(|(g, _)| *g == actor_gen)
    {
        map.remove(engine_session);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn clear_worker_active_session(engine_session: &str) {
    if let Ok(mut map) = WORKER_ACTIVE_SESSIONS.write() {
        map.remove(engine_session);
    }
}

#[allow(clippy::too_many_arguments)] // Registers isolate handle with debugger/console/abort channel tuple
pub(crate) fn register_isolate_handle_gen(
    engine_session: &str,
    actor_gen: u64,
    realm_id: i64,
    isolate_handle: TerminationHandle,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
    inspector: Option<InspectorInterruptHandle>,
) {
    let worker_active_session = WORKER_ACTIVE_SESSIONS.read().ok().and_then(|map| {
        map.get(engine_session)
            .filter(|(g, _)| actor_gen == 0 || *g == actor_gen || *g == 0)
            .map(|(_, w)| w.clone())
    });
    register_isolate_handle_scoped_gen(
        engine_session,
        actor_gen,
        realm_id,
        isolate_handle,
        active_js,
        cdp_terminated,
        inspector,
        worker_active_session,
    );
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn register_isolate_handle(
    engine_session: &str,
    realm_id: i64,
    isolate_handle: TerminationHandle,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
    inspector: Option<InspectorInterruptHandle>,
) {
    register_isolate_handle_gen(
        engine_session,
        0,
        realm_id,
        isolate_handle,
        active_js,
        cdp_terminated,
        inspector,
    );
}

#[allow(clippy::too_many_arguments)] // Scoped RAII registration forwarding debugger/console/abort channels
pub(crate) fn register_isolate_handle_scoped_gen(
    engine_session: &str,
    actor_gen: u64,
    realm_id: i64,
    isolate_handle: TerminationHandle,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
    inspector: Option<InspectorInterruptHandle>,
    worker_active_session: Option<WorkerActiveSession>,
) {
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write() {
        let existing = map.get(engine_session);
        let preserved_inspector = existing
            .filter(|e| e.realm_id == realm_id && (actor_gen == 0 || e.actor_gen == actor_gen))
            .and_then(|e| e.inspector.clone());
        let preserved_worker = existing
            .filter(|e| actor_gen == 0 || e.actor_gen == actor_gen)
            .and_then(|e| e.worker_active_session.clone());
        map.insert(
            engine_session.to_string(),
            IsolateInterruptEntry {
                actor_gen,
                realm_id,
                isolate_handle,
                active_js,
                cdp_terminated,
                inspector: inspector.or(preserved_inspector),
                worker_active_session: worker_active_session.or(preserved_worker),
            },
        );
    }
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)] // Convenience wrapper forwarding channel tuple to scoped registration
pub(crate) fn register_isolate_handle_scoped(
    engine_session: &str,
    realm_id: i64,
    isolate_handle: TerminationHandle,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
    inspector: Option<InspectorInterruptHandle>,
    worker_active_session: Option<WorkerActiveSession>,
) {
    register_isolate_handle_scoped_gen(
        engine_session,
        0,
        realm_id,
        isolate_handle,
        active_js,
        cdp_terminated,
        inspector,
        worker_active_session,
    );
}

pub(crate) fn attach_inspector_interrupt_handle_gen(
    engine_session: &str,
    actor_gen: u64,
    inspector: InspectorInterruptHandle,
) {
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write()
        && let Some(entry) = map.get_mut(engine_session)
        && (entry.actor_gen == actor_gen || entry.actor_gen == 0)
    {
        entry.inspector = Some(inspector);
    }
}

pub(crate) fn clear_isolate_handle_if_gen(engine_session: &str, actor_gen: u64) {
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write()
        && map
            .get(engine_session)
            .is_some_and(|e| e.actor_gen == actor_gen)
    {
        map.remove(engine_session);
    }
}

pub(crate) fn clear_isolate_handle(engine_session: &str) {
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write() {
        map.remove(engine_session);
    }
}

pub(crate) fn clear_session_worker_handles_if_gen(engine_session: &str, actor_gen: u64) {
    let prefix = format!("{engine_session}#worker:");
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write() {
        map.retain(|k, v| !(k.starts_with(&prefix) && v.actor_gen == actor_gen));
    }
}

pub(crate) fn clear_session_worker_handles(engine_session: &str) {
    let prefix = format!("{engine_session}#worker:");
    if let Ok(mut map) = ISOLATE_INTERRUPTS.write() {
        map.retain(|k, _| !k.starts_with(&prefix));
    }
}

fn is_active_on_worker(
    engine_session: &str,
    worker_active_session: Option<&WorkerActiveSession>,
) -> bool {
    match worker_active_session {
        Some(active) => {
            active.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(engine_session)
        }
        None => true,
    }
}

pub(crate) fn is_active_js(engine_session: &str) -> bool {
    let entry = ISOLATE_INTERRUPTS.read().ok().and_then(|map| {
        map.get(engine_session).map(|e| {
            (
                e.active_js.load(Ordering::SeqCst),
                e.worker_active_session.clone(),
            )
        })
    });
    let Some((active, worker_active)) = entry else {
        return false;
    };
    active && is_active_on_worker(engine_session, worker_active.as_ref())
}

pub(crate) fn terminate_execution(engine_session: &str) -> bool {
    terminate_execution_inner(engine_session, false)
}

/// Force-interrupt V8 execution during permanent session teardown (`DELETE /session`).
///
/// Unlike CDP `Runtime.terminateExecution` (which leaves the session alive and
/// therefore requires `active_js == true` to avoid leaving a pending termination
/// on an idle realm), teardown still acquires the worker's `active_session_id`
/// mutex so it NEVER touches a sibling session on a shared isolate or an
/// awaiting/idle worker, while ensuring inline `<script>` tags running inside
/// `with_scope` during initial `start_url` or cross-document navigations are
/// interrupted immediately (P1-9). `ActiveSessionGuard::drop` clears any stray
/// shared-isolate termination before yielding to a sibling.
pub(crate) fn terminate_execution_for_close(engine_session: &str) -> bool {
    terminate_execution_inner(engine_session, true)
}

fn terminate_execution_inner(engine_session: &str, force_if_on_turn: bool) -> bool {
    let is_paused = PAUSE_HANDLES
        .read()
        .ok()
        .and_then(|map| {
            map.get(engine_session)
                .map(|((_, p), _, _)| p.load(Ordering::SeqCst))
        })
        .unwrap_or(false);
    let entry = ISOLATE_INTERRUPTS.read().ok().and_then(|map| {
        map.get(engine_session).map(|e| {
            (
                e.isolate_handle.clone(),
                e.active_js.clone(),
                e.cdp_terminated.clone(),
                e.inspector.clone(),
                e.worker_active_session.clone(),
            )
        })
    });
    let worker_active_session = entry
        .as_ref()
        .and_then(|(_, _, _, _, w)| w.clone())
        .or_else(|| {
            WORKER_ACTIVE_SESSIONS
                .read()
                .ok()
                .and_then(|m| m.get(engine_session).map(|(_, w)| w.clone()))
        });
    // Hold the worker's `active_session_id` mutex across the active-turn check
    // AND `handle.terminate_execution()` so `ActiveSessionGuard::drop` cannot
    // race past us and yield the shared Isolate to a sibling before the
    // termination lands. Once `ActiveSessionGuard::drop` acquires this mutex
    // afterwards, it cancels any stray isolate-wide termination before the next
    // sibling turn begins.
    let _worker_turn_guard = if let Some(slot) = worker_active_session.as_ref() {
        let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_deref() != Some(engine_session) {
            return false;
        }
        Some(guard)
    } else {
        None
    };
    let terminated = if let Some((handle, active_js, flag, inspector, _)) = entry {
        let on_worker_turn = _worker_turn_guard.is_some();
        if !active_js.load(Ordering::Acquire) && !is_paused && !(force_if_on_turn && on_worker_turn)
        {
            false
        } else if let Some(insp) = inspector {
            if insp.terminate_execution() {
                true
            } else if force_if_on_turn && on_worker_turn {
                flag.store(true, Ordering::SeqCst);
                handle.terminate_execution();
                true
            } else {
                false
            }
        } else {
            flag.store(true, Ordering::SeqCst);
            handle.terminate_execution();
            true
        }
    } else {
        false
    };
    drop(_worker_turn_guard);
    if let Ok(map) = PAUSE_HANDLES.read()
        && let Some(((tx, paused), _, _)) = map.get(engine_session)
        && paused.load(Ordering::SeqCst)
    {
        let call_id = PAUSE_EVAL_CALL_ID.fetch_add(1, Ordering::Relaxed);
        let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
        let _ = tx.send(diting::diting_js::InspectorCommand {
            call_id,
            message: "\x00S:__all__\n__RESUME_ALL__".to_string(),
            reply: reply_tx,
        });
    }
    terminated
}

pub(crate) fn dispatch_inspector_interrupt(
    engine_session: &str,
    cmd: diting::diting_js::InspectorCommand,
) -> Result<(), String> {
    let inspector = ISOLATE_INTERRUPTS
        .read()
        .ok()
        .and_then(|map| map.get(engine_session).and_then(|e| e.inspector.clone()))
        .ok_or_else(|| "V8 Inspector interrupt handle not attached".to_string())?;
    inspector.dispatch_interrupt(cmd)
}

pub(crate) fn take_queued_interrupt(
    engine_session: &str,
    call_id: i32,
) -> Option<diting::diting_js::InspectorCommand> {
    let inspector = ISOLATE_INTERRUPTS
        .read()
        .ok()
        .and_then(|map| map.get(engine_session).and_then(|e| e.inspector.clone()))?;
    inspector.take_queued_interrupt(call_id)
}

pub(crate) fn register_pause_handle(engine_session: &str, handle: InspectorHandle) {
    let cur_gen = WORKER_ACTIVE_SESSIONS
        .read()
        .ok()
        .and_then(|m| m.get(engine_session).map(|(g, _)| *g))
        .unwrap_or(0);
    if let Ok(mut map) = PAUSE_HANDLES.write() {
        map.insert(
            engine_session.to_string(),
            (handle, Arc::new(AtomicBool::new(false)), cur_gen),
        );
    }
}

pub(crate) fn set_normal_paused(engine_session: &str, active: bool) {
    if let Ok(map) = PAUSE_HANDLES.read()
        && let Some((_, normal, _)) = map.get(engine_session)
    {
        normal.store(active, Ordering::SeqCst);
    }
}

pub(crate) fn is_normal_paused(engine_session: &str) -> bool {
    active_pause_tx(engine_session).is_some()
}

pub(crate) fn clear_pause_handle_if_gen(engine_session: &str, actor_gen: u64) {
    clear_pause_handle_inner(engine_session, Some(actor_gen));
}

pub(crate) fn clear_pause_handle(engine_session: &str) {
    clear_pause_handle_inner(engine_session, None);
}

fn clear_pause_handle_inner(engine_session: &str, only_gen: Option<u64>) {
    let worker_active = ISOLATE_INTERRUPTS
        .write()
        .ok()
        .and_then(|mut map| {
            map.get_mut(engine_session).and_then(|entry| {
                if only_gen.is_some_and(|g| entry.actor_gen != g) {
                    return None;
                }
                entry.inspector = None;
                Some(entry.worker_active_session.clone())
            })
        })
        .flatten()
        .or_else(|| {
            WORKER_ACTIVE_SESSIONS.read().ok().and_then(|m| {
                m.get(engine_session)
                    .filter(|(g, _)| only_gen.is_none_or(|want| *g == want))
                    .map(|(_, w)| w.clone())
            })
        });
    let removed = PAUSE_HANDLES.write().ok().and_then(|mut map| {
        if only_gen.is_some_and(|want| map.get(engine_session).is_none_or(|(_, _, g)| *g != want)) {
            return None;
        }
        map.remove(engine_session)
    });
    if let Some(((tx, paused), normal, _)) = removed {
        normal.store(false, Ordering::SeqCst);
        if paused.load(Ordering::SeqCst)
            && is_active_on_worker(engine_session, worker_active.as_ref())
        {
            let call_id = PAUSE_EVAL_CALL_ID.fetch_add(1, Ordering::Relaxed);
            let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
            let _ = tx.send(diting::diting_js::InspectorCommand {
                call_id,
                message: "\x00S:__all__\n__RESUME_ALL__".to_string(),
                reply: reply_tx,
            });
        }
    }
}

fn active_pause_tx(
    engine_session: &str,
) -> Option<(
    std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
    i64,
)> {
    let guard = PAUSE_HANDLES.read().ok()?;
    let ((tx, paused), normal, _) = guard.get(engine_session)?;
    if paused.load(Ordering::SeqCst) && normal.load(Ordering::SeqCst) {
        let realm_id = ISOLATE_INTERRUPTS
            .read()
            .ok()
            .and_then(|m| m.get(engine_session).map(|e| e.realm_id))
            .unwrap_or(1);
        Some((tx.clone(), realm_id))
    } else {
        None
    }
}

const MAX_PAUSED_EVAL_INFLIGHT: usize = 32;
static PAUSED_EVAL_INFLIGHT: AtomicUsize = AtomicUsize::new(0);

struct PausedEvalPermit;

impl PausedEvalPermit {
    fn try_acquire() -> Option<Self> {
        let mut cur = PAUSED_EVAL_INFLIGHT.load(Ordering::Acquire);
        loop {
            if cur >= MAX_PAUSED_EVAL_INFLIGHT {
                return None;
            }
            match PAUSED_EVAL_INFLIGHT.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for PausedEvalPermit {
    fn drop(&mut self) {
        PAUSED_EVAL_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
}

fn dispatch_pause_eval_blocking(
    tx: &std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
    script: &str,
) -> Result<Value, String> {
    let call_id = PAUSE_EVAL_CALL_ID.fetch_add(1, Ordering::Relaxed);
    let wire = json!({
        "id": call_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": script,
            "returnByValue": true,
            "silent": true,
            "timeout": 10000,
        }
    })
    .to_string();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    tx.send(diting::diting_js::InspectorCommand {
        call_id,
        message: wire,
        reply: reply_tx,
    })
    .map_err(|_| "V8 Inspector pause channel closed".to_string())?;
    let raw = reply_rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "V8 Inspector paused eval timeout".to_string())?;
    serde_json::from_str::<Value>(&raw).map_err(|e| format!("Invalid V8 Inspector JSON: {e}"))
}

fn outcome_from_inspector_eval(parsed: &Value) -> Result<EvalOutcome, String> {
    if let Some(err) = parsed.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("V8 Inspector error");
        return Err(msg.to_string());
    }
    let result = parsed.get("result").cloned().unwrap_or_else(|| json!({}));
    let remote = result.get("result").cloned().unwrap_or_else(|| json!({}));
    let js_type = remote
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_string();
    let subtype = remote
        .get("subtype")
        .and_then(Value::as_str)
        .map(str::to_string);
    let class_name = remote
        .get("className")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = remote
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let unserializable_value = remote
        .get("unserializableValue")
        .and_then(Value::as_str)
        .map(str::to_string);
    let value = if js_type == "undefined" {
        None
    } else if remote.get("value").is_some() {
        remote.get("value").cloned()
    } else if subtype.as_deref() == Some("null") {
        Some(Value::Null)
    } else {
        None
    };
    let exception = result.get("exceptionDetails").map(|ex| {
        let desc = ex
            .pointer("/exception/description")
            .and_then(Value::as_str)
            .or_else(|| ex.get("text").and_then(Value::as_str))
            .unwrap_or("Uncaught")
            .to_string();
        ExceptionInfo {
            in_promise: false,
            description: desc,
            frames: Vec::new(),
            is_error: true,
        }
    });
    Ok(EvalOutcome {
        info: RemoteObjectInfo {
            js_type,
            subtype,
            class_name,
            description,
            object_id: None,
            value,
            unserializable_value,
        },
        exception,
    })
}

fn outcome_from_packed_remote(packed: &Value) -> Result<EvalOutcome, String> {
    if packed.get("missing").and_then(Value::as_bool) == Some(true) {
        return Err("Could not find object with given id".to_string());
    }
    if packed.get("threw").and_then(Value::as_bool) == Some(true) {
        let desc = packed
            .get("desc")
            .and_then(Value::as_str)
            .unwrap_or("Uncaught")
            .to_string();
        return Ok(EvalOutcome {
            info: RemoteObjectInfo {
                js_type: "object".to_string(),
                subtype: Some("error".to_string()),
                class_name: "Error".to_string(),
                description: desc.clone(),
                object_id: None,
                value: None,
                unserializable_value: None,
            },
            exception: Some(ExceptionInfo {
                in_promise: false,
                description: desc,
                frames: Vec::new(),
                is_error: true,
            }),
        });
    }
    let js_type = packed
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("undefined")
        .to_string();
    let subtype = packed
        .get("subtype")
        .and_then(Value::as_str)
        .map(str::to_string);
    let class_name = packed
        .get("className")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = packed
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let object_id = packed
        .get("objectId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let unserializable_value = packed
        .get("unserializableValue")
        .and_then(Value::as_str)
        .map(str::to_string);
    let value = if js_type == "undefined" || object_id.is_some() || unserializable_value.is_some() {
        None
    } else if packed.get("value").is_some() {
        packed.get("value").cloned()
    } else if subtype.as_deref() == Some("null") {
        Some(Value::Null)
    } else {
        None
    };
    Ok(EvalOutcome {
        info: RemoteObjectInfo {
            js_type,
            subtype,
            class_name,
            description,
            object_id,
            value,
            unserializable_value,
        },
        exception: None,
    })
}

const PACK_REMOTE_HELPER: &str = "function __pack(v, oid) {\
    if (v === undefined) return { type: 'undefined' };\
    if (v === null) return { type: 'object', subtype: 'null', value: null };\
    var t = typeof v;\
    if (t === 'boolean' || t === 'string') return { type: t, value: v, description: String(v) };\
    if (t === 'number') {\
        if (!isFinite(v) || Object.is(v, -0)) {\
            var u = Object.is(v, -0) ? '-0' : String(v);\
            return { type: 'number', unserializableValue: u, description: u };\
        }\
        return { type: 'number', value: v, description: String(v) };\
    }\
    if (t === 'bigint') return { type: 'bigint', unserializableValue: v.toString() + 'n', description: v.toString() + 'n' };\
    var store = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.objectsTable === 'function') ? globalThis.__diting_cdp.objectsTable() : Object.create(null);\
    var keys = Object.keys(store);\
    if (keys.length >= 4096) { delete store[keys[0]]; }\
    store[oid] = v;\
    var sub = undefined;\
    var cls = '';\
    var desc = t === 'function' ? Function.prototype.toString.call(v) : (t === 'symbol' ? String(v) : 'Object');\
    if (t === 'object') {\
        if (Array.isArray(v)) { sub = 'array'; cls = 'Array'; desc = 'Array(' + v.length + ')'; }\
        else if (v instanceof Date) { sub = 'date'; cls = 'Date'; desc = String(v); }\
        else if (v instanceof RegExp) { sub = 'regexp'; cls = 'RegExp'; desc = String(v); }\
        else if (v instanceof Map) { sub = 'map'; cls = 'Map'; desc = 'Map(' + v.size + ')'; }\
        else if (v instanceof Set) { sub = 'set'; cls = 'Set'; desc = 'Set(' + v.size + ')'; }\
        else if (typeof WeakMap !== 'undefined' && v instanceof WeakMap) { sub = 'weakmap'; cls = 'WeakMap'; desc = 'WeakMap'; }\
        else if (typeof WeakSet !== 'undefined' && v instanceof WeakSet) { sub = 'weakset'; cls = 'WeakSet'; desc = 'WeakSet'; }\
        else if (v instanceof ArrayBuffer) { sub = 'arraybuffer'; cls = 'ArrayBuffer'; desc = 'ArrayBuffer(' + v.byteLength + ')'; }\
        else if (typeof DataView !== 'undefined' && v instanceof DataView) { sub = 'dataview'; cls = 'DataView'; desc = 'DataView(' + v.byteLength + ')'; }\
        else if (ArrayBuffer.isView(v)) { sub = 'typedarray'; cls = (v.constructor && v.constructor.name) || 'TypedArray'; desc = cls + '(' + v.length + ')'; }\
        else if (v instanceof Error) { sub = 'error'; cls = v.name || 'Error'; desc = v.stack || String(v); }\
        else if (v instanceof Promise) { sub = 'promise'; cls = 'Promise'; desc = 'Promise'; }\
        else if (typeof v.nodeType === 'number') { sub = 'node'; cls = (v.constructor && v.constructor.name) || 'Node'; desc = v.nodeType === 9 ? '#document' : (v.nodeName ? String(v.nodeName).toLowerCase() : cls); }\
        else { cls = (v.constructor && v.constructor.name) || 'Object'; desc = cls; }\
    } else if (t === 'function') { cls = 'Function'; }\
    return { type: t, subtype: sub, className: cls, description: desc, objectId: oid };\
}";

fn mint_paused_oid(realm_id: i64) -> String {
    let seq = PAUSE_OID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{{\"injectedScriptId\":{realm_id},\"id\":{seq}}}")
}

/// If `session_id` is currently parked inside V8's pause message loop and
/// `cmd` is a synchronous `Eval`, `EvalRemote`, `CallOn`, or `PageMetrics`
/// (`await_promise == false`), execute it directly through the pause channel
/// and return `None`. Otherwise return `Some(cmd)` so the caller sends it down
/// the normal channel.
pub(crate) fn try_handle_paused(session_id: &str, cmd: SessionCommand) -> Option<SessionCommand> {
    let Some((tx, realm_id)) = active_pause_tx(session_id) else {
        return Some(cmd);
    };
    match cmd {
        SessionCommand::Eval { script, reply, .. }
        | SessionCommand::EvalPrivileged { script, reply, .. } => {
            let Some(_permit) = PausedEvalPermit::try_acquire() else {
                let _ = reply.send(Err(SessionError::Eval(
                    "too many concurrent paused evaluations".to_string(),
                )));
                return None;
            };
            tokio::task::spawn_blocking(move || {
                let _permit = _permit;
                let res = dispatch_pause_eval_blocking(&tx, &script).and_then(|parsed| {
                    let outcome = outcome_from_inspector_eval(&parsed)?;
                    if let Some(ex) = outcome.exception {
                        return Err(ex.description);
                    }
                    Ok(outcome.info.value.unwrap_or(Value::Null))
                });
                let _ = reply.send(res.map_err(SessionError::Eval));
            });
            None
        }
        SessionCommand::PageMetrics { reply } => {
            let Some(_permit) = PausedEvalPermit::try_acquire() else {
                let _ = reply.send(Err("too many concurrent paused evaluations".to_string()));
                return None;
            };
            tokio::task::spawn_blocking(move || {
                let _permit = _permit;
                let res =
                    dispatch_pause_eval_blocking(&tx, PAUSED_LAYOUT_METRICS).and_then(|parsed| {
                        let outcome = outcome_from_inspector_eval(&parsed)?;
                        if let Some(ex) = outcome.exception {
                            return Err(ex.description);
                        }
                        Ok(outcome.info.value.unwrap_or(Value::Null))
                    });
                let _ = reply.send(res);
            });
            None
        }
        SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: true,
            reply,
            ..
        }
        | SessionCommand::EvalRemotePrivileged {
            script,
            await_promise: false,
            return_by_value: true,
            reply,
            ..
        } => {
            let Some(_permit) = PausedEvalPermit::try_acquire() else {
                let _ = reply.send(Err("too many concurrent paused evaluations".to_string()));
                return None;
            };
            tokio::task::spawn_blocking(move || {
                let _permit = _permit;
                let res = dispatch_pause_eval_blocking(&tx, &script)
                    .and_then(|parsed| outcome_from_inspector_eval(&parsed))
                    .map(|outcome| (outcome, None, Vec::new(), false));
                let _ = reply.send(res);
            });
            None
        }
        SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: false,
            reply,
            ..
        }
        | SessionCommand::EvalRemotePrivileged {
            script,
            await_promise: false,
            return_by_value: false,
            reply,
            ..
        } => {
            let Some(_permit) = PausedEvalPermit::try_acquire() else {
                let _ = reply.send(Err("too many concurrent paused evaluations".to_string()));
                return None;
            };
            let oid = mint_paused_oid(realm_id);
            let script_lit = serde_json::to_string(&script).unwrap_or_else(|_| "\"\"".to_string());
            let oid_lit = serde_json::to_string(&oid).unwrap_or_else(|_| "\"\"".to_string());
            let wrapped = format!(
                "(function(){{\
                    {PACK_REMOTE_HELPER}\
                    try {{\
                        var __v = (0, eval)({script_lit});\
                        return __pack(__v, {oid_lit});\
                    }} catch (__e) {{\
                        return {{ threw: true, desc: (__e && __e.stack) ? String(__e.stack) : String(__e) }};\
                    }}\
                }})()"
            );
            tokio::task::spawn_blocking(move || {
                let _permit = _permit;
                let res = dispatch_pause_eval_blocking(&tx, &wrapped)
                    .and_then(|parsed| {
                        let outer = outcome_from_inspector_eval(&parsed)?;
                        if let Some(ex) = outer.exception {
                            return Err(ex.description);
                        }
                        let packed = outer.info.value.unwrap_or(Value::Null);
                        outcome_from_packed_remote(&packed)
                    })
                    .map(|outcome| (outcome, None, Vec::new(), false));
                let _ = reply.send(res);
            });
            None
        }
        SessionCommand::CallOn { args, reply }
        | SessionCommand::CallOnPrivileged { args, reply }
            if !args.await_promise =>
        {
            if args.arguments.len() > 1024 {
                let _ = reply.send(Err(
                    "too many arguments in paused callFunctionOn".to_string()
                ));
                return None;
            }
            let Some(_permit) = PausedEvalPermit::try_acquire() else {
                let _ = reply.send(Err("too many concurrent paused evaluations".to_string()));
                return None;
            };
            let want_value = args.by_value || args.return_by_value;
            let mut arg_setup = String::new();
            for (idx, a) in args.arguments.iter().enumerate() {
                if let Some(arg_oid) = a.get("objectId").and_then(Value::as_str) {
                    let lit = serde_json::to_string(arg_oid.trim_start())
                        .unwrap_or_else(|_| "\"\"".to_string());
                    arg_setup.push_str(&format!(
                        "if (!({lit} in __store)) return {{ missing: true }};\
                         __args[{idx}] = __store[{lit}];"
                    ));
                } else if let Some(val) = a.get("value") {
                    let lit =
                        serde_json::to_string(val).unwrap_or_else(|_| "undefined".to_string());
                    arg_setup.push_str(&format!("__args[{idx}] = {lit};"));
                } else {
                    arg_setup.push_str(&format!("__args[{idx}] = undefined;"));
                }
            }
            let receiver_setup = if let Some(ref oid) = args.object_id {
                let lit =
                    serde_json::to_string(oid.trim_start()).unwrap_or_else(|_| "\"\"".to_string());
                format!(
                    "if (!({lit} in __store)) return {{ missing: true }};\
                     var __this = __store[{lit}];"
                )
            } else {
                "var __this = globalThis;".to_string()
            };
            let decl_lit = serde_json::to_string(&format!("({}\n)", args.declaration))
                .unwrap_or_else(|_| "\"(undefined)\"".to_string());
            let new_oid = mint_paused_oid(realm_id);
            let new_oid_lit =
                serde_json::to_string(&new_oid).unwrap_or_else(|_| "\"\"".to_string());
            let ret_expr = if want_value {
                "return { ok: true, byValue: true, type: (__v === undefined ? 'undefined' : (__v === null ? 'object' : typeof __v)), subtype: (__v === null ? 'null' : undefined), value: __v };"
                    .to_string()
            } else {
                format!("return __pack(__v, {new_oid_lit});")
            };
            let script = format!(
                "(function(){{\
                    {PACK_REMOTE_HELPER}\
                    var __store = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.objectsTable === 'function') ? globalThis.__diting_cdp.objectsTable() : {{}};\
                    {receiver_setup}\
                    var __args = [];\
                    {arg_setup}\
                    try {{\
                        var __fn = (0, eval)({decl_lit});\
                        if (typeof __fn !== 'function') return {{ threw: true, desc: 'Given expression does not evaluate to a function' }};\
                        var __v = __fn.apply(__this, __args);\
                        {ret_expr}\
                    }} catch (__e) {{\
                        return {{ threw: true, desc: (__e && __e.stack) ? String(__e.stack) : String(__e) }};\
                    }}\
                }})()"
            );
            tokio::task::spawn_blocking(move || {
                let _permit = _permit;
                let res = dispatch_pause_eval_blocking(&tx, &script)
                    .and_then(|parsed| {
                        let outer = outcome_from_inspector_eval(&parsed)?;
                        if let Some(ex) = outer.exception {
                            return Err(ex.description);
                        }
                        let packed = outer.info.value.unwrap_or(Value::Null);
                        outcome_from_packed_remote(&packed)
                    })
                    .map(|outcome| (outcome, None, Vec::new(), false));
                let _ = reply.send(res);
            });
            None
        }
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminate_execution_targets_only_active_session_on_shared_worker() {
        let handle = std::thread::Builder::new()
            .name("test-pause-eval-iso".to_string())
            .stack_size(crate::server::v8_stack_size())
            .spawn(|| {
                let mut js = diting::diting_js::runtime::JsRuntime::new();
                let (iso_handle, active_js, cdp_terminated) = js.isolate_interrupt_state();
                let worker_active: WorkerActiveSession =
                    Arc::new(Mutex::new(Some("test_pause_eval_s_b".to_string())));

                // Simulate sibling `s_b` executing JS on the shared isolate.
                active_js.store(true, Ordering::SeqCst);
                register_isolate_handle_scoped(
                    "test_pause_eval_s_a",
                    1,
                    iso_handle.clone(),
                    active_js.clone(),
                    cdp_terminated.clone(),
                    None,
                    Some(worker_active.clone()),
                );

                // `s_a` is not the active worker session: must not report active JS,
                // must not interrupt the shared isolate, and must not poison shared
                // `cdp_terminated`.
                assert!(!is_active_js("test_pause_eval_s_a"));
                assert!(!terminate_execution("test_pause_eval_s_a"));
                assert!(!cdp_terminated.load(Ordering::SeqCst));

                // Also verify legacy 6-arg `register_isolate_handle` inherits the
                // worker active-session binding from `register_worker_active_session`.
                register_worker_active_session("test_pause_eval_inherit", worker_active.clone());
                register_isolate_handle(
                    "test_pause_eval_inherit",
                    1,
                    iso_handle.clone(),
                    active_js.clone(),
                    cdp_terminated.clone(),
                    None,
                );
                assert!(!terminate_execution("test_pause_eval_inherit"));
                assert!(!cdp_terminated.load(Ordering::SeqCst));

                // Isolate remains completely healthy for the active sibling.
                active_js.store(false, Ordering::SeqCst);
                assert_eq!(js.evaluate("1 + 2").unwrap().as_f64(), Some(3.0));

                // Once `s_a` owns the active turn and is executing JS, termination
                // must set `cdp_terminated` and fire the isolate interrupt.
                *worker_active.lock().unwrap() = Some("test_pause_eval_s_a".to_string());
                active_js.store(true, Ordering::SeqCst);
                assert!(is_active_js("test_pause_eval_s_a"));
                assert!(terminate_execution("test_pause_eval_s_a"));
                assert!(cdp_terminated.load(Ordering::SeqCst));

                // Clean up pending termination and registry entries.
                iso_handle.cancel_terminate_execution();
                cdp_terminated.store(false, Ordering::SeqCst);
                active_js.store(false, Ordering::SeqCst);
                clear_isolate_handle("test_pause_eval_s_a");
                clear_worker_active_session("test_pause_eval_s_a");
                clear_isolate_handle("test_pause_eval_inherit");
                clear_worker_active_session("test_pause_eval_inherit");
            })
            .expect("spawn test thread");
        handle.join().expect("test thread panicked");
    }

    #[test]
    fn wave_r_p1_8_stale_actor_gen_drop_does_not_clear_newer_actor_handles() {
        let handle = std::thread::Builder::new()
            .name("test-pause-eval-gen".to_string())
            .stack_size(crate::server::v8_stack_size())
            .spawn(|| {
                let mut js = diting::diting_js::runtime::JsRuntime::new();
                let (iso_handle, active_js, cdp_terminated) = js.isolate_interrupt_state();
                let sid = "test_wave_r_gen_sid";
                let g1 = next_actor_gen();
                let g2 = next_actor_gen();
                assert!(g2 > g1);

                register_isolate_handle_gen(
                    sid,
                    g1,
                    1,
                    iso_handle.clone(),
                    active_js.clone(),
                    cdp_terminated.clone(),
                    None,
                );
                register_isolate_handle_gen(
                    sid,
                    g2,
                    2,
                    iso_handle,
                    active_js.clone(),
                    cdp_terminated,
                    None,
                );

                // Stale actor `g1` exiting later must NOT remove `g2`'s registration!
                clear_isolate_handle_if_gen(sid, g1);
                active_js.store(true, Ordering::SeqCst);
                assert!(
                    is_active_js(sid),
                    "stale actor_gen drop must not erase newer actor_gen's isolate handle"
                );

                // Matching `g2` cleanup removes it cleanly.
                clear_isolate_handle_if_gen(sid, g2);
                assert!(!is_active_js(sid));
                active_js.store(false, Ordering::SeqCst);
            })
            .expect("spawn test thread");
        handle.join().expect("test thread panicked");
    }
}
