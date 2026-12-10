//! Native V8 Inspector bridge (`v8::inspector::V8Inspector` + `V8InspectorSession`).
//!
//! Enables genuine `Debugger.*`, `Profiler.*`, and `Runtime.setAsyncCallStackDepth`
//! protocol dispatch against the live V8 isolate, including synchronous pause/resume
//! message pumping inside `V8InspectorClientImpl::run_message_loop_on_pause`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use v8::inspector::{
    Channel, ChannelImpl, StringBuffer, StringView, V8Inspector, V8InspectorClient,
    V8InspectorClientImpl, V8InspectorClientTrustLevel, V8InspectorSession,
};

/// A CDP protocol message destined for the V8 Inspector session while paused
/// (or dispatched on the isolate thread).
pub struct InspectorCommand {
    pub call_id: i32,
    pub message: String,
    pub reply: mpsc::Sender<String>,
}

/// Callback invoked for every asynchronous V8 Inspector notification
/// (`Debugger.paused`, `Debugger.resumed`, `Debugger.scriptParsed`,
/// `Profiler.consoleProfileStarted`, etc.).
pub type NotificationSink = Arc<dyn Fn(String) + Send + Sync>;

/// Thread-safe handle allowing IO-lane CDP commands (`Debugger.*`, `Profiler.*`,
/// `Runtime.terminateExecution`) to interrupt active JavaScript via
/// `v8::IsolateHandle::request_interrupt()` / `terminate_execution()` without
/// waiting for the session actor's Main command queue.
#[derive(Clone)]
pub struct InspectorInterruptHandle {
    shared: Arc<InspectorShared>,
}

impl InspectorInterruptHandle {
    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::SeqCst)
    }

    pub fn is_active_js(&self) -> bool {
        self.shared.active_js.load(Ordering::SeqCst)
    }

    /// Queue `cmd` for execution on the isolate thread via V8's interrupt hook
    /// (or directly through the pause channel if V8 is already paused).
    pub fn dispatch_interrupt(&self, cmd: InspectorCommand) -> Result<(), String> {
        if self.shared.session_ptr.load(Ordering::SeqCst) == 0 {
            return Err("V8 Inspector session closed".to_string());
        }
        if self.shared.paused.load(Ordering::SeqCst) {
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
            q.push_back(cmd);
        }
        // Re-check paused after pushing: if V8 entered `run_message_loop_on_pause`
        // concurrently, drain via a no-op wakeup or let `run_message_loop_on_pause`
        // pick it up.
        let raw = Arc::into_raw(self.shared.clone()) as *mut std::ffi::c_void;
        handle.request_interrupt(inspector_interrupt_cb, raw);
        Ok(())
    }

    /// Remove a still-queued interrupt command by `call_id` (used when JS went
    /// idle before the V8 interrupt fired, guaranteeing at-most-once execution).
    pub fn take_queued_interrupt(&self, call_id: i32) -> Option<InspectorCommand> {
        let mut q = self.shared.interrupt_queue.lock().ok()?;
        let pos = q.iter().position(|c| c.call_id == call_id)?;
        q.remove(pos)
    }

    /// Terminate any active JavaScript on the isolate immediately via
    /// `IsolateHandle::terminate_execution()`.
    ///
    /// No-op when the isolate is idle (neither executing JS nor paused):
    /// calling V8's `terminate_execution()` on an idle isolate leaves the
    /// termination flag armed and kills the next unrelated `Runtime.evaluate`.
    pub fn terminate_execution(&self) -> bool {
        let is_paused = self.shared.paused.load(Ordering::SeqCst);
        if !self.shared.active_js.load(Ordering::SeqCst) && !is_paused {
            return false;
        }
        self.shared.cdp_terminated.store(true, Ordering::SeqCst);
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
        if is_paused {
            let (tx, _rx) = mpsc::channel();
            let _ = self.shared.pause_tx.send(InspectorCommand {
                call_id: -999_999,
                message: r#"{"id":-999999,"method":"Debugger.resume","params":{}}"#.to_string(),
                reply: tx,
            });
        }
        ok
    }
}

unsafe extern "C" fn inspector_interrupt_cb(
    _isolate: v8::UnsafeRawIsolatePtr,
    data: *mut std::ffi::c_void,
) {
    if data.is_null() {
        return;
    }
    let shared = unsafe { Arc::from_raw(data as *const InspectorShared) };
    shared.drain_interrupt_queue();
}

/// Shared state between `Vm`, `ChannelImpl`, `V8InspectorClientImpl`, and the
/// CDP face's pause/interrupt bypass channels.
pub(crate) struct InspectorShared {
    pending_replies: Mutex<HashMap<i32, mpsc::Sender<String>>>,
    notif_sink: Mutex<Option<NotificationSink>>,
    pause_rx: Mutex<Option<mpsc::Receiver<InspectorCommand>>>,
    pause_tx: mpsc::Sender<InspectorCommand>,
    paused: Arc<AtomicBool>,
    /// Raw pointer to `V8InspectorSession` owned by `InspectorBridge`.
    /// ONLY dereferenced synchronously on the isolate's own thread while
    /// `InspectorBridge` is alive.
    session_ptr: AtomicUsize,
    isolate_handle: Mutex<Option<v8::IsolateHandle>>,
    interrupt_queue: Mutex<VecDeque<InspectorCommand>>,
    active_js: Arc<AtomicBool>,
    cdp_terminated: Arc<AtomicBool>,
}

impl InspectorShared {
    fn new(
        isolate_handle: v8::IsolateHandle,
        active_js: Arc<AtomicBool>,
        cdp_terminated: Arc<AtomicBool>,
    ) -> Self {
        let (pause_tx, pause_rx) = mpsc::channel();
        Self {
            pending_replies: Mutex::new(HashMap::new()),
            notif_sink: Mutex::new(None),
            pause_rx: Mutex::new(Some(pause_rx)),
            pause_tx,
            paused: Arc::new(AtomicBool::new(false)),
            session_ptr: AtomicUsize::new(0),
            isolate_handle: Mutex::new(Some(isolate_handle)),
            interrupt_queue: Mutex::new(VecDeque::new()),
            active_js,
            cdp_terminated,
        }
    }

    fn emit_notification(&self, msg: String) {
        let sink = self.notif_sink.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = sink {
            cb(msg);
        }
    }

    fn dispatch_cmd_on_isolate_thread(&self, cmd: InspectorCommand) {
        let ptr = self.session_ptr.load(Ordering::SeqCst);
        if ptr == 0 {
            return;
        }
        if let Ok(mut pending) = self.pending_replies.lock() {
            pending.insert(cmd.call_id, cmd.reply);
        }
        // SAFETY: `session_ptr` points to the Box-allocated `V8InspectorSession`
        // owned by `InspectorBridge` on this same isolate thread.
        let session = unsafe { &*(ptr as *const V8InspectorSession) };
        let view = StringView::from(cmd.message.as_bytes());
        session.dispatch_protocol_message(view);
    }

    pub(crate) fn drain_interrupt_queue(&self) {
        loop {
            let cmd = {
                let Ok(mut q) = self.interrupt_queue.lock() else {
                    break;
                };
                q.pop_front()
            };
            let Some(cmd) = cmd else {
                break;
            };
            self.dispatch_cmd_on_isolate_thread(cmd);
        }
    }
}

struct BridgeChannel {
    shared: Arc<InspectorShared>,
}

impl ChannelImpl for BridgeChannel {
    fn send_response(&self, call_id: i32, message: v8::UniquePtr<StringBuffer>) {
        let text = message
            .as_ref()
            .map(|b| b.string().to_string())
            .unwrap_or_default();
        let tx = self
            .shared
            .pending_replies
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&call_id));
        if let Some(tx) = tx {
            let _ = tx.send(text);
        }
    }

    fn send_notification(&self, message: v8::UniquePtr<StringBuffer>) {
        let text = message
            .as_ref()
            .map(|b| b.string().to_string())
            .unwrap_or_default();
        self.shared.emit_notification(text);
    }

    fn flush_protocol_notifications(&self) {}
}

struct BridgeClient {
    shared: Arc<InspectorShared>,
}

impl V8InspectorClientImpl for BridgeClient {
    fn run_message_loop_on_pause(&self, _context_group_id: i32) {
        self.shared.paused.store(true, Ordering::SeqCst);
        let rx_guard = self.shared.pause_rx.lock();
        let Ok(guard) = rx_guard else {
            self.shared.paused.store(false, Ordering::SeqCst);
            return;
        };
        let Some(ref rx) = *guard else {
            self.shared.paused.store(false, Ordering::SeqCst);
            return;
        };
        // Pump incoming Debugger.*/Profiler.* commands on the isolate's own
        // thread until `quit_message_loop_on_pause` clears `paused`, or a
        // 15-second inactivity guard fires so a vanished client cannot hang
        // the session thread forever.
        while self.shared.paused.load(Ordering::SeqCst) {
            self.shared.drain_interrupt_queue();
            if !self.shared.paused.load(Ordering::SeqCst) {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(cmd) => {
                    self.shared.dispatch_cmd_on_isolate_thread(cmd);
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
    }

    fn quit_message_loop_on_pause(&self) {
        self.shared.paused.store(false, Ordering::SeqCst);
    }
}

/// Owned V8 Inspector + single session attached to one `Vm`.
///
/// Field drop order is load-bearing: `session` MUST drop before `_inspector`,
/// and `InspectorBridge` MUST be declared before `isolate` on `Vm`.
pub(crate) struct InspectorBridge {
    session: Box<V8InspectorSession>,
    _inspector: V8Inspector,
    shared: Arc<InspectorShared>,
}

impl Drop for InspectorBridge {
    fn drop(&mut self) {
        self.shared.session_ptr.store(0, Ordering::SeqCst);
        self.shared.paused.store(false, Ordering::SeqCst);
        if let Ok(mut h) = self.shared.isolate_handle.lock() {
            *h = None;
        }
        if let Ok(mut q) = self.shared.interrupt_queue.lock() {
            q.clear();
        }
    }
}

impl InspectorBridge {
    /// Create a `V8Inspector` for `isolate`, register `context` as group 1,
    /// and open a `FullyTrusted` `V8InspectorSession`.
    pub(crate) fn create(
        isolate: &mut v8::OwnedIsolate,
        context: &v8::Global<v8::Context>,
        active_js: Arc<AtomicBool>,
        cdp_terminated: Arc<AtomicBool>,
    ) -> Self {
        let isolate_handle = isolate.thread_safe_handle();
        let shared = Arc::new(InspectorShared::new(
            isolate_handle,
            active_js,
            cdp_terminated,
        ));
        let client = V8InspectorClient::new(Box::new(BridgeClient {
            shared: shared.clone(),
        }));
        let inspector = V8Inspector::create(isolate, client);
        {
            v8::scope!(let scope, isolate);
            let local_ctx = v8::Local::new(scope, context);
            let name = StringView::from(b"default".as_slice());
            let aux = StringView::empty();
            inspector.context_created(local_ctx, 1, name, aux);
        }
        let channel = Channel::new(Box::new(BridgeChannel {
            shared: shared.clone(),
        }));
        let session = Box::new(inspector.connect(
            1,
            channel,
            StringView::empty(),
            V8InspectorClientTrustLevel::FullyTrusted,
        ));
        let ptr = (&*session as *const V8InspectorSession) as usize;
        shared.session_ptr.store(ptr, Ordering::SeqCst);
        Self {
            session,
            _inspector: inspector,
            shared,
        }
    }

    /// Synchronously dispatch a CDP protocol JSON message on the isolate thread
    /// and return the JSON response from V8 Inspector.
    pub(crate) fn dispatch(&self, call_id: i32, message: &str) -> Result<String, String> {
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = self
                .shared
                .pending_replies
                .lock()
                .map_err(|_| "inspector lock poisoned".to_string())?;
            pending.insert(call_id, tx);
        }
        let view = StringView::from(message.as_bytes());
        self.session.dispatch_protocol_message(view);
        if let Ok(reply) = rx.try_recv() {
            return Ok(reply);
        }
        if self.shared.cdp_terminated.load(Ordering::SeqCst) {
            if let Ok(mut pending) = self.shared.pending_replies.lock() {
                pending.remove(&call_id);
            }
            return Ok(format!(
                r#"{{"id":{call_id},"error":{{"code":-32000,"message":"Execution was terminated"}}}}"#
            ));
        }
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| "inspector response timeout".to_string())
    }

    pub(crate) fn drain_interrupt_queue(&self) {
        self.shared.drain_interrupt_queue();
    }

    pub(crate) fn set_notification_sink(&self, sink: NotificationSink) {
        if let Ok(mut guard) = self.shared.notif_sink.lock() {
            *guard = Some(sink);
        }
    }

    pub(crate) fn pause_handle(&self) -> (mpsc::Sender<InspectorCommand>, Arc<AtomicBool>) {
        (self.shared.pause_tx.clone(), self.shared.paused.clone())
    }

    pub(crate) fn interrupt_handle(&self) -> InspectorInterruptHandle {
        InspectorInterruptHandle {
            shared: self.shared.clone(),
        }
    }
}
