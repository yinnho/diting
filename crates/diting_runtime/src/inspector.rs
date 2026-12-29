//! Native V8 Inspector bridge (`v8::inspector::V8Inspector` + per-CDP-session
//! `V8InspectorSession` multiplexing).
//!
//! Enables genuine `Debugger.*`, `Profiler.*`, and `Runtime.setAsyncCallStackDepth`
//! protocol dispatch against the live V8 isolate, with strict per-CDP-session
//! `V8InspectorSession` isolation, native `schedulePauseOnNextStatement` hooks
//! for `DOMDebugger` breakpoints, and synchronous pause/resume message pumping
//! inside `V8InspectorClientImpl::run_message_loop_on_pause`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use v8::inspector::{
    Channel, ChannelImpl, StringBuffer, StringView, V8Inspector, V8InspectorClient,
    V8InspectorClientImpl, V8InspectorClientTrustLevel, V8InspectorSession,
};
use v8::{FunctionCallbackArguments, Local, PropertyAttribute, ReturnValue};

/// A CDP protocol message destined for a V8 Inspector session while paused
/// (or dispatched on the isolate thread).
///
/// `message` may optionally begin with `"\x00S:<session_key>\n<payload>"` to
/// target a specific CDP session's `V8InspectorSession` (or `"__DISCONNECT__"` /
/// `"__RESUME_ALL__"` control payloads); unprefixed messages target `"default"`.
pub struct InspectorCommand {
    pub call_id: i32,
    pub message: String,
    pub reply: mpsc::Sender<String>,
}

/// Callback invoked for every asynchronous V8 Inspector notification
/// (`Debugger.paused`, `Debugger.resumed`, `Debugger.scriptParsed`,
/// `Profiler.consoleProfileStarted`, etc.). Notifications from a named CDP
/// session are prefixed with `"\x00S:<session_key>\n"`.
pub type NotificationSink = Arc<dyn Fn(String) + Send + Sync>;

struct SessionBox(Box<V8InspectorSession>);

// SAFETY: `SessionBox` is only ever constructed, accessed, and dropped on the
// isolate's own thread (inside `InspectorBridge::create`, `dispatch`,
// `run_message_loop_on_pause`, V8 interrupt/JS callbacks, and `InspectorBridge::drop`).
unsafe impl Send for SessionBox {}

/// Thread-safe handle allowing IO-lane CDP commands (`Debugger.*`, `Profiler.*`,
/// `Runtime.terminateExecution`) to interrupt active JavaScript via
/// `v8::IsolateHandle::request_interrupt()` / `terminate_execution()` without
/// waiting for the session actor's Main command queue.
#[derive(Clone)]
pub struct InspectorInterruptHandle {
    shared: Arc<InspectorShared>,
    context_group_id: i32,
    realm_id: u64,
}

impl InspectorInterruptHandle {
    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
            && self.shared.paused_group.load(Ordering::SeqCst) == self.context_group_id
    }

    pub fn is_active_js(&self) -> bool {
        if self.shared.active_js_depth.load(Ordering::Acquire) == 0
            && !self.shared.active_js.load(Ordering::Acquire)
        {
            return false;
        }
        let cur = *self
            .shared
            .active_realm_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cur == self.realm_id || cur == crate::vm::FOREGROUND_DRAIN_REALM_ID
    }

    /// Queue `cmd` for execution on the isolate thread via V8's interrupt hook
    /// (or directly through the pause channel if V8 is already paused).
    pub fn dispatch_interrupt(&self, cmd: InspectorCommand) -> Result<(), String> {
        if self.shared.inspector_ptr.load(Ordering::SeqCst) == 0 {
            return Err("V8 Inspector session closed".to_string());
        }
        if self.is_paused() {
            return self
                .shared
                .pause_tx
                .send(cmd)
                .map_err(|_| "V8 Inspector pause channel closed".to_string());
        }
        let handle = self
            .shared
            .isolate_handle
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "V8 isolate handle closed".to_string())?;
        {
            let mut q = self
                .shared
                .interrupt_queue
                .lock()
                .map_err(|_| "inspector interrupt queue poisoned".to_string())?;
            q.push_back((self.context_group_id, cmd));
        }
        handle.request_interrupt(inspector_interrupt_cb, std::ptr::null_mut());
        Ok(())
    }

    /// Remove a still-queued interrupt command by `call_id` (used when JS went
    /// idle before the V8 interrupt fired, guaranteeing at-most-once execution).
    pub fn take_queued_interrupt(&self, call_id: i32) -> Option<InspectorCommand> {
        let mut q = self.shared.interrupt_queue.lock().ok()?;
        let pos = q
            .iter()
            .position(|(gid, c)| *gid == self.context_group_id && c.call_id == call_id)?;
        q.remove(pos).map(|(_, cmd)| cmd)
    }

    /// Terminate active JavaScript belonging to THIS context's realm/group
    /// immediately via `IsolateHandle::terminate_execution()`.
    ///
    /// On a shared isolate, holds `active_realm_gate` across the realm check and
    /// `terminate_execution()` so a termination aimed at this session can never
    /// spill into an unrelated sibling realm, and is a no-op when idle.
    pub fn terminate_execution(&self) -> bool {
        let is_my_pause = self.is_paused();
        let active_gate = self
            .shared
            .active_realm_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let is_my_active = (self.shared.active_js_depth.load(Ordering::Acquire) > 0
            || self.shared.active_js.load(Ordering::Acquire))
            && (*active_gate == self.realm_id
                || *active_gate == crate::vm::FOREGROUND_DRAIN_REALM_ID);
        if !is_my_active && !is_my_pause {
            return false;
        }
        self.shared.mark_cdp_terminated(self.context_group_id);
        let handle = self
            .shared
            .isolate_handle
            .lock()
            .ok()
            .and_then(|g| g.clone());
        let ok = if let Some(h) = handle {
            h.terminate_execution();
            true
        } else {
            false
        };
        drop(active_gate);
        if is_my_pause {
            let (tx, _rx) = mpsc::channel();
            let _ = self.shared.pause_tx.send(InspectorCommand {
                call_id: -999_999,
                message: "\x00S:__all__\n__RESUME_ALL__".to_string(),
                reply: tx,
            });
        }
        ok
    }
}

// SAFETY: V8 invokes scheduled interrupt callbacks on the isolate thread while
// the isolate (and its `Arc<InspectorShared>` slot) is alive. Zero `Arc::into_raw`
// allocation means un-fired interrupts never leak on isolate teardown.
unsafe extern "C" fn inspector_interrupt_cb(
    isolate: v8::UnsafeRawIsolatePtr,
    _data: *mut std::ffi::c_void,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let iso = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&isolate) };
        if let Some(shared) = iso.get_slot::<Arc<InspectorShared>>().cloned() {
            shared.drain_interrupt_queue();
        }
    }));
}

/// Shared state between `Vm`, `ChannelImpl`, `V8InspectorClientImpl`, and the
struct SendRawIsolatePtr(v8::UnsafeRawIsolatePtr);
// SAFETY: Stored inside `InspectorShared` only to be dereferenced synchronously
// on the isolate's own thread during `V8InspectorClientImpl` callbacks while
// `InspectorBridge` (and its owning `OwnedIsolate`) is alive; cleared on drop.
unsafe impl Send for SendRawIsolatePtr {}
unsafe impl Sync for SendRawIsolatePtr {}

/// CDP face's pause/interrupt bypass channels.
pub(crate) struct InspectorShared {
    pending_replies: Mutex<HashMap<(i32, i32), mpsc::Sender<String>>>,
    notif_sinks: Mutex<HashMap<i32, NotificationSink>>,
    pause_rx: Mutex<Option<mpsc::Receiver<InspectorCommand>>>,
    pause_tx: mpsc::Sender<InspectorCommand>,
    paused: Arc<AtomicBool>,
    paused_group: Arc<AtomicI32>,
    /// Raw pointer to `V8Inspector` owned by `InspectorBridge`.
    /// ONLY dereferenced synchronously on the isolate's own thread while
    /// `InspectorBridge` is alive.
    inspector_ptr: AtomicUsize,
    /// Raw pointer to the owning `v8::Isolate`, used only inside
    /// `ensure_default_context_in_group` on the isolate's own thread.
    raw_isolate: Mutex<Option<SendRawIsolatePtr>>,
    /// Per-context-group default `v8::Global<v8::Context>` so `Runtime.evaluate`
    /// without an explicit `contextId` resolves to that group's context.
    default_contexts: Mutex<HashMap<i32, v8::Global<v8::Context>>>,
    sessions: Mutex<HashMap<(i32, String), SessionBox>>,
    dispatch_depth: AtomicUsize,
    deferred_disconnects: Mutex<Vec<(i32, String)>>,
    isolate_handle: Mutex<Option<v8::IsolateHandle>>,
    interrupt_queue: Mutex<VecDeque<(i32, InspectorCommand)>>,
    active_js_depth: Arc<AtomicUsize>,
    active_js: Arc<AtomicBool>,
    active_realm_gate: Arc<Mutex<u64>>,
    cdp_terminated_groups: Mutex<HashSet<i32>>,
}

fn split_session_prefix(raw: &str) -> (&str, &str) {
    if let Some(rest) = raw.strip_prefix("\x00S:")
        && let Some((sid, body)) = rest.split_once('\n')
    {
        return (sid, body);
    }
    ("default", raw)
}

/// RAII guard keeping `InspectorShared::dispatch_depth > 0` while any raw
/// `*const V8InspectorSession` pointer is dereferenced on the isolate thread,
/// deferring session removals even across re-entrant callbacks or panics.
struct DispatchDepthGuard<'a>(&'a InspectorShared);

impl<'a> DispatchDepthGuard<'a> {
    #[inline]
    fn enter(shared: &'a InspectorShared) -> Self {
        shared.dispatch_depth.fetch_add(1, Ordering::SeqCst);
        Self(shared)
    }
}

impl Drop for DispatchDepthGuard<'_> {
    fn drop(&mut self) {
        self.0.dispatch_depth.fetch_sub(1, Ordering::SeqCst);
        self.0.flush_deferred_disconnects();
    }
}

impl InspectorShared {
    fn new(
        raw_isolate: v8::UnsafeRawIsolatePtr,
        isolate_handle: v8::IsolateHandle,
        active_js_depth: Arc<AtomicUsize>,
        active_js: Arc<AtomicBool>,
        active_realm_gate: Arc<Mutex<u64>>,
    ) -> Self {
        let (pause_tx, pause_rx) = mpsc::channel();
        Self {
            pending_replies: Mutex::new(HashMap::new()),
            notif_sinks: Mutex::new(HashMap::new()),
            pause_rx: Mutex::new(Some(pause_rx)),
            pause_tx,
            paused: Arc::new(AtomicBool::new(false)),
            paused_group: Arc::new(AtomicI32::new(0)),
            inspector_ptr: AtomicUsize::new(0),
            raw_isolate: Mutex::new(Some(SendRawIsolatePtr(raw_isolate))),
            default_contexts: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            dispatch_depth: AtomicUsize::new(0),
            deferred_disconnects: Mutex::new(Vec::new()),
            isolate_handle: Mutex::new(Some(isolate_handle)),
            interrupt_queue: Mutex::new(VecDeque::new()),
            active_js_depth,
            active_js,
            active_realm_gate,
            cdp_terminated_groups: Mutex::new(HashSet::new()),
        }
    }

    fn mark_cdp_terminated(&self, context_group_id: i32) {
        if let Ok(mut g) = self.cdp_terminated_groups.lock() {
            g.insert(context_group_id);
        }
    }

    fn is_cdp_terminated(&self, context_group_id: i32) -> bool {
        self.cdp_terminated_groups
            .lock()
            .map(|g| g.contains(&context_group_id))
            .unwrap_or(false)
    }

    fn take_cdp_terminated(&self, context_group_id: i32) -> bool {
        self.cdp_terminated_groups
            .lock()
            .map(|mut g| g.remove(&context_group_id))
            .unwrap_or(false)
    }

    fn emit_notification(&self, context_group_id: i32, msg: String) {
        let sink = self
            .notif_sinks
            .lock()
            .ok()
            .and_then(|g| g.get(&context_group_id).cloned());
        if let Some(cb) = sink {
            cb(msg);
        }
    }

    fn ensure_session_ptr(
        self: &Arc<Self>,
        context_group_id: i32,
        session_key: &str,
    ) -> Option<*const V8InspectorSession> {
        let insp_ptr = self.inspector_ptr.load(Ordering::SeqCst);
        if insp_ptr == 0 {
            return None;
        }
        let map_key = (context_group_id, session_key.to_string());
        if let Ok(map) = self.sessions.lock()
            && let Some(sb) = map.get(&map_key)
        {
            return Some((&*sb.0) as *const V8InspectorSession);
        }
        // SAFETY: `insp_ptr` points to the Box-allocated `V8Inspector` owned by
        // `InspectorBridge` on this isolate thread.
        let inspector = unsafe { &mut *(insp_ptr as *mut V8Inspector) };
        let channel = Channel::new(Box::new(BridgeChannel {
            shared: self.clone(),
            context_group_id,
            session_key: session_key.to_string(),
        }));
        let session = Box::new(inspector.connect(
            context_group_id,
            channel,
            StringView::empty(),
            V8InspectorClientTrustLevel::FullyTrusted,
        ));
        // Enable V8 Inspector's Runtime agent on this session so the context is
        // addressable by `Runtime.compileScript` / `runScript` / paused `evaluate`.
        let rt_init = br#"{"id":-1,"method":"Runtime.enable","params":{}}"#;
        session.dispatch_protocol_message(StringView::from(rt_init.as_slice()));
        let ptr = (&*session) as *const V8InspectorSession;
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(map_key, SessionBox(session));
        }
        Some(ptr)
    }

    fn flush_deferred_disconnects(&self) {
        if self.dispatch_depth.load(Ordering::SeqCst) != 0 {
            return;
        }
        let keys: Vec<(i32, String)> = self
            .deferred_disconnects
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default();
        if keys.is_empty() {
            return;
        }
        if let Ok(mut map) = self.sessions.lock() {
            for k in keys {
                map.remove(&k);
            }
        }
    }

    fn resume_sessions_for_group(&self, context_group_id: i32) {
        let _guard = DispatchDepthGuard::enter(self);
        let ptrs: Vec<*const V8InspectorSession> = self
            .sessions
            .lock()
            .map(|map| {
                map.iter()
                    .filter(|((gid, _), _)| *gid == context_group_id)
                    .map(|(_, sb)| (&*sb.0) as *const V8InspectorSession)
                    .collect()
            })
            .unwrap_or_default();
        let disable_msg = br#"{"id":-999998,"method":"Debugger.disable","params":{}}"#;
        let resume_msg = br#"{"id":-999999,"method":"Debugger.resume","params":{}}"#;
        for ptr in ptrs {
            // SAFETY: `ptr` stays valid while `_guard` keeps `dispatch_depth > 0`.
            let sess = unsafe { &*ptr };
            sess.dispatch_protocol_message(StringView::from(resume_msg.as_slice()));
            if self.paused.load(Ordering::SeqCst)
                && self.paused_group.load(Ordering::SeqCst) == context_group_id
            {
                sess.dispatch_protocol_message(StringView::from(disable_msg.as_slice()));
            }
        }
    }

    fn dispatch_cmd_on_isolate_thread(
        self: &Arc<Self>,
        context_group_id: i32,
        cmd: InspectorCommand,
    ) {
        if self.inspector_ptr.load(Ordering::SeqCst) == 0 {
            return;
        }
        let (session_key, body) = split_session_prefix(&cmd.message);
        if body == "__DISCONNECT__" {
            let map_key = (context_group_id, session_key.to_string());
            if self.dispatch_depth.load(Ordering::SeqCst) == 0 {
                if let Ok(mut map) = self.sessions.lock() {
                    map.remove(&map_key);
                }
            } else if let Ok(mut def) = self.deferred_disconnects.lock() {
                def.push(map_key);
            }
            let _ = cmd.reply.send(r#"{"result":{}}"#.to_string());
            return;
        }
        if body == "__RESUME_ALL__"
            || (session_key == "default"
                && cmd.call_id < 0
                && (body.contains("\"Debugger.resume\"") || body.contains("\"Debugger.disable\"")))
        {
            self.resume_sessions_for_group(context_group_id);
            let _ = cmd.reply.send(r#"{"result":{}}"#.to_string());
            return;
        }
        let _guard = DispatchDepthGuard::enter(self);
        let Some(ptr) = self.ensure_session_ptr(context_group_id, session_key) else {
            return;
        };
        if let Ok(mut pending) = self.pending_replies.lock() {
            pending.insert((context_group_id, cmd.call_id), cmd.reply);
        }
        // SAFETY: `ptr` points to a `SessionBox` in `self.sessions`, and
        // `_guard` keeps `dispatch_depth > 0` so any removal is deferred.
        let session = unsafe { &*ptr };
        let view = StringView::from(body.as_bytes());
        session.dispatch_protocol_message(view);
    }

    pub(crate) fn drain_interrupt_queue(self: &Arc<Self>) {
        loop {
            let item = {
                let Ok(mut q) = self.interrupt_queue.lock() else {
                    break;
                };
                q.pop_front()
            };
            let Some((group_id, cmd)) = item else {
                break;
            };
            self.dispatch_cmd_on_isolate_thread(group_id, cmd);
        }
    }

    fn schedule_pause_on_session(
        &self,
        context_group_id: i32,
        session_key: &str,
        reason: &str,
        aux_json: &str,
    ) -> bool {
        if self.inspector_ptr.load(Ordering::SeqCst) == 0 {
            return false;
        }
        let _guard = DispatchDepthGuard::enter(self);
        let ptr_opt = self.sessions.lock().ok().and_then(|map| {
            map.get(&(context_group_id, session_key.to_string()))
                .map(|sb| (&*sb.0) as *const V8InspectorSession)
        });
        let Some(ptr) = ptr_opt else {
            return false;
        };
        // SAFETY: called synchronously on the isolate thread while `_guard`
        // keeps `dispatch_depth > 0` so `session_key` cannot be disconnected.
        let sess = unsafe { &*ptr };
        sess.schedule_pause_on_next_statement(
            StringView::from(reason.as_bytes()),
            StringView::from(aux_json.as_bytes()),
        );
        true
    }

    fn cancel_pause_on_session(&self, context_group_id: i32, session_key: &str) {
        if self.inspector_ptr.load(Ordering::SeqCst) == 0 {
            return;
        }
        let _guard = DispatchDepthGuard::enter(self);
        let ptr_opt = self.sessions.lock().ok().and_then(|map| {
            map.get(&(context_group_id, session_key.to_string()))
                .map(|sb| (&*sb.0) as *const V8InspectorSession)
        });
        if let Some(ptr) = ptr_opt {
            // SAFETY: called synchronously on the isolate thread while `_guard`
            // keeps `dispatch_depth > 0` so `session_key` cannot be disconnected.
            let sess = unsafe { &*ptr };
            sess.cancel_pause_on_next_statement();
        }
    }
}

struct BridgeChannel {
    shared: Arc<InspectorShared>,
    context_group_id: i32,
    session_key: String,
}

impl ChannelImpl for BridgeChannel {
    fn send_response(&self, call_id: i32, message: v8::UniquePtr<StringBuffer>) {
        crate::op_reg::guard_v8_boundary((), || {
            if call_id < 0 {
                return;
            }
            let text = message
                .as_ref()
                .map(|b| b.string().to_string())
                .unwrap_or_default();
            let tx = self
                .shared
                .pending_replies
                .lock()
                .ok()
                .and_then(|mut m| m.remove(&(self.context_group_id, call_id)));
            if let Some(tx) = tx {
                let _ = tx.send(text);
            }
        });
    }

    fn send_notification(&self, message: v8::UniquePtr<StringBuffer>) {
        crate::op_reg::guard_v8_boundary((), || {
            if self.session_key == "__trace__" {
                return;
            }
            let text = message
                .as_ref()
                .map(|b| b.string().to_string())
                .unwrap_or_default();
            if self.session_key == "default" {
                self.shared.emit_notification(self.context_group_id, text);
            } else {
                self.shared.emit_notification(
                    self.context_group_id,
                    format!("\x00S:{}\n{}", self.session_key, text),
                );
            }
        });
    }

    fn flush_protocol_notifications(&self) {}
}

struct BridgeClient {
    shared: Arc<InspectorShared>,
}

impl V8InspectorClientImpl for BridgeClient {
    fn run_message_loop_on_pause(&self, context_group_id: i32) {
        crate::op_reg::guard_v8_boundary((), || {
            self.shared
                .paused_group
                .store(context_group_id, Ordering::SeqCst);
            self.shared.paused.store(true, Ordering::SeqCst);
            let rx_guard = self.shared.pause_rx.lock();
            let Ok(guard) = rx_guard else {
                self.shared.paused.store(false, Ordering::SeqCst);
                self.shared.paused_group.store(0, Ordering::SeqCst);
                return;
            };
            let Some(ref rx) = *guard else {
                self.shared.paused.store(false, Ordering::SeqCst);
                self.shared.paused_group.store(0, Ordering::SeqCst);
                return;
            };
            while self.shared.paused.load(Ordering::SeqCst) {
                self.shared.drain_interrupt_queue();
                if !self.shared.paused.load(Ordering::SeqCst) {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(cmd) => {
                        self.shared
                            .dispatch_cmd_on_isolate_thread(context_group_id, cmd);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        self.shared.paused.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            }
            self.shared.paused_group.store(0, Ordering::SeqCst);
        });
    }

    fn quit_message_loop_on_pause(&self) {
        crate::op_reg::guard_v8_boundary((), || {
            self.shared.paused.store(false, Ordering::SeqCst);
            self.shared.paused_group.store(0, Ordering::SeqCst);
        });
    }

    fn ensure_default_context_in_group(
        &self,
        context_group_id: i32,
    ) -> Option<Local<'_, v8::Context>> {
        crate::op_reg::guard_v8_boundary(None, || {
            let raw_iso = self.shared.raw_isolate.lock().ok()?.as_ref()?.0;
            let global_ctx = self
                .shared
                .default_contexts
                .lock()
                .ok()?
                .get(&context_group_id)?
                .clone();
            // SAFETY: V8 Inspector invokes `ensure_default_context_in_group`
            // synchronously on the isolate's own thread inside a C++ HandleScope
            // while `InspectorBridge` and its `OwnedIsolate` are alive.
            let mut isolate = unsafe { v8::Isolate::from_raw_isolate_ptr(raw_iso) };
            v8::callback_scope!(unsafe scope, &mut isolate);
            let local = Local::new(scope, &global_ctx);
            Some(unsafe { local.extend_lifetime_unchecked() })
        })
    }
}

fn cb_inspector_claim(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue<'_, v8::Value>,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, _args, mut rv| {
        let global = scope.get_current_context().global(scope);
        let claim_pk = v8::String::new(scope, "diting#g:inspectorClaimed")
            .map(|k| v8::Private::for_api(scope, Some(k)));
        let already_claimed = claim_pk
            .and_then(|pk| global.get_private(scope, pk))
            .is_some_and(|v| v.boolean_value(scope));
        if !crate::vm::is_cdp_bridge_privileged() || already_claimed {
            if let Some(msg) = v8::String::new(scope, "Illegal invocation") {
                let err = v8::Exception::type_error(scope, msg);
                scope.throw_exception(err);
            }
            return;
        }
        if let Some(pk) = claim_pk {
            let tr = v8::Boolean::new(scope, true);
            let _ = global.set_private(scope, pk, tr.into());
        }
        let nl = v8::null(scope);
        let bag = v8::Object::with_prototype_and_properties(scope, nl.into(), &[], &[]);
        let entries: [(&str, Option<Local<v8::Function>>); 3] = [
            (
                "schedulePause",
                v8::Function::new(scope, cb_inspector_schedule_pause),
            ),
            (
                "cancelPause",
                v8::Function::new(scope, cb_inspector_cancel_pause),
            ),
            ("emit", v8::Function::new(scope, cb_inspector_emit)),
        ];
        for (name, func) in entries {
            if let (Some(k), Some(f)) = (v8::String::new(scope, name), func) {
                let _ = bag.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                );
            }
        }
        let _ = bag.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
        rv.set(bag.into());
    });
}

fn cb_inspector_schedule_pause(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue<'_, v8::Value>,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
        let Some(shared) = scope.get_slot::<Arc<InspectorShared>>().cloned() else {
            rv.set_bool(false);
            return;
        };
        let group_id = crate::vm::realm_slots_from_scope(scope)
            .map(|r| r.context_group_id)
            .unwrap_or(1);
        let sid = args.get(0).to_rust_string_lossy(scope);
        let reason = args.get(1).to_rust_string_lossy(scope);
        let aux = args.get(2).to_rust_string_lossy(scope);
        rv.set_bool(shared.schedule_pause_on_session(group_id, &sid, &reason, &aux));
    });
}

fn cb_inspector_cancel_pause(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue<'_, v8::Value>,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Some(shared) = scope.get_slot::<Arc<InspectorShared>>().cloned() else {
            return;
        };
        let group_id = crate::vm::realm_slots_from_scope(scope)
            .map(|r| r.context_group_id)
            .unwrap_or(1);
        let sid = args.get(0).to_rust_string_lossy(scope);
        shared.cancel_pause_on_session(group_id, &sid);
    });
}

fn cb_inspector_emit(
    scope: &mut v8::PinScope<'_, '_>,
    args: FunctionCallbackArguments<'_>,
    rv: ReturnValue<'_, v8::Value>,
) {
    crate::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Some(shared) = scope.get_slot::<Arc<InspectorShared>>().cloned() else {
            return;
        };
        let group_id = crate::vm::realm_slots_from_scope(scope)
            .map(|r| r.context_group_id)
            .unwrap_or(1);
        let sid = args.get(0).to_rust_string_lossy(scope);
        if sid.is_empty() || sid.contains(['\n', '\r', '\0']) {
            return;
        }
        let frame = args.get(1).to_rust_string_lossy(scope);
        shared.emit_notification(group_id, format!("\x00S:{sid}\n{frame}"));
    });
}

/// Owned V8 Inspector + per-CDP-session `V8InspectorSession` pool attached to
/// a `SharedIsolate` (supporting 1..N distinct context groups).
///
/// Drop order is load-bearing: `Drop` clears `shared.sessions` BEFORE freeing
/// `inspector`, and `InspectorBridge` MUST drop before `OwnedIsolate`.
/// Storing a raw `Cell<*mut V8Inspector>` (rather than `Box<V8Inspector>`)
/// prevents Rust `noalias` aliasing UB when `dispatch_for_group(&self)` holds
/// `&InspectorBridge` while `ensure_session_ptr` borrows `&mut V8Inspector`.
pub(crate) struct InspectorBridge {
    inspector: std::cell::Cell<*mut V8Inspector>,
    shared: Arc<InspectorShared>,
    registered_groups: HashSet<i32>,
}

impl Drop for InspectorBridge {
    fn drop(&mut self) {
        self.shared.inspector_ptr.store(0, Ordering::SeqCst);
        if let Ok(mut raw) = self.shared.raw_isolate.lock() {
            *raw = None;
        }
        if let Ok(mut ctxs) = self.shared.default_contexts.lock() {
            ctxs.clear();
        }
        if let Ok(mut map) = self.shared.sessions.lock() {
            map.clear();
        }
        if let Ok(mut sinks) = self.shared.notif_sinks.lock() {
            sinks.clear();
        }
        self.shared.paused.store(false, Ordering::SeqCst);
        if let Ok(mut h) = self.shared.isolate_handle.lock() {
            *h = None;
        }
        if let Ok(mut q) = self.shared.interrupt_queue.lock() {
            q.clear();
        }
        let raw = self.inspector.replace(std::ptr::null_mut());
        if !raw.is_null() {
            // SAFETY: `raw` was produced by `Box::into_raw` in `create`, and
            // all `V8InspectorSession`s and `shared.inspector_ptr` were cleared above.
            unsafe {
                drop(Box::from_raw(raw));
            }
        }
    }
}

impl InspectorBridge {
    /// Create a `V8Inspector` for `isolate`. Individual contexts register via
    /// [`Self::register_context`] under their unique `context_group_id`.
    pub(crate) fn create(
        isolate: &mut v8::OwnedIsolate,
        active_js_depth: Arc<AtomicUsize>,
        active_js: Arc<AtomicBool>,
        active_realm_gate: Arc<Mutex<u64>>,
    ) -> Self {
        let raw_isolate = unsafe { isolate.as_raw_isolate_ptr() };
        let isolate_handle = isolate.thread_safe_handle();
        let shared = Arc::new(InspectorShared::new(
            raw_isolate,
            isolate_handle,
            active_js_depth,
            active_js,
            active_realm_gate,
        ));
        isolate.set_slot::<Arc<InspectorShared>>(shared.clone());
        let client = V8InspectorClient::new(Box::new(BridgeClient {
            shared: shared.clone(),
        }));
        let insp_ptr = Box::into_raw(Box::new(V8Inspector::create(isolate, client)));
        shared
            .inspector_ptr
            .store(insp_ptr as usize, Ordering::SeqCst);
        Self {
            inspector: std::cell::Cell::new(insp_ptr),
            shared,
            registered_groups: HashSet::new(),
        }
    }

    /// Idempotently register `context` under `context_group_id` with V8
    /// Inspector and install non-enumerable `DOMDebugger` pause helpers on its
    /// `globalThis`.
    pub(crate) fn register_context(
        &mut self,
        isolate: &mut v8::OwnedIsolate,
        context: &v8::Global<v8::Context>,
        context_group_id: i32,
    ) {
        if !self.registered_groups.insert(context_group_id) {
            return;
        }
        if let Ok(mut ctxs) = self.shared.default_contexts.lock() {
            ctxs.insert(context_group_id, context.clone());
        }
        v8::scope_with_context!(scope, isolate, context);
        let local_ctx = Local::new(scope, context);
        let name = StringView::from(b"default".as_slice());
        let aux = StringView::empty();
        let raw = self.inspector.get();
        if !raw.is_null() {
            // SAFETY: exclusive `&mut self` on isolate thread; no session dispatch in progress.
            unsafe { &mut *raw }.context_created(local_ctx, context_group_id, name, aux);
        }

        let global = local_ctx.global(scope);
        if let (Some(k), Some(f)) = (
            v8::String::new(scope, "__diting_inspector_claim"),
            v8::Function::new(scope, cb_inspector_claim),
        ) {
            let _ = global.define_own_property(
                scope,
                k.into(),
                f.into(),
                PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_DELETE,
            );
        }
    }

    /// Notify V8 Inspector that `local_ctx` (`context_group_id`) is being torn
    /// down, dropping any sessions and notification sink bound to that group.
    pub(crate) fn context_destroyed(
        &mut self,
        local_ctx: Local<v8::Context>,
        context_group_id: i32,
    ) {
        if self.registered_groups.remove(&context_group_id) {
            let raw = self.inspector.get();
            if !raw.is_null() {
                // SAFETY: exclusive `&mut self` on isolate thread; no session dispatch in progress.
                unsafe { &mut *raw }.context_destroyed(local_ctx);
            }
        }
        if let Ok(mut ctxs) = self.shared.default_contexts.lock() {
            ctxs.remove(&context_group_id);
        }
        if let Ok(mut map) = self.shared.sessions.lock() {
            map.retain(|(gid, _), _| *gid != context_group_id);
        }
        if let Ok(mut sinks) = self.shared.notif_sinks.lock() {
            sinks.remove(&context_group_id);
        }
        if let Ok(mut q) = self.shared.interrupt_queue.lock() {
            q.retain(|(gid, _)| *gid != context_group_id);
        }
        if let Ok(mut pending) = self.shared.pending_replies.lock() {
            pending.retain(|(gid, _), _| *gid != context_group_id);
        }
        if let Ok(mut def) = self.shared.deferred_disconnects.lock() {
            def.retain(|(gid, _)| *gid != context_group_id);
        }
        let _ = self.shared.take_cdp_terminated(context_group_id);
    }

    /// Consume any pending CDP termination flag scoped strictly to `context_group_id`.
    pub(crate) fn take_cdp_terminated(&self, context_group_id: i32) -> bool {
        self.shared.take_cdp_terminated(context_group_id)
    }

    /// Synchronously dispatch a CDP protocol JSON message on the isolate thread
    /// for `context_group_id` and return the JSON response from V8 Inspector.
    pub(crate) fn dispatch_for_group(
        &self,
        context_group_id: i32,
        call_id: i32,
        message: &str,
    ) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        self.shared.dispatch_cmd_on_isolate_thread(
            context_group_id,
            InspectorCommand {
                call_id,
                message: message.to_string(),
                reply: tx,
            },
        );
        if let Ok(reply) = rx.try_recv() {
            return Ok(reply);
        }
        if self.shared.is_cdp_terminated(context_group_id) {
            if let Ok(mut pending) = self.shared.pending_replies.lock() {
                pending.remove(&(context_group_id, call_id));
            }
            return Ok(format!(
                r#"{{"id":{call_id},"error":{{"code":-32000,"message":"Execution was terminated"}}}}"#
            ));
        }
        rx.recv_timeout(Duration::from_secs(10)).map_err(|_| {
            if let Ok(mut pending) = self.shared.pending_replies.lock() {
                pending.remove(&(context_group_id, call_id));
            }
            "inspector response timeout".to_string()
        })
    }

    pub(crate) fn drain_interrupt_queue(&self) {
        self.shared.drain_interrupt_queue();
    }

    pub(crate) fn set_notification_sink(&self, context_group_id: i32, sink: NotificationSink) {
        if let Ok(mut guard) = self.shared.notif_sinks.lock() {
            guard.insert(context_group_id, sink);
        }
    }

    pub(crate) fn pause_handle(&self) -> (mpsc::Sender<InspectorCommand>, Arc<AtomicBool>) {
        (self.shared.pause_tx.clone(), self.shared.paused.clone())
    }

    pub(crate) fn interrupt_handle(
        &self,
        context_group_id: i32,
        realm_id: u64,
    ) -> InspectorInterruptHandle {
        InspectorInterruptHandle {
            shared: self.shared.clone(),
            context_group_id,
            realm_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_r_p1_6_inspector_interrupt_handle_scopes_paused_and_active_js_to_own_group() {
        crate::vm::ensure_v8();
        let iso = v8::Isolate::new(Default::default());
        let raw_iso = unsafe { iso.as_raw_isolate_ptr() };
        let gate = Arc::new(Mutex::new(22u64));
        let active_js_depth = Arc::new(AtomicUsize::new(1));
        let active_js = Arc::new(AtomicBool::new(true));
        let shared = Arc::new(InspectorShared::new(
            raw_iso,
            iso.thread_safe_handle(),
            active_js_depth,
            active_js,
            gate,
        ));
        shared.paused.store(true, Ordering::SeqCst);
        shared.paused_group.store(2, Ordering::SeqCst);

        let h1 = InspectorInterruptHandle {
            shared: shared.clone(),
            context_group_id: 1,
            realm_id: 11,
        };
        let h2 = InspectorInterruptHandle {
            shared: shared.clone(),
            context_group_id: 2,
            realm_id: 22,
        };
        // Group 1 must NOT think it is paused or active when Group 2 owns the isolate.
        assert!(!h1.is_paused());
        assert!(!h1.is_active_js());
        assert!(!h1.terminate_execution());
        assert!(!shared.is_cdp_terminated(1));
        assert!(!shared.is_cdp_terminated(2));

        // Group 2 IS paused and active.
        assert!(h2.is_paused());
        assert!(h2.is_active_js());
        drop(iso);
    }
}
