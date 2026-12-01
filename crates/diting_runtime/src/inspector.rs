//! Native V8 Inspector bridge (`v8::inspector::V8Inspector` + `V8InspectorSession`).
//!
//! Enables genuine `Debugger.*`, `Profiler.*`, and `Runtime.setAsyncCallStackDepth`
//! protocol dispatch against the live V8 isolate, including synchronous pause/resume
//! message pumping inside `V8InspectorClientImpl::run_message_loop_on_pause`.

use std::collections::HashMap;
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

/// Shared state between `Vm`, `ChannelImpl`, `V8InspectorClientImpl`, and the
/// CDP face's pause bypass channel.
pub(crate) struct InspectorShared {
    pending_replies: Mutex<HashMap<i32, mpsc::Sender<String>>>,
    notif_sink: Mutex<Option<NotificationSink>>,
    pause_rx: Mutex<Option<mpsc::Receiver<InspectorCommand>>>,
    pause_tx: mpsc::Sender<InspectorCommand>,
    paused: Arc<AtomicBool>,
    /// Raw pointer to `V8InspectorSession` owned by `InspectorBridge`.
    /// ONLY dereferenced synchronously on the isolate's own thread inside
    /// `run_message_loop_on_pause` while `InspectorBridge` is alive.
    session_ptr: AtomicUsize,
}

impl InspectorShared {
    fn new() -> Self {
        let (pause_tx, pause_rx) = mpsc::channel();
        Self {
            pending_replies: Mutex::new(HashMap::new()),
            notif_sink: Mutex::new(None),
            pause_rx: Mutex::new(Some(pause_rx)),
            pause_tx,
            paused: Arc::new(AtomicBool::new(false)),
            session_ptr: AtomicUsize::new(0),
        }
    }

    fn emit_notification(&self, msg: String) {
        let sink = self.notif_sink.lock().ok().and_then(|g| g.clone());
        if let Some(cb) = sink {
            cb(msg);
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
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(cmd) => {
                    if let Ok(mut pending) = self.shared.pending_replies.lock() {
                        pending.insert(cmd.call_id, cmd.reply);
                    }
                    let ptr = self.shared.session_ptr.load(Ordering::SeqCst);
                    if ptr != 0 {
                        // SAFETY: `session_ptr` points to the Box-allocated
                        // `V8InspectorSession` owned by `InspectorBridge` on
                        // this same isolate thread.
                        let session = unsafe { &*(ptr as *const V8InspectorSession) };
                        let view = StringView::from(cmd.message.as_bytes());
                        session.dispatch_protocol_message(view);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                | Err(mpsc::RecvTimeoutError::Disconnected) => {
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
    }
}

impl InspectorBridge {
    /// Create a `V8Inspector` for `isolate`, register `context` as group 1,
    /// and open a `FullyTrusted` `V8InspectorSession`.
    pub(crate) fn create(
        isolate: &mut v8::OwnedIsolate,
        context: &v8::Global<v8::Context>,
    ) -> Self {
        let shared = Arc::new(InspectorShared::new());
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
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| "inspector response timeout".to_string())
    }

    pub(crate) fn set_notification_sink(&self, sink: NotificationSink) {
        if let Ok(mut guard) = self.shared.notif_sink.lock() {
            *guard = Some(sink);
        }
    }

    pub(crate) fn pause_handle(&self) -> (mpsc::Sender<InspectorCommand>, Arc<AtomicBool>) {
        (self.shared.pause_tx.clone(), self.shared.paused.clone())
    }
}
