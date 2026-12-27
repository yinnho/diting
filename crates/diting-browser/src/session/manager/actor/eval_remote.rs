//! `SessionCommand::EvalRemote` on the session thread — the
//! remote-object evaluate the CDP `Runtime.*` face needs. Split from
//! actor.rs for the god-file cap; the by-value settle is the engine half
//! of what the face's `serialize_by_value` does.

use std::time::{Duration, Instant};

use diting::diting_js::runtime::{
    BAD_CALL_ARGUMENT, EvalInput, EvalOutcome, JsRuntime, ObjectIdState, RemoteObjectInfo,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::super::super::commands::{CallOnRequest, HandleParts, NativeInputReply, RemoteReply};
use super::super::super::state::drain_console;
use super::SessionActor;

/// An in-flight `awaitPromise: true` evaluation whose Promise did not settle
/// synchronously. Polled after every command and on short pump slices so other
/// sessions and `Runtime.addBinding` callbacks never deadlock behind it.
pub(super) struct PendingAwait {
    id: u64,
    realm_id: i64,
    return_by_value: bool,
    deadline: Instant,
    reply: RemoteReply,
}

/// Pure-Rust validator matching `JsRuntime::call_argument_code` (`eval_code.rs`):
/// accepts only CDP `UnserializableValue` literals (`NaN`, `Infinity`, `-Infinity`,
/// `-0`, or signed decimal BigInt `^-?[0-9]{1,1024}n$`) without ever executing JS.
fn is_valid_unserializable_value(text: &str) -> bool {
    if matches!(text, "NaN" | "Infinity" | "-Infinity" | "-0") {
        return true;
    }
    if let Some(body) = text.strip_suffix('n') {
        let digits = body.strip_prefix('-').unwrap_or(body);
        return !digits.is_empty()
            && digits.len() <= 1024
            && digits.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

const ATTACH_AWAIT_FN: &str = "function(id) {\
    var c = globalThis.__diting_cdp;\
    var b = c && c.wdReg && c.wdReg.__bidiBuiltins;\
    var oc = (b && b.ObjectCreate) || Object.create;\
    var m = (c && c.paTable) || (c && (c.paTable = oc(null)));\
    if (!m) return false;\
    var s = oc(null);\
    s.d = false; s.ok = false; s.v = undefined;\
    m[id] = s;\
    var onOk = function(v) { s.d = true; s.ok = true; s.v = v; };\
    var onErr = function(e) { s.d = true; s.ok = false; s.v = e; };\
    if (b && b.FnCall && b.PromiseThen) {\
        b.FnCall.call(b.PromiseThen, this, onOk, onErr);\
    } else {\
        Promise.prototype.then.call(this, onOk, onErr);\
    }\
    return s.d;\
}";

impl SessionActor {
    /// If `outcome` is an unsettled Promise and `await_promise` is true, hook
    /// its settlement into `globalThis.__diting_pa[id]`, give fast microtasks
    /// one short slice to finish, and either return the settled outcome right
    /// away or park it in `self.pending_awaits` (returning `Ok(None)`).
    async fn maybe_park_promise(
        &mut self,
        outcome: EvalOutcome,
        await_promise: bool,
        return_by_value: bool,
        timeout_ms: u64,
        reply: RemoteReply,
    ) -> Option<(
        Result<(EvalOutcome, Option<RemoteObjectInfo>), String>,
        RemoteReply,
    )> {
        if !await_promise
            || outcome.exception.is_some()
            || outcome.info.subtype.as_deref() != Some("promise")
        {
            let Some(js) = self.page.inner.js.as_mut() else {
                return Some((Err("page has no JS runtime".to_string()), reply));
            };
            let settled = finalize_outcome(js, outcome, return_by_value);
            return Some((settled, reply));
        }
        let Some(promise_oid) = outcome.info.object_id.clone() else {
            let Some(js) = self.page.inner.js.as_mut() else {
                return Some((Err("page has no JS runtime".to_string()), reply));
            };
            let settled = finalize_outcome(js, outcome, return_by_value);
            return Some((settled, reply));
        };
        const MAX_PENDING_AWAITS: usize = 64;
        if self.pending_awaits.len() >= MAX_PENDING_AWAITS {
            if let Some(js) = self.page.inner.js.as_mut() {
                js.release_object(&promise_oid);
            }
            return Some((
                Err(format!(
                    "too many concurrent pending async evaluations (cap {MAX_PENDING_AWAITS})"
                )),
                reply,
            ));
        }
        let await_id = self.next_await_id;
        self.next_await_id += 1;
        let realm_id = {
            let Some(js) = self.page.inner.js.as_mut() else {
                return Some((Err("page has no JS runtime".to_string()), reply));
            };
            let rid = js.realm_id();
            let hook = js
                .call_function_on_remote_outcome_privileged(
                    ATTACH_AWAIT_FN,
                    Some(&promise_oid),
                    &[json!({ "value": await_id })],
                    false,
                    false,
                    None,
                )
                .await;
            js.release_object(&promise_oid);
            if hook.is_err() || hook.as_ref().is_ok_and(|h| h.exception.is_some()) {
                return Some((
                    Err("Failed to attach promise await handler".to_string()),
                    reply,
                ));
            }
            rid
        };
        // Give already-resolved microtasks (e.g. `async () => 1 + 2`) a fast
        // chance to settle without parking.
        self.page.pump_event_loop_slice(2).await;
        if let Some(settled) = self.try_read_settled_await(await_id, return_by_value).await {
            return Some((settled, reply));
        }
        // Flush pending page-initiated navigations/downloads and same-document
        // history moves ahead of console/binding events so `Browser.downloadWillBegin`
        // and `Page.navigatedWithinDocument` fire immediately while the promise stays parked.
        self.follow_page_navigation().await;
        // Flush console / `Runtime.bindingCalled` and network events NOW so
        // clients waiting on a binding or fetch triggered by the async eval
        // hear them immediately while the promise stays parked.
        super::drain_console_publish(
            &mut self.page,
            &mut self.console_ring,
            &mut self.console_subs,
        );
        super::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        let now0 = Instant::now();
        let deadline = now0
            .checked_add(Duration::from_millis(timeout_ms.min(300_000)))
            .unwrap_or(now0);
        self.pending_awaits.push(PendingAwait {
            id: await_id,
            realm_id,
            return_by_value,
            deadline,
            reply,
        });
        None
    }

    async fn try_read_settled_await(
        &mut self,
        id: u64,
        return_by_value: bool,
    ) -> Option<Result<(EvalOutcome, Option<RemoteObjectInfo>), String>> {
        let js = self.page.inner.js.as_mut()?;
        let probe = js
            .evaluate_remote_outcome_privileged(
                &format!(
                    "(function(){{ var c = globalThis.__diting_cdp; var m = c && c.paTable; var s = m && m[{id}]; return s && s.d ? (s.ok ? 1 : 2) : 0; }})()"
                ),
                false,
                false,
                5_000,
                None,
                EvalInput::Script,
            )
            .await
            .ok()?;
        let state = probe
            .info
            .value
            .as_ref()
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if state == 0 {
            return None;
        }
        let read_script = if state == 1 {
            format!(
                "(function(){{ var m = globalThis.__diting_cdp.paTable; var s = m[{id}]; delete m[{id}]; return s.v; }})()"
            )
        } else {
            format!(
                "(function(){{ var m = globalThis.__diting_cdp.paTable; var s = m[{id}]; delete m[{id}]; throw s.v; }})()"
            )
        };
        let res = match js
            .evaluate_remote_outcome_privileged(
                &read_script,
                false,
                false,
                5_000,
                None,
                EvalInput::Script,
            )
            .await
        {
            Err(err) => Err(err),
            Ok(mut outcome) => {
                if state == 2
                    && let Some(exc) = outcome.exception.as_mut()
                {
                    exc.in_promise = true;
                }
                finalize_outcome(js, outcome, return_by_value)
            }
        };
        Some(res)
    }

    pub(super) async fn poll_pending_awaits(&mut self) {
        if self.pending_awaits.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_awaits);
        let mut still_pending = Vec::with_capacity(pending.len());
        let now = Instant::now();
        for item in pending {
            let current_realm = self.page.inner.js.as_ref().map(|js| js.realm_id());
            if current_realm != Some(item.realm_id) {
                let _ = item
                    .reply
                    .send(Err("Execution context was destroyed.".to_string()));
                continue;
            }
            if let Some(settled) = self
                .try_read_settled_await(item.id, item.return_by_value)
                .await
            {
                let mut calls = drain_console(&mut self.page, &mut self.console_ring);
                forward_xhr_hints(&mut calls, &mut self.console_subs);
                let write_nav = self.page.inner.take_pending_write_nav();
                let outcome = settled.map(|(outcome, pre)| (outcome, pre, calls, write_nav));
                super::publish_network(
                    &mut self.page,
                    &mut self.net_seen,
                    &mut self.console_subs,
                    Some(&self.resp_capture),
                );
                self.publish_file_choosers();
                if !self.console_subs.is_empty()
                    && !self.page.inner.has_pending_history_jump()
                    && !self.page.inner.has_pending_navigation()
                {
                    self.follow_same_document_move();
                }
                let _ = item.reply.send(outcome);
                continue;
            }
            if now >= item.deadline {
                if let Some(js) = self.page.inner.js.as_mut() {
                    let _ = js
                        .evaluate_remote_outcome_privileged(
                            &format!(
                                "if (globalThis.__diting_cdp && globalThis.__diting_cdp.paTable) delete globalThis.__diting_cdp.paTable[{}];",
                                item.id
                            ),
                            false,
                            false,
                            1_000,
                            None,
                            EvalInput::Script,
                        )
                        .await;
                }
                let _ = item
                    .reply
                    .send(Err("Promise evaluation timed out".to_string()));
                continue;
            }
            still_pending.push(item);
        }
        self.pending_awaits = still_pending;
    }

    /// Same guards as `on_eval`, the outcome itself on the reply, by-value
    /// already read where asked.
    pub(super) async fn on_eval_remote(
        &mut self,
        script: String,
        await_promise: bool,
        return_by_value: bool,
        timeout_ms: Option<u64>,
        privileged: bool,
        reply: RemoteReply,
    ) {
        // A healthy blank page whose realm was deferred materializes on
        // this first JS touch; a failed navigation still reports #80.
        self.page.inner.materialize_deferred_realm();
        if !self.page.inner.has_js() {
            let err = format!(
                "page has no JS runtime — the last navigation did not \
                 complete{}; navigate again",
                self.last_nav_error
                    .as_deref()
                    .map(|nav| format!(" ({})", nav))
                    .unwrap_or_default()
            );
            let _ = reply.send(Err(err));
            return;
        }
        let strict_watchdog = timeout_ms.is_some();
        let timeout = timeout_ms.unwrap_or(30_000).clamp(50, 300_000);
        let raw = {
            let Some(js) = self.page.inner.js.as_mut() else {
                let _ = reply.send(Err("page has no JS runtime".to_string()));
                return;
            };
            match (privileged, strict_watchdog) {
                (true, true) => {
                    js.evaluate_remote_outcome_privileged_strict(
                        &script,
                        false,
                        false,
                        timeout,
                        None,
                        EvalInput::Script,
                    )
                    .await
                }
                (true, false) => {
                    js.evaluate_remote_outcome_privileged(
                        &script,
                        false,
                        false,
                        timeout,
                        None,
                        EvalInput::Script,
                    )
                    .await
                }
                (false, true) => {
                    js.evaluate_remote_outcome_strict(
                        &script,
                        false,
                        false,
                        timeout,
                        None,
                        EvalInput::Script,
                    )
                    .await
                }
                (false, false) => {
                    js.evaluate_remote_outcome(
                        &script,
                        false,
                        false,
                        timeout,
                        None,
                        EvalInput::Script,
                    )
                    .await
                }
            }
        };
        let (outcome, reply) = match raw {
            Err(err) => (Err(err), reply),
            Ok(outcome) => {
                match self
                    .maybe_park_promise(outcome, await_promise, return_by_value, timeout, reply)
                    .await
                {
                    Some(done) => done,
                    None => return,
                }
            }
        };
        if !await_promise {
            self.page.pump_event_loop_slice(0).await;
        }
        // The page-side drain a CDP command owes its face — the same two
        // queues `cdp::runtime::dispatch` empties for the Cdp channel.
        let mut calls = drain_console(&mut self.page, &mut self.console_ring);
        forward_xhr_hints(&mut calls, &mut self.console_subs);
        let write_nav = self.page.inner.take_pending_write_nav();
        let outcome = outcome.map(|(outcome, pre)| (outcome, pre, calls, write_nav));
        super::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        self.publish_file_choosers();
        // A pushState the evaluation just ran is the page's move already —
        // adopt it before replying so `flush_push_barrier` delivers
        // `Page.navigatedWithinDocument` strictly ahead of the reply.
        if !self.console_subs.is_empty()
            && !self.page.inner.has_pending_history_jump()
            && !self.page.inner.has_pending_navigation()
        {
            self.follow_same_document_move();
        }
        let _ = reply.send(outcome);
    }

    /// Unified single-stack native V8 input executor (`SessionCommand::DispatchInput`).
    /// Runs direct V8 input ops with zero JS compilation, then drains console /
    /// write_nav / network / same-document navigation identical to `on_eval_remote`.
    pub(super) async fn on_dispatch_input(
        &mut self,
        op: diting::diting_js::NativeInputOp,
        timeout_ms: Option<u64>,
        reply: NativeInputReply,
    ) {
        self.page.inner.materialize_deferred_realm();
        if !self.page.inner.has_js() {
            let err = format!(
                "page has no JS runtime — the last navigation did not complete{}; navigate again",
                self.last_nav_error
                    .as_deref()
                    .map(|nav| format!(" ({nav})"))
                    .unwrap_or_default()
            );
            let _ = reply.send(Err(err));
            return;
        }
        let timeout = Duration::from_millis(timeout_ms.unwrap_or(30_000).clamp(100, 300_000));
        let raw = self.page.inner.dispatch_native_input(&op, timeout);
        self.page.pump_event_loop_slice(0).await;
        let mut calls = drain_console(&mut self.page, &mut self.console_ring);
        forward_xhr_hints(&mut calls, &mut self.console_subs);
        let write_nav = self.page.inner.take_pending_write_nav();
        super::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        self.publish_file_choosers();
        if !self.console_subs.is_empty()
            && !self.page.inner.has_pending_history_jump()
            && !self.page.inner.has_pending_navigation()
        {
            self.follow_same_document_move();
        }
        let _ = reply.send(raw.map(|val| (val, calls, write_nav)));
    }

    pub(super) fn publish_file_choosers(&mut self) {
        if self.console_subs.is_empty() {
            return;
        }
        let items = self.page.inner.take_file_chooser_events();
        for (mode, backend_node_id) in items {
            let ev = super::super::super::commands::SessionEvent::FileChooserOpened {
                mode,
                backend_node_id,
            };
            self.console_subs
                .retain(|sub| super::super::super::state::try_publish_event(sub, ev.clone()));
        }
    }

    /// `SessionCommand::CallOn`: `Runtime.callFunctionOn` — Chrome's
    /// dead-handle order on the session thread (the face already read
    /// each wire id into [`HandleParts`]), the unserializableValue probe,
    /// the call itself, then the same by-value settle `on_eval_remote`
    /// does.
    pub(super) async fn on_call_on(
        &mut self,
        args: CallOnRequest,
        privileged: bool,
        reply: RemoteReply,
    ) {
        let CallOnRequest {
            declaration,
            object_id,
            arguments,
            by_value,
            await_promise,
            return_by_value,
            timeout_ms,
            receiver,
            arg_ids,
        } = args;
        self.page.inner.materialize_deferred_realm();
        if !self.page.inner.has_js() {
            let _ = reply.send(Err("page has no JS runtime".to_string()));
            return;
        }
        let explicit_timeout = timeout_ms.map(|ms| ms.clamp(50, 300_000));
        let timeout = explicit_timeout.unwrap_or(30_000);
        let raw = {
            let Some(js) = self.page.inner.js.as_mut() else {
                let _ = reply.send(Err("page has no JS runtime".to_string()));
                return;
            };
            // The receiver is asked about first, as Chrome does, then
            // each argument in order.
            if let Some(dead) = receiver
                .as_ref()
                .and_then(|parts| dead_handle_word(handle_state_of(parts, js)))
            {
                Err(dead.to_string())
            } else {
                let mut dead: Option<String> = None;
                for (argument, parts) in arguments.iter().zip(arg_ids.iter()) {
                    if let Some(parts) = parts {
                        if let Some(word) = dead_argument_word(handle_state_of(parts, js)) {
                            dead = Some(word.to_string());
                            break;
                        }
                    } else if argument.get("value").is_none()
                        && let Some(text) =
                            argument.get("unserializableValue").and_then(Value::as_str)
                        && !is_valid_unserializable_value(text)
                    {
                        dead = Some(BAD_CALL_ARGUMENT.to_string());
                        break;
                    }
                }
                if let Some(dead) = dead {
                    Err(dead)
                } else if privileged {
                    js.call_function_on_remote_outcome_privileged_with_timeout(
                        &declaration,
                        object_id.as_deref(),
                        &arguments,
                        by_value,
                        false,
                        None,
                        explicit_timeout,
                    )
                    .await
                } else {
                    js.call_function_on_remote_outcome_with_timeout(
                        &declaration,
                        object_id.as_deref(),
                        &arguments,
                        by_value,
                        false,
                        None,
                        explicit_timeout,
                    )
                    .await
                }
            }
        };
        let (outcome, reply) = match raw {
            Err(err) => (Err(err), reply),
            Ok(outcome) => {
                match self
                    .maybe_park_promise(outcome, await_promise, return_by_value, timeout, reply)
                    .await
                {
                    Some(done) => done,
                    None => return,
                }
            }
        };
        if !await_promise {
            self.page.pump_event_loop_slice(0).await;
        }
        // The same page-side drain `on_eval_remote` owes the face.
        let mut calls = drain_console(&mut self.page, &mut self.console_ring);
        forward_xhr_hints(&mut calls, &mut self.console_subs);
        let write_nav = self.page.inner.take_pending_write_nav();
        let outcome = outcome.map(|(outcome, pre)| (outcome, pre, calls, write_nav));
        super::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        self.publish_file_choosers();
        // A pushState the evaluation just ran is the page's move already —
        // adopt it before replying so `flush_push_barrier` delivers
        // `Page.navigatedWithinDocument` strictly ahead of the reply.
        if !self.console_subs.is_empty()
            && !self.page.inner.has_pending_history_jump()
            && !self.page.inner.has_pending_navigation()
        {
            self.follow_same_document_move();
        }
        let _ = reply.send(outcome);
    }
}

fn forward_xhr_hints(
    calls: &mut Vec<(String, String, String)>,
    subs: &mut Vec<tokio::sync::mpsc::Sender<super::super::super::commands::SessionEvent>>,
) {
    if subs.is_empty() {
        return;
    }
    let mut keep = Vec::with_capacity(calls.len());
    for (level, text, url) in std::mem::take(calls) {
        if text.starts_with("\u{0}__diting_cdp_ev__:") && text.contains("\"__diting_xhr_hint\"") {
            subs.retain(|sub| {
                super::super::super::state::try_publish_event(
                    sub,
                    super::super::super::commands::SessionEvent::Console {
                        level: level.clone(),
                        text: text.clone(),
                        url: url.clone(),
                    },
                )
            });
        } else {
            keep.push((level, text, url));
        }
    }
    *calls = keep;
}

fn finalize_outcome(
    js: &mut JsRuntime,
    mut outcome: EvalOutcome,
    return_by_value: bool,
) -> Result<(EvalOutcome, Option<RemoteObjectInfo>), String> {
    let pre_info = (return_by_value && outcome.exception.is_some()).then(|| outcome.info.clone());
    if return_by_value {
        settle_by_value(js, &mut outcome).map(|()| (outcome, pre_info))
    } else {
        Ok((outcome, None))
    }
}

/// What the face's [`HandleParts`] make of an id, once the engine is
/// asked — the same order `cdp::objects::state` reads them in: no parts
/// at all is no id, a realm that is not this runtime's is gone whatever
/// its number says, an empty number is released, a non-canonical
/// spelling is no id, and only then the engine's own answer.
fn handle_state_of(parts: &HandleParts, js: &mut JsRuntime) -> ObjectIdState {
    match parts {
        HandleParts::NoId => ObjectIdState::Unparseable,
        HandleParts::Parts { realm: None, .. } => ObjectIdState::Gone,
        HandleParts::Parts {
            realm: Some(realm), ..
        } if *realm != js.realm_id() => ObjectIdState::Gone,
        HandleParts::Parts { number: None, .. } => ObjectIdState::Released,
        HandleParts::Parts {
            canonical: false, ..
        } => ObjectIdState::Unparseable,
        HandleParts::Parts {
            realm: Some(realm),
            number: Some(number),
            ..
        } => js.object_state_of(*realm, *number),
    }
}

/// What Chrome says of an `objectId` that names nothing it will run
/// against — the same three words `cdp::runtime::dead_handle` gives,
/// repeated here until the Cdp channel is gone and they live only here.
fn dead_handle_word(state: ObjectIdState) -> Option<&'static str> {
    match state {
        ObjectIdState::Held => None,
        ObjectIdState::Unparseable => Some("Invalid remote object id"),
        ObjectIdState::Gone => Some("Cannot find context with specified id"),
        ObjectIdState::Released => Some("Could not find object with given id"),
    }
}

/// The same for an `objectId` among the arguments, where Chrome words an
/// id of a world that is not the receiver's its own way.
fn dead_argument_word(state: ObjectIdState) -> Option<&'static str> {
    match state {
        ObjectIdState::Gone => {
            Some("Argument should belong to the same JavaScript world as target object")
        }
        state => dead_handle_word(state),
    }
}

impl SessionActor {
    /// `SessionCommand::ReleaseObject`: a handle the page does not hold
    /// is refused, as in Chrome — nothing was there to let go.
    pub(super) async fn on_release_object(
        &mut self,
        object_id: String,
        parts: HandleParts,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        let Some(js) = self.page.inner.js.as_mut() else {
            let _ = reply.send(Err("page has no JS runtime".to_string()));
            return;
        };
        let state = handle_state_of(&parts, js);
        let _ = reply.send(match dead_handle_word(state) {
            Some(dead) => Err(dead.to_string()),
            None => {
                js.release_object(&object_id);
                Ok(())
            }
        });
    }
}

/// `returnByValue` — the engine half of what the CDP face's
/// `serialize_by_value` does: read the held object by value, let the
/// handle go unless the exception still names its slot, and leave the
/// outcome carrying the value instead of the handle. Errors stay
/// strings; the face maps them to protocol words.
fn settle_by_value(js: &mut JsRuntime, outcome: &mut EvalOutcome) -> Result<(), String> {
    let rejected = match &outcome.exception {
        Some(exception) if !exception.in_promise => return Ok(()),
        Some(_) => true,
        None => false,
    };
    let info = &mut outcome.info;
    match info.js_type.as_str() {
        "object" | "function" if info.subtype.as_deref() != Some("null") => {}
        "symbol" => {
            if rejected && let Some(id) = &info.object_id {
                js.release_object(id);
            }
            return Err("Object couldn't be returned by value".to_string());
        }
        _ => return Ok(()),
    }
    let Some(id) = info.object_id.clone() else {
        return Ok(());
    };
    let read = js.value_of(&id);
    if !rejected || read.is_err() {
        js.release_object(&id);
    }
    let value = read?;
    let js_type = info.js_type.clone();
    *info = RemoteObjectInfo {
        js_type,
        subtype: None,
        class_name: String::new(),
        description: String::new(),
        object_id: None,
        value: Some(value),
        unserializable_value: None,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round62_unserializable_value_validator_rejects_arbitrary_js() {
        for ok in [
            "NaN",
            "Infinity",
            "-Infinity",
            "-0",
            "0n",
            "42n",
            "-99999999999999999999n",
        ] {
            assert!(is_valid_unserializable_value(ok), "expected valid: {ok}");
        }
        let oversized_bigint = format!("{}n", "9".repeat(1025));
        for bad in [
            "",
            "bogus",
            "1 + 1",
            "globalThis.pwned = 1",
            "while(1){}",
            "+1n",
            "1.5n",
            "0x10n",
            &oversized_bigint,
        ] {
            assert!(
                !is_valid_unserializable_value(bad),
                "expected invalid: {bad}"
            );
        }
    }
}
