//! Interactive CDP JavaScript dialogs (`Page.javascriptDialogOpening`,
//! `Page.handleJavaScriptDialog`, `Page.javascriptDialogClosed`).
//!
//! Mirrors `cdp/fetch.rs`: when any CDP session on a page enables `Page`,
//! the engine's `dialog_intercept` channel is armed. When page JS invokes
//! `alert()`/`confirm()`/`prompt()`, `op_dialog` sends a [`DialogPause`] and
//! waits (bounded) for `Page.handleJavaScriptDialog`, which arrives on the
//! concurrent socket task and resolves the pending dialog directly from the
//! hub without going through the serial session actor.

use std::sync::{Arc, Mutex};

use diting::diting_js::ops::DialogPause;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::params::{boolean, invalid, optional_string};
use super::{ack, deliver, local_of, page_of, to_sessions, Failure, Out, SharedHub};
use crate::session::{send_command, PageOp, SessionCommand};

struct PendingDialog {
    resolver: std::sync::mpsc::SyncSender<(bool, Option<String>)>,
}

/// Per-page interactive dialog state held on [`PageSlot`](super::PageSlot).
pub(super) struct DialogSlot {
    pending: Arc<Mutex<Option<PendingDialog>>>,
}

/// Arm or disarm the page's dialog interception channel based on whether any
/// attached session currently has `page_on == true`.
pub(super) async fn sync_arm(hub: &SharedHub, session: &str) {
    enum Action {
        Arm {
            engine: String,
            target: String,
            pending: Arc<Mutex<Option<PendingDialog>>>,
        },
        Disarm {
            engine: String,
        },
        None,
    }
    let action = {
        let mut guard = hub.lock().await;
        let Ok(target) = page_of(&guard, session).map(|p| p.target_id.clone()) else {
            return;
        };
        let any_page_on = guard.sessions.values().any(|s| s.on(&target) && s.page_on);
        let Some(page) = guard.pages.get_mut(&target) else {
            return;
        };
        if any_page_on && page.dialog.is_none() {
            let pending = Arc::new(Mutex::new(None));
            page.dialog = Some(DialogSlot {
                pending: pending.clone(),
            });
            Action::Arm {
                engine: page.engine_session.clone(),
                target,
                pending,
            }
        } else if !any_page_on && page.dialog.is_some() {
            page.dialog = None;
            Action::Disarm {
                engine: page.engine_session.clone(),
            }
        } else {
            Action::None
        }
    };
    match action {
        Action::Arm {
            engine,
            target,
            pending,
        } => {
            let (tx, rx) = mpsc::unbounded_channel();
            let _ = send_command(&engine, |reply| SessionCommand::Page {
                op: PageOp::DialogIntercept { tx: Some(tx) },
                reply,
            })
            .await;
            drain(hub.clone(), target, rx, pending);
        }
        Action::Disarm { engine } => {
            let _ = send_command(&engine, |reply| SessionCommand::Page {
                op: PageOp::DialogIntercept { tx: None },
                reply,
            })
            .await;
        }
        Action::None => {}
    }
}

fn drain(
    hub: SharedHub,
    target: String,
    mut rx: mpsc::UnboundedReceiver<DialogPause>,
    pending: Arc<Mutex<Option<PendingDialog>>>,
) {
    tokio::spawn(async move {
        while let Some(pause) = rx.recv().await {
            let mut out = Out::default();
            let has_listener = {
                let guard = hub.lock().await;
                let listeners: Vec<(u64, Option<String>)> = guard
                    .sessions
                    .values()
                    .filter(|s| s.on(&target) && s.page_on)
                    .map(|s| (s.client, guard.level(Some(&s.id))))
                    .collect();
                if listeners.is_empty() {
                    false
                } else {
                    {
                        let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
                        *slot = Some(PendingDialog {
                            resolver: pause.resolver.clone(),
                        });
                    }
                    let ev = json!({
                        "url": pause.url,
                        "frameId": target,
                        "message": pause.message,
                        "type": pause.kind,
                        "hasBrowserHandler": true,
                        "defaultPrompt": pause.default_prompt,
                    });
                    for to in listeners {
                        deliver(
                            &guard,
                            &mut out,
                            0,
                            to,
                            "Page.javascriptDialogOpening",
                            ev.clone(),
                        );
                    }
                    true
                }
            };
            if !has_listener {
                let default_accept = pause.kind == "alert";
                let _ = pause.resolver.send((default_accept, None));
                continue;
            }
            for (outbox, frame) in out.spill {
                let _ = outbox.send(frame);
            }
        }
    });
}

/// `Page.handleJavaScriptDialog`: validate Chrome parameters first, then
/// resolve the active pending dialog or return Chrome's `"No dialog is showing"`.
pub(super) async fn handle_dialog(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    const MAX_PROMPT_TEXT_BYTES: usize = 1024 * 1024;
    let accept = boolean(params, "accept")?;
    let prompt_text = optional_string(params, "promptText")?.map(str::to_string);
    if prompt_text
        .as_deref()
        .is_some_and(|s| s.len() > MAX_PROMPT_TEXT_BYTES)
    {
        return Err(invalid("promptText exceeds 1 MiB limit"));
    }
    let mut out = Out::default();
    let pending_dialog = {
        let guard = hub.lock().await;
        let local = local_of(&guard, session);
        let page = page_of(&guard, session)?;
        let taken = page.dialog.as_ref().and_then(|slot| {
            slot.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        });
        if taken.is_some() {
            let user_input = prompt_text.clone().unwrap_or_default();
            to_sessions(
                &guard,
                &mut out,
                local,
                &page.target_id,
                |slot| slot.page_on,
                "Page.javascriptDialogClosed",
                || json!({ "frameId": page.target_id, "result": accept, "userInput": user_input }),
            );
        }
        taken
    };
    let Some(dialog) = pending_dialog else {
        return Err(invalid("No dialog is showing"));
    };
    let _ = dialog.resolver.send((accept, prompt_text));
    out.frames.push(ack(id, session).frames.remove(0));
    Ok(out)
}
