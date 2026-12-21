// console 消息上抛 CDP + alert/confirm/prompt 对话框 — split out of the god file (ratchet, #75).
use diting_ops::diting_op;
use diting_runtime::op_glue::{v8_set_bool, v8_set_str, v8_set_val, EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::{JsState, SharedState};

pub(super) struct DialogReply {
    accept: bool,
    value: Option<String>,
}

impl ToV8Object for DialogReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_bool(scope, obj, "accept", self.accept);
        match self.value {
            Some(v) => v8_set_str(scope, obj, "value", &v),
            None => {
                let n = v8::null(scope);
                v8_set_val(scope, obj, "value", n.into());
            }
        }
        Ok(obj.into())
    }
}

const MAX_PENDING_CONSOLE_CALLS: usize = 2048;

pub(super) fn push_pending_console_call(gs: &mut JsState, level: String, msg: String, url: String) {
    if gs.pending_console_calls.len() >= MAX_PENDING_CONSOLE_CALLS {
        let drop_n = gs.pending_console_calls.len() - MAX_PENDING_CONSOLE_CALLS + 1;
        gs.pending_console_calls.drain(..drop_n);
    }
    gs.pending_console_calls.push((level, msg, url));
}

#[diting_op]
pub(super) fn op_console_msg(state: &OpState, #[string] level: &str, #[string] msg: &str) {
    match level {
        "warn" => tracing::warn!(target: "diting::console", "{}", msg),
        "error" => tracing::error!(target: "diting::console", "{}", msg),
        _ => tracing::info!(target: "diting::console", "{}", msg),
    }
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    // Queue-time URL: the consumer may drain long after a navigation moved
    // the page elsewhere, and per-entry URLs make session_console's
    // url_contains filter truthful.
    let log_url = gs.document.url();
    push_pending_console_call(&mut gs, level.to_string(), msg.to_string(), log_url);
}

/// window.alert/confirm/prompt land here from the bootstrap stubs. There is
/// no UI to attach a dialog to, so blocking is not an option (the thread
/// that would show the dialog is the same one running the page script);
/// instead each call is answered from the session-side policy —
/// `dialog_accept` (default false = dismiss) plus `dialog_prompt_text` for
/// prompt — and recorded as a level-"dialog" console entry so
/// session_console shows what the page asked. Returns
/// `{"accept":bool,"value":string|null}`; value is only meaningful for
/// prompt, where the JS wrapper falls back to the call's default argument.
#[diting_op]
#[object]
pub(super) fn op_dialog(
    state: &OpState,
    #[string] kind: &str,
    #[string] message: &str,
    #[string] default_prompt: &str,
) -> DialogReply {
    let shared = state.borrow::<SharedState>().clone();
    let (intercept_tx, dialog_url, fallback_accept, fallback_prompt) = {
        let gs = shared.borrow();
        (
            gs.dialog_intercept.clone(),
            gs.document.url(),
            gs.dialog_accept,
            gs.dialog_prompt_text.clone(),
        )
    };
    let (accept, value) = if let Some(tx) = intercept_tx {
        let (res_tx, res_rx) = std::sync::mpsc::sync_channel(1);
        let pause = super::DialogPause {
            kind: kind.to_string(),
            message: message.to_string(),
            default_prompt: default_prompt.to_string(),
            url: dialog_url.clone(),
            resolver: res_tx,
        };
        // Polled, not one 5s recv: a watchdog fire (script guard, phase
        // wall) cannot unwind a thread parked in recv — V8's own flag stays
        // false until the op returns — so watch the fire-time stale bit like
        // the sync XHR wait does and give up early with the fallback.
        let watchdog_fired = state
            .try_borrow::<crate::runtime::StaleTerminationFlag>()
            .map(|flag| flag.0.clone());
        let answer = if tx.try_send(pause).is_ok() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match res_rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(answer) => break Some(answer),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break None,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
                let fired = watchdog_fired
                    .as_ref()
                    .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
                if fired || std::time::Instant::now() >= deadline {
                    break None;
                }
            }
        } else {
            None
        };
        if let Some((a, v)) = answer {
            (a, v)
        } else {
            match kind {
                "confirm" => (fallback_accept, None),
                "prompt" => (fallback_accept, fallback_prompt),
                _ => (true, None),
            }
        }
    } else {
        match kind {
            "confirm" => (fallback_accept, None),
            "prompt" => (fallback_accept, fallback_prompt),
            // alert: nothing to answer, recorded for observability only.
            _ => (true, None),
        }
    };
    let payload =
        crate::cdp_log::format_dialog_console_payload(kind, message, accept, value.as_deref());
    push_pending_console_call(
        &mut shared.borrow_mut(),
        "dialog".to_string(),
        payload,
        dialog_url,
    );
    DialogReply { accept, value }
}
