//! Remote-object evaluation: `evaluate` and `callFunctionOn`.
//!
//! All metadata inspection, exception shaping, `returnByValue` walks, iframe
//! binding swaps, argument building, and object-store operations run directly
//! through V8's Rust API (`remote_inspect`) with zero embedded JS wrappers.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use super::remote_inspect::{
    ByValueError, NativeExecOutcome, attach_thenable_native, call_function_native,
    eval_script_native, inspect_v8_exception, inspect_v8_meta, parse_unserializable_v8,
    v8_by_value, v8_local_to_json,
};
use super::{JsRuntime, RemoteObjectInfo, StackFrame};
use v8::Local;

const MAX_PENDING_PROMISE_SCRIPTS: usize = 512;

/// Context-scoped map from pinned Promise `objectId` -> compiled V8 `script_id`
/// for non-privileged remote evaluations/calls (`EvalInput::Script` / `CallOn`).
/// When `SessionActor::maybe_park_promise` subsequently attaches `ATTACH_AWAIT_FN`
/// (`awaitPromise: true`), `remote_eval.rs` activates that exact `script_id`
/// until the Promise settles (via native `v8::Promise::then2`) or times out.
#[derive(Default)]
struct PendingPromiseScripts {
    map: HashMap<String, i32>,
    fifo: VecDeque<String>,
    await_tokens: HashMap<u64, u64>,
}

struct PendingPromiseScriptsSlot(RefCell<PendingPromiseScripts>);

fn record_pending_promise_script(scope: &mut v8::PinScope<'_, '_>, oid: &str, script_id: i32) {
    let ctx = scope.get_current_context();
    let slot = if let Some(s) = ctx.get_slot::<PendingPromiseScriptsSlot>() {
        s
    } else {
        let s = Rc::new(PendingPromiseScriptsSlot(RefCell::new(
            PendingPromiseScripts::default(),
        )));
        ctx.set_slot::<PendingPromiseScriptsSlot>(s.clone());
        s
    };
    let mut st = slot.0.borrow_mut();
    while st.map.len() >= MAX_PENDING_PROMISE_SCRIPTS {
        let Some(oldest) = st.fifo.pop_front() else {
            break;
        };
        st.map.remove(&oldest);
    }
    let key = oid.to_string();
    if st.map.insert(key.clone(), script_id).is_none() {
        st.fifo.push_back(key);
    }
}

fn take_pending_promise_script(scope: &mut v8::PinScope<'_, '_>, oid: &str) -> Option<i32> {
    let ctx = scope.get_current_context();
    let slot = ctx.get_slot::<PendingPromiseScriptsSlot>()?;
    let mut st = slot.0.borrow_mut();
    let sid = st.map.remove(oid);
    if sid.is_some() {
        st.fifo.retain(|k| k != oid);
    }
    sid
}

fn forget_pending_promise_script(scope: &mut v8::PinScope<'_, '_>, oid: &str) {
    let _ = take_pending_promise_script(scope, oid);
}

fn record_await_codegen_token(scope: &mut v8::PinScope<'_, '_>, await_id: u64, token: u64) {
    let ctx = scope.get_current_context();
    let slot = if let Some(s) = ctx.get_slot::<PendingPromiseScriptsSlot>() {
        s
    } else {
        let s = Rc::new(PendingPromiseScriptsSlot(RefCell::new(
            PendingPromiseScripts::default(),
        )));
        ctx.set_slot::<PendingPromiseScriptsSlot>(s.clone());
        s
    };
    let mut st = slot.0.borrow_mut();
    if st.await_tokens.len() >= MAX_PENDING_PROMISE_SCRIPTS {
        st.await_tokens.clear();
    }
    st.await_tokens.insert(await_id, token);
}

fn release_await_codegen_token(scope: &mut v8::PinScope<'_, '_>, await_id: u64) {
    let ctx = scope.get_current_context();
    let token = ctx
        .get_slot::<PendingPromiseScriptsSlot>()
        .and_then(|s| s.0.borrow_mut().await_tokens.remove(&await_id));
    if let Some(tok) = token {
        diting_runtime::hooks::release_bidi_codegen_token(scope, tok);
    }
}

fn parse_pa_table_delete_id(expr: &str) -> Option<u64> {
    let rest = expr
        .split_once("delete globalThis.__diting_cdp.paTable[")
        .or_else(|| expr.split_once("delete m["))?
        .1;
    let digits = rest.split_once(']')?.0.trim();
    digits.parse::<u64>().ok()
}

fn cb_release_bidi_codegen_token(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    rv: v8::ReturnValue,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        if let Some(n) = args.data().number_value(scope)
            && n.is_finite()
            && n >= 1.0
        {
            diting_runtime::hooks::release_bidi_codegen_token(scope, n as u64);
        }
    });
}

fn attach_promise_codegen_release(
    scope: &mut v8::PinScope<'_, '_>,
    promise: Local<'_, v8::Promise>,
    script_id: i32,
    await_id: Option<u64>,
) {
    if promise.state() != v8::PromiseState::Pending {
        return;
    }
    let token = diting_runtime::hooks::register_bidi_codegen_token(
        scope,
        script_id,
        std::time::Duration::from_secs(300),
    );
    if let Some(aid) = await_id {
        record_await_codegen_token(scope, aid, token);
    }
    let tok_val: Local<v8::Value> = v8::Number::new(scope, token as f64).into();
    let Some(on_settled) = v8::Function::builder(cb_release_bidi_codegen_token)
        .data(tok_val)
        .build(scope)
    else {
        diting_runtime::hooks::release_bidi_codegen_token(scope, token);
        return;
    };
    if promise.then2(scope, on_settled, on_settled).is_none() {
        diting_runtime::hooks::release_bidi_codegen_token(scope, token);
    }
}

/// Budget for awaiting a script's promise before declaring an eval timeout.
/// The session eval face exposes this per-call (`timeout_ms`); callers that
/// do slow page-side work (uploads through the page's own fetch) pass a
/// larger budget instead of hitting a silent-null (0.4.1 taobao report).
pub const DEFAULT_AWAIT_BUDGET_MS: u64 = 5000;

/// Cap on simultaneously pinned CDP/remote object handles per realm so
/// long-lived sessions never accumulate unbounded V8 GC roots.
pub const MAX_HELD_REMOTE_OBJECTS: usize = 4096;

/// V8's answer to an `unserializableValue` of a call argument that will not
/// run as a script.
pub const BAD_CALL_ARGUMENT: &str = "Couldn't parse value object in call argument";

/// Chrome's answer to a `callFunctionOn` declaration that is no function
/// (`InjectedScript::callFunction`): the declaration is read — it may throw,
/// and that is an exception — and what it comes to is not called.
pub const NOT_A_FUNCTION: &str = "Given expression does not evaluate to a function";

/// Serials of the realms this process has built, one per runtime. A runtime
/// counts its objects from 1, and a page builds a new runtime for each of
/// its documents, so a number on its own comes round again.
static REALM_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn take_realm_serial() -> u64 {
    REALM_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Typed receiver target resolved from an optional `objectId` string without
/// ever splicing strings into JS source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ResolvedThis {
    /// Held remote-object slot key inside `globalThis.__diting_objects`.
    Held(String),
    /// Live DOM node id (`node-<n>`).
    NodeId(u64),
    /// Realm global object (`globalThis`).
    Global,
}

/// What an object id names, for a caller that takes ids from a wire
/// protocol ([`JsRuntime::object_state_of`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectIdState {
    /// Minted in this realm, and not released.
    Held,
    /// Not this engine's spelling of an id.
    Unparseable,
    /// This engine's spelling, of a realm that is gone: the page built a
    /// new runtime under it (a navigation).
    Gone,
    /// This realm's spelling, and nothing behind it: released, or a number
    /// this realm has not minted.
    Released,
}

/// Outcome of [`JsRuntime::evaluate_remote_outcome`] / callFunctionOn: the
/// remote object plus any thrown (or rejected) exception.
#[derive(Debug, Clone)]
pub struct EvalOutcome {
    /// What came back — the thrown value too, when something was thrown,
    /// shown as a result is.
    pub info: RemoteObjectInfo,
    pub exception: Option<ExceptionInfo>,
}

/// How the text of an evaluate is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalInput {
    /// As Chrome takes it: a script, and nothing forgiven of it — a bare
    /// `{…}` is a block or a labeled statement, a top-level `return` is a
    /// syntax error, and positions count from its first character, white
    /// space included.
    Script,
    /// As the HTTP and flow faces take it: a bare `{…}` is an object
    /// literal, and a script with a top-level `return` is run as a function
    /// body.
    Forgiving,
}

/// What was thrown, besides the value itself — that is
/// [`EvalOutcome::info`].
#[derive(Debug, Clone)]
pub struct ExceptionInfo {
    /// Whether a promise was rejected with the value, rather than a script
    /// throwing it.
    pub in_promise: bool,
    /// The message line of the value, `Error: boom`; nothing when it has
    /// none. The frames of an Error's stack are in the value's description.
    pub description: String,
    /// The page's own frames of the Error's stack, innermost first.
    pub frames: Vec<StackFrame>,
    /// Whether the value is an `Error` — as Chrome counts one for a
    /// message: a `DOMException` is not.
    pub is_error: bool,
}

impl ExceptionInfo {
    /// "Uncaught", or "Uncaught (in promise)" for a rejection.
    pub fn text(&self) -> &'static str {
        if self.in_promise {
            "Uncaught (in promise)"
        } else {
            "Uncaught"
        }
    }

    /// The frame the error was made in, when a page's was on the stack: the
    /// innermost with a position — a builtin has none.
    pub fn own_frame(&self) -> Option<&StackFrame> {
        self.frames.iter().find(|frame| frame.line > 0)
    }
}

pub(super) fn get_obj_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name)?;
    obj.get(scope, k.into())
}

fn set_obj_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if let Some(k) = v8::String::new(scope, name) {
        let _ = obj.set(scope, k.into(), val);
    }
}

fn del_obj_prop(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, name: &str) {
    if let Some(k) = v8::String::new(scope, name) {
        let _ = obj.delete(scope, k.into());
    }
}

pub(super) fn get_or_create_objects_table<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    if let Some(obj) = diting_webidl::global_priv_get(scope, global, b"diting#g:objects")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(obj);
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let table = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
    diting_webidl::global_priv_set(scope, global, b"diting#g:objects", table.into());
    Some(table)
}

/// Compile and execute `expression` directly as a top-level V8 `Script`
/// (bypassing page `window.eval` overrides, creating real global lexical
/// `let`/`const`/`class` bindings and non-configurable `var` bindings, and
/// preserving `<eval-script>` line/column coordinates).
///
/// Returns the execution outcome, the compiled V8 `script_id` (for deferred
/// Promise parking in `SessionActor`), and an optional RAII guard when
/// `track_async_codegen` is true for direct `await_promise = true` callers.
fn eval_top_level_script_native(
    scope: &mut v8::PinScope<'_, '_>,
    expression: &str,
    track_async_codegen: bool,
) -> (
    NativeExecOutcome,
    Option<i32>,
    Option<diting_runtime::hooks::BidiCodegenScriptGuard>,
) {
    {
        v8::tc_scope!(let tc, scope);
        let global = tc.get_current_context().global(tc);
        if let Some(f) = get_obj_prop(tc, global, "_namedBoot")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = f.call(tc, global.into(), &[]);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let name =
        v8::String::new(scope, super::remote_object::EVAL_SCRIPT_ORIGIN).expect("origin name fits");
    let origin = v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        -1,
        None,
        false,
        false,
        false,
        None,
    );
    let mut compiled_sid: Option<i32> = None;
    let outcome = {
        v8::tc_scope!(let tc, scope);
        let Some(src) = v8::String::new(tc, expression) else {
            let u: Local<v8::Value> = v8::undefined(tc).into();
            return (NativeExecOutcome::Ok(v8::Global::new(tc, u)), None, None);
        };
        let compiled = v8::Script::compile(tc, src, Some(&origin));
        let res = compiled.and_then(|s| {
            compiled_sid = Some(s.script_id());
            s.run(tc)
        });
        match res {
            Some(val) => NativeExecOutcome::Ok(v8::Global::new(tc, val)),
            None => {
                if tc.has_terminated() {
                    NativeExecOutcome::Terminated
                } else {
                    let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    NativeExecOutcome::Thrown(v8::Global::new(tc, exc))
                }
            }
        }
    };
    let guard = if track_async_codegen && matches!(outcome, NativeExecOutcome::Ok(_)) {
        compiled_sid.map(|sid| diting_runtime::hooks::register_bidi_codegen_script_id(scope, sid))
    } else {
        None
    };
    (outcome, compiled_sid, guard)
}

/// Compile `({fn_decl})` natively, invoke it with `this_val` and `args`, and
/// return its compiled V8 `script_id` plus an optional RAII async-codegen guard.
fn call_function_native_with_async_codegen(
    scope: &mut v8::PinScope<'_, '_>,
    fn_decl: &str,
    this_val: Local<'_, v8::Value>,
    args: &[Local<'_, v8::Value>],
    track_async_codegen: bool,
) -> (
    NativeExecOutcome,
    Option<i32>,
    Option<diting_runtime::hooks::BidiCodegenScriptGuard>,
) {
    {
        v8::tc_scope!(let tc, scope);
        let global = tc.get_current_context().global(tc);
        if let Some(f) = get_obj_prop(tc, global, "_namedBoot")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = f.call(tc, global.into(), &[]);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let wrapped = format!("({fn_decl})");
    let name =
        v8::String::new(scope, super::remote_object::EVAL_SCRIPT_ORIGIN).expect("origin name fits");
    let origin = v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        -1,
        None,
        false,
        false,
        false,
        None,
    );
    let compiled_sid: Option<i32>;
    let outcome = {
        v8::tc_scope!(let tc, scope);
        let Some(src) = v8::String::new(tc, &wrapped) else {
            return (NativeExecOutcome::NotAFunction, None, None);
        };
        let Some(script) = v8::Script::compile(tc, src, Some(&origin)) else {
            if tc.has_terminated() {
                return (NativeExecOutcome::Terminated, None, None);
            }
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            return (
                NativeExecOutcome::Thrown(v8::Global::new(tc, exc)),
                None,
                None,
            );
        };
        compiled_sid = Some(script.script_id());
        let Some(val) = script.run(tc) else {
            if tc.has_terminated() {
                return (NativeExecOutcome::Terminated, None, None);
            }
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            return (
                NativeExecOutcome::Thrown(v8::Global::new(tc, exc)),
                None,
                None,
            );
        };
        let Ok(func) = Local::<v8::Function>::try_from(val) else {
            return (NativeExecOutcome::NotAFunction, None, None);
        };
        match func.call(tc, this_val, args) {
            Some(res) => NativeExecOutcome::Ok(v8::Global::new(tc, res)),
            None => {
                if tc.has_terminated() {
                    NativeExecOutcome::Terminated
                } else {
                    let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    NativeExecOutcome::Thrown(v8::Global::new(tc, exc))
                }
            }
        }
    };
    let guard = if track_async_codegen && matches!(outcome, NativeExecOutcome::Ok(_)) {
        compiled_sid.map(|sid| diting_runtime::hooks::register_bidi_codegen_script_id(scope, sid))
    } else {
        None
    };
    (outcome, compiled_sid, guard)
}

fn format_watchdog_duration(d: std::time::Duration) -> String {
    if d < std::time::Duration::from_secs(1) {
        format!("{}ms", d.as_millis())
    } else {
        format!("{}s", d.as_secs())
    }
}

impl JsRuntime {
    pub async fn evaluate_remote(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
    ) -> Result<RemoteObjectInfo, String> {
        match self
            .evaluate_remote_outcome(
                expression,
                return_by_value,
                await_promise,
                DEFAULT_AWAIT_BUDGET_MS,
                None,
                EvalInput::Forgiving,
            )
            .await?
        {
            EvalOutcome {
                info,
                exception: None,
            } => Ok(info),
            EvalOutcome {
                exception: Some(exc),
                ..
            } => {
                if await_promise {
                    Err(format!("Promise rejected: {}", exc.description))
                } else {
                    Ok(Self::undefined_info())
                }
            }
        }
    }

    /// Like [`evaluate_remote`], but a thrown/rejected expression comes back
    /// as an `EvalOutcome` carrying the exception instead of being collapsed
    /// into `Err("Promise rejected: …")` (await) or `undefined` (sync).
    pub async fn evaluate_remote_outcome(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        input: EvalInput,
    ) -> Result<EvalOutcome, String> {
        self.evaluate_remote_outcome_inner(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            input,
            false,
            false,
        )
        .await
    }

    /// Like [`evaluate_remote_outcome`], honoring an explicit caller-supplied
    /// `await_budget_ms` for the synchronous V8 watchdog down to 50ms instead
    /// of enforcing the default 10s floor.
    pub async fn evaluate_remote_outcome_strict(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        input: EvalInput,
    ) -> Result<EvalOutcome, String> {
        self.evaluate_remote_outcome_inner(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            input,
            false,
            true,
        )
        .await
    }

    /// Host-privileged variant of [`evaluate_remote_outcome`] for trusted
    /// internal CDP/MCP bridge scripts only (never user-supplied expressions).
    pub async fn evaluate_remote_outcome_privileged(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        input: EvalInput,
    ) -> Result<EvalOutcome, String> {
        self.evaluate_remote_outcome_inner(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            input,
            true,
            false,
        )
        .await
    }

    /// Host-privileged twin of [`evaluate_remote_outcome_strict`].
    pub async fn evaluate_remote_outcome_privileged_strict(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        input: EvalInput,
    ) -> Result<EvalOutcome, String> {
        self.evaluate_remote_outcome_inner(
            expression,
            return_by_value,
            await_promise,
            await_budget_ms,
            frame_nid,
            input,
            true,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_remote_outcome_inner(
        &mut self,
        expression: &str,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        frame_nid: Option<u32>,
        input: EvalInput,
        privileged: bool,
        strict_watchdog: bool,
    ) -> Result<EvalOutcome, String> {
        if privileged
            && frame_nid.is_none()
            && let Some(aid) = parse_pa_table_delete_id(expression)
        {
            self.runtime.with_scope(|scope| {
                release_await_codegen_token(scope, aid);
            });
        }
        self.object_counter += 1;
        let oid = self.make_oid(self.object_counter);

        self.heal_before_entry();
        let wd_budget = if strict_watchdog {
            Self::eval_watchdog_duration_explicit(await_budget_ms)
        } else {
            Self::eval_watchdog_duration(await_budget_ms)
        };
        let eval_wd = self.arm_watchdog(wd_budget);
        let track_async = await_promise && input == EvalInput::Script;
        let exec_res: Result<
            (
                NativeExecOutcome,
                Option<i32>,
                Option<diting_runtime::hooks::BidiCodegenScriptGuard>,
            ),
            String,
        > = self.runtime.with_active_scope(|scope| {
            let run_in_target = |scope: &mut v8::PinScope<'_, '_>| match frame_nid {
                None => Ok(if input == EvalInput::Script {
                    eval_top_level_script_native(scope, expression, track_async)
                } else {
                    (eval_script_native(scope, expression, input), None, None)
                }),
                Some(nid) => {
                    let Some(nid_i) = i32::try_from(nid).ok() else {
                        return Err(format!(
                            "frame eval: iframe nid={nid} content not ready (detached or cross-origin)"
                        ));
                    };
                    diting_webidl::with_iframe_child_context(scope, nid_i, |cscope| {
                        if input == EvalInput::Script {
                            eval_top_level_script_native(cscope, expression, track_async)
                        } else {
                            (eval_script_native(cscope, expression, input), None, None)
                        }
                    })
                    .ok_or_else(|| {
                        format!(
                            "frame eval: iframe nid={nid} content not ready (detached or cross-origin)"
                        )
                    })
                }
            };
            let run_with_priv = |scope: &mut v8::PinScope<'_, '_>| {
                if privileged {
                    diting_runtime::vm::with_cdp_bridge_privileged(|| run_in_target(scope))
                } else {
                    diting_runtime::vm::without_cdp_bridge_privileged(|| run_in_target(scope))
                }
            };
            if input == EvalInput::Script {
                // Match Chromium V8RuntimeAgentImpl::evaluate: CDP/BiDi
                // top-level script evaluations bypass the host page's
                // `'unsafe-eval'` CSP gate, while `EvalInput::Forgiving`
                // (`SessionCommand::Eval`) keeps full CSP enforcement.
                diting_runtime::vm::with_internal_codegen_allowed(scope, run_with_priv)
            } else {
                run_with_priv(scope)
            }
        });
        let eval_fired = self.disarm_watchdog(eval_wd);
        let (exec, compiled_sid, _async_codegen_guard) = exec_res?;
        if self.runtime.take_cdp_terminated() {
            self.runtime.revive();
            return Err("Execution was terminated".to_string());
        }
        if eval_fired || matches!(exec, NativeExecOutcome::Terminated) {
            let dur_label = format_watchdog_duration(wd_budget);
            let preview: String = expression.chars().take(80).collect();
            tracing::warn!(
                "eval terminated by watchdog (ran >{}): '{}'",
                dur_label,
                preview
            );
            return Err(format!(
                "eval timed out: script ran longer than {dur_label}"
            ));
        }

        let val_global = match exec {
            NativeExecOutcome::Ok(v) => v,
            NativeExecOutcome::Thrown(exc) => {
                return Ok(self.finalize_exception(&oid, exc, false));
            }
            NativeExecOutcome::NotAFunction | NativeExecOutcome::Terminated => {
                return Err("Execution was terminated".to_string());
            }
        };

        let outcome = self
            .settle_and_finalize(
                &oid,
                val_global,
                return_by_value,
                await_promise,
                await_budget_ms,
                expression,
                false,
            )
            .await?;
        if !await_promise
            && !privileged
            && input == EvalInput::Script
            && frame_nid.is_none()
            && outcome.exception.is_none()
            && outcome.info.subtype.as_deref() == Some("promise")
            && let (Some(pinned_oid), Some(sid)) = (outcome.info.object_id.as_deref(), compiled_sid)
        {
            let oid_owned = pinned_oid.to_string();
            self.runtime.with_scope(|scope| {
                record_pending_promise_script(scope, &oid_owned, sid);
            });
        }
        Ok(outcome)
    }

    /// Resolve a potentially-thenable V8 result (when `await_promise` is set),
    /// inspect metadata/exception natively in Rust, and pin handle-worthy
    /// results into `globalThis.__diting_objects`.
    #[allow(clippy::too_many_arguments)]
    async fn settle_and_finalize(
        &mut self,
        oid: &str,
        val_global: v8::Global<v8::Value>,
        return_by_value: bool,
        await_promise: bool,
        await_budget_ms: u64,
        label: &str,
        is_call_fn: bool,
    ) -> Result<EvalOutcome, String> {
        let final_val = if await_promise {
            let attach = self.runtime.with_scope(|scope| {
                let local = Local::new(scope, &val_global);
                attach_thenable_native(scope, local)
            });
            match attach {
                Err(exc) => return Ok(self.finalize_exception(oid, exc, true)),
                Ok(None) => val_global,
                Ok(Some(box_arr)) => {
                    let t0 = std::time::Instant::now();
                    let settled = self
                        .resolve_promises_until(
                            |rt| {
                                rt.runtime.with_scope(|s| {
                                    let arr = Local::new(s, &box_arr);
                                    arr.get_index(s, 0)
                                        .and_then(|v| v.int32_value(s))
                                        .unwrap_or(0)
                                        != 0
                                })
                            },
                            await_budget_ms,
                        )
                        .await;
                    if !settled {
                        let preview: String = label.chars().take(80).collect();
                        if !is_call_fn {
                            tracing::warn!(
                                "eval await exceeded {}ms budget (still pending): '{}'",
                                await_budget_ms,
                                preview
                            );
                        }
                        let what = if is_call_fn {
                            "callFunctionOn"
                        } else {
                            "expression"
                        };
                        let who = if is_call_fn { "function" } else { "script" };
                        return Err(format!(
                            "EVAL_TIMEOUT: {what} did not settle within {await_budget_ms}ms — the {who} may still be running; verify side effects before retry"
                        ));
                    }
                    let dt = t0.elapsed();
                    if !is_call_fn && dt > std::time::Duration::from_secs(1) {
                        let preview: String = label
                            .chars()
                            .take(200)
                            .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
                            .collect();
                        tracing::debug!(
                            "Runtime.evaluate awaitPromise took {}ms; expr={}",
                            dt.as_millis(),
                            preview,
                        );
                    }
                    let (state, settled_val) = self.runtime.with_scope(|s| {
                        let arr = Local::new(s, &box_arr);
                        let st = arr
                            .get_index(s, 0)
                            .and_then(|v| v.int32_value(s))
                            .unwrap_or(0);
                        let v = arr
                            .get_index(s, 1)
                            .unwrap_or_else(|| v8::undefined(s).into());
                        (st, v8::Global::new(s, v))
                    });
                    if state == 2 {
                        return Ok(self.finalize_exception(oid, settled_val, true));
                    }
                    settled_val
                }
            }
        } else {
            val_global
        };

        let info = self.runtime.with_scope(|scope| {
            let local = Local::new(scope, &final_val);
            if return_by_value {
                if local.is_undefined() {
                    Self::undefined_info()
                } else {
                    let json = v8_local_to_json(scope, local);
                    Self::info_from_json(&json)
                }
            } else {
                inspect_v8_meta(scope, local, Some(oid.to_string()))
            }
        });
        if info.object_id.is_some() {
            self.pin_held_object(oid, final_val);
        }
        Ok(EvalOutcome {
            info,
            exception: None,
        })
    }

    fn finalize_exception(
        &mut self,
        oid: &str,
        exc_global: v8::Global<v8::Value>,
        in_promise: bool,
    ) -> EvalOutcome {
        let outcome = self.runtime.with_scope(|scope| {
            let local = Local::new(scope, &exc_global);
            inspect_v8_exception(scope, local, in_promise, Some(oid.to_string()))
        });
        if outcome.info.object_id.is_some() {
            self.pin_held_object(oid, exc_global);
        }
        outcome
    }

    /// Pin a handle-worthy V8 value into `globalThis.__diting_objects[oid]`
    /// and record it in the bounded FIFO eviction store.
    fn pin_held_object(&mut self, oid: &str, val: v8::Global<v8::Value>) {
        let mut evicted = Vec::new();
        while self.object_store.len() >= MAX_HELD_REMOTE_OBJECTS {
            let Some(oldest) = self.object_store_fifo.pop_front() else {
                break;
            };
            if self.object_store.remove(&oldest).is_some() {
                evicted.push(oldest);
            }
        }
        let id_owned = oid.to_string();
        if self
            .object_store
            .insert(id_owned.clone(), id_owned.clone())
            .is_none()
        {
            self.object_store_fifo.push_back(id_owned);
        }
        self.runtime.with_scope(|scope| {
            if let Some(table) = get_or_create_objects_table(scope) {
                for old in &evicted {
                    del_obj_prop(scope, table, old);
                }
                let local = Local::new(scope, &val);
                set_obj_prop(scope, table, oid, local);
            }
        });
    }

    #[cfg_attr(not(test), allow(dead_code))] // production uses evaluate_remote*; tests exercise callFunctionOn
    pub async fn call_function_on_remote(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
    ) -> Result<RemoteObjectInfo, String> {
        match self
            .call_function_on_remote_outcome(
                function_declaration,
                object_id,
                arguments,
                return_by_value,
                await_promise,
                None,
            )
            .await?
        {
            EvalOutcome {
                info,
                exception: None,
            } => Ok(info),
            EvalOutcome {
                exception: Some(exc),
                ..
            } => {
                if await_promise {
                    Err(format!("Promise rejected: {}", exc.description))
                } else {
                    Ok(Self::undefined_info())
                }
            }
        }
    }

    /// Like [`call_function_on_remote`], but a throwing/rejecting function is
    /// reported as an `EvalOutcome` exception instead of being collapsed into
    /// `Err("Promise rejected: …")` or a bare `undefined`.
    pub async fn call_function_on_remote_outcome(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
        frame_nid: Option<u32>,
    ) -> Result<EvalOutcome, String> {
        self.call_function_on_remote_outcome_inner(
            function_declaration,
            object_id,
            arguments,
            return_by_value,
            await_promise,
            frame_nid,
            false,
            None,
        )
        .await
    }

    /// Like [`call_function_on_remote_outcome`] with an optional explicit
    /// synchronous watchdog timeout (`Some(ms)` uses the 50ms-floor explicit budget).
    #[allow(clippy::too_many_arguments)]
    pub async fn call_function_on_remote_outcome_with_timeout(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
        frame_nid: Option<u32>,
        timeout_ms: Option<u64>,
    ) -> Result<EvalOutcome, String> {
        self.call_function_on_remote_outcome_inner(
            function_declaration,
            object_id,
            arguments,
            return_by_value,
            await_promise,
            frame_nid,
            false,
            timeout_ms,
        )
        .await
    }

    /// Host-privileged variant of [`call_function_on_remote_outcome`] for
    /// trusted internal CDP bridge scripts only (never user-supplied functions).
    pub async fn call_function_on_remote_outcome_privileged(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
        frame_nid: Option<u32>,
    ) -> Result<EvalOutcome, String> {
        self.call_function_on_remote_outcome_inner(
            function_declaration,
            object_id,
            arguments,
            return_by_value,
            await_promise,
            frame_nid,
            true,
            None,
        )
        .await
    }

    /// Host-privileged twin of [`call_function_on_remote_outcome_with_timeout`].
    #[allow(clippy::too_many_arguments)]
    pub async fn call_function_on_remote_outcome_privileged_with_timeout(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
        frame_nid: Option<u32>,
        timeout_ms: Option<u64>,
    ) -> Result<EvalOutcome, String> {
        self.call_function_on_remote_outcome_inner(
            function_declaration,
            object_id,
            arguments,
            return_by_value,
            await_promise,
            frame_nid,
            true,
            timeout_ms,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_function_on_remote_outcome_inner(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
        await_promise: bool,
        frame_nid: Option<u32>,
        privileged: bool,
        explicit_timeout_ms: Option<u64>,
    ) -> Result<EvalOutcome, String> {
        let resolved_this = self.resolve_this(object_id);
        let arg_globals = self.build_args_native(arguments)?;

        self.object_counter += 1;
        let oid = self.make_oid(self.object_counter);

        self.heal_before_entry();
        let wd_budget = match explicit_timeout_ms {
            Some(ms) => Self::eval_watchdog_duration_explicit(ms),
            None => Self::eval_watchdog_duration(DEFAULT_AWAIT_BUDGET_MS),
        };
        let is_attach_await =
            privileged && frame_nid.is_none() && function_declaration.contains("paTable");
        let await_id_arg = if is_attach_await {
            arguments
                .first()
                .and_then(|a| a.get("value"))
                .and_then(|v| v.as_u64())
        } else {
            None
        };
        let call_wd = self.arm_watchdog(wd_budget);
        let exec_res: Result<
            (
                NativeExecOutcome,
                Option<i32>,
                Option<diting_runtime::hooks::BidiCodegenScriptGuard>,
            ),
            String,
        > = self.runtime.with_active_scope(|scope| {
            // Match Chromium V8RuntimeAgentImpl::callFunctionOn: CDP/WebDriver
            // remote function calls (e.g. Playwright UtilityScript.evaluate)
            // bypass the host page's `unsafe-eval` CSP gate.
            diting_runtime::vm::with_internal_codegen_allowed(scope, |scope| {
                let global = scope.get_current_context().global(scope);
                let explicit_this: Option<Local<v8::Value>> = match &resolved_this {
                    ResolvedThis::Held(key) => {
                        get_or_create_objects_table(scope).and_then(|t| get_obj_prop(scope, t, key))
                    }
                    ResolvedThis::NodeId(nid) => {
                        v8::tc_scope!(let tc, scope);
                        let res = get_obj_prop(tc, global, "_cacheLive")
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            .and_then(|f| {
                                let n = v8::Number::new(tc, *nid as f64);
                                f.call(tc, global.into(), &[n.into()])
                            });
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                            Some(v8::null(tc).into())
                        } else {
                            Some(res.unwrap_or_else(|| v8::null(tc).into()))
                        }
                    }
                    ResolvedThis::Global => None,
                };
                let run = || match frame_nid {
                    None => {
                        let this_val = explicit_this.unwrap_or_else(|| global.into());
                        let local_args: Vec<Local<v8::Value>> =
                            arg_globals.iter().map(|g| Local::new(scope, g)).collect();
                        if !privileged || await_promise {
                            Ok(call_function_native_with_async_codegen(
                                scope,
                                function_declaration,
                                this_val,
                                &local_args,
                                await_promise,
                            ))
                        } else {
                            let res = call_function_native(
                                scope,
                                function_declaration,
                                this_val,
                                &local_args,
                            );
                            // If SessionActor just parked a Promise returned by a
                            // remote eval/call (`ATTACH_AWAIT_FN`), activate its
                            // compiled `script_id` until native `Promise::then2`
                            // settles or `paTable[await_id]` is deleted on timeout.
                            if is_attach_await
                                && matches!(res, NativeExecOutcome::Ok(_))
                                && let ResolvedThis::Held(ref held_oid) = resolved_this
                                && let Some(sid) = take_pending_promise_script(scope, held_oid)
                                && let Ok(promise) = Local::<v8::Promise>::try_from(this_val)
                            {
                                attach_promise_codegen_release(scope, promise, sid, await_id_arg);
                            }
                            Ok((res, None, None))
                        }
                    }
                    Some(nid) => {
                        let Some(nid_i) = i32::try_from(nid).ok() else {
                            return Err(format!(
                                "frame callFunctionOn: iframe nid={nid} content not ready (detached or cross-origin)"
                            ));
                        };
                        diting_webidl::with_iframe_child_context(scope, nid_i, |cscope| {
                            let child_global = cscope.get_current_context().global(cscope);
                            let this_val = explicit_this
                                .map(|v| Local::new(cscope, v))
                                .unwrap_or_else(|| child_global.into());
                            let local_args: Vec<Local<v8::Value>> =
                                arg_globals.iter().map(|g| Local::new(cscope, g)).collect();
                            if await_promise {
                                call_function_native_with_async_codegen(
                                    cscope,
                                    function_declaration,
                                    this_val,
                                    &local_args,
                                    true,
                                )
                            } else {
                                (
                                    call_function_native(
                                        cscope,
                                        function_declaration,
                                        this_val,
                                        &local_args,
                                    ),
                                    None,
                                    None,
                                )
                            }
                        })
                        .ok_or_else(|| {
                            format!(
                                "frame callFunctionOn: iframe nid={nid} content not ready (detached or cross-origin)"
                            )
                        })
                    }
                };
                if privileged {
                    diting_runtime::vm::with_cdp_bridge_privileged(run)
                } else {
                    diting_runtime::vm::without_cdp_bridge_privileged(run)
                }
            })
        });
        let call_fired = self.disarm_watchdog(call_wd);
        let (exec, compiled_sid, _async_codegen_guard) = exec_res?;
        if self.runtime.take_cdp_terminated() {
            self.runtime.revive();
            return Err("Execution was terminated".to_string());
        }
        if call_fired || matches!(exec, NativeExecOutcome::Terminated) {
            let dur_label = format_watchdog_duration(wd_budget);
            let preview: String = function_declaration.chars().take(80).collect();
            tracing::warn!(
                "callFunctionOn terminated by watchdog (ran >{}): '{}'",
                dur_label,
                preview
            );
            return Err(format!(
                "eval timed out: script ran longer than {dur_label}"
            ));
        }

        let val_global = match exec {
            NativeExecOutcome::Ok(v) => v,
            NativeExecOutcome::NotAFunction => return Err(NOT_A_FUNCTION.to_string()),
            NativeExecOutcome::Thrown(exc) => {
                return Ok(self.finalize_exception(&oid, exc, false));
            }
            NativeExecOutcome::Terminated => return Err("Execution was terminated".to_string()),
        };

        let outcome = self
            .settle_and_finalize(
                &oid,
                val_global,
                return_by_value,
                await_promise,
                explicit_timeout_ms.unwrap_or(DEFAULT_AWAIT_BUDGET_MS),
                function_declaration,
                true,
            )
            .await?;
        if !await_promise
            && !privileged
            && frame_nid.is_none()
            && outcome.exception.is_none()
            && outcome.info.subtype.as_deref() == Some("promise")
            && let (Some(pinned_oid), Some(sid)) = (outcome.info.object_id.as_deref(), compiled_sid)
        {
            let oid_owned = pinned_oid.to_string();
            self.runtime.with_scope(|scope| {
                record_pending_promise_script(scope, &oid_owned, sid);
            });
        }
        Ok(outcome)
    }

    #[cfg_attr(not(test), allow(dead_code))] // exercised via tests; CDP consumer pending
    pub async fn call_function_on(
        &mut self,
        function_declaration: &str,
        object_id: Option<&str>,
        arguments: &[serde_json::Value],
        return_by_value: bool,
    ) -> Result<RemoteObjectInfo, String> {
        self.call_function_on_remote(
            function_declaration,
            object_id,
            arguments,
            return_by_value,
            false,
        )
        .await
    }

    #[cfg_attr(not(test), allow(dead_code))] // tests: release_object_with_adversarial_id_is_inert
    pub fn release_object(&mut self, object_id: &str) {
        let object_id = Self::id_key(object_id);
        if self.object_store.remove(object_id).is_some() {
            self.object_store_fifo.retain(|k| k != object_id);
            let oid = object_id.to_string();
            self.runtime.with_scope(|scope| {
                forget_pending_promise_script(scope, &oid);
                if let Some(table) = get_or_create_objects_table(scope) {
                    del_obj_prop(scope, table, &oid);
                }
            });
        }
    }

    /// An id as the engine spells it. Chrome's number reader steps over the
    /// blanks before an id and stops at the first one after it.
    pub(super) fn id_key(object_id: &str) -> &str {
        object_id.trim_start()
    }

    /// The value of a held object the way `returnByValue` brings one back
    /// in Chrome — walked natively in Rust via V8 C++ APIs.
    pub fn value_of(&mut self, object_id: &str) -> Result<serde_json::Value, String> {
        let object_id = Self::id_key(object_id);
        let oid = object_id.to_string();
        let res = self.runtime.with_scope(|scope| {
            let Some(table) = get_or_create_objects_table(scope) else {
                return Err(ByValueError::NotHeld);
            };
            let Some(val) = get_obj_prop(scope, table, &oid) else {
                return Err(ByValueError::NotHeld);
            };
            v8_by_value(scope, val)
        });
        match res {
            Ok(v) => Ok(v),
            Err(ByValueError::Ring) => Err("Object reference chain is too long".into()),
            Err(ByValueError::Plain) => Err("Object couldn't be returned by value".into()),
            Err(ByValueError::Throw) => Err("Internal error".into()),
            Err(ByValueError::NotHeld) => Err(format!("object {object_id} is not held")),
        }
    }

    /// Which realm this runtime is, as its handle ids say.
    pub fn realm_id(&self) -> i64 {
        self.realm as i64
    }

    /// Which of the three an engine handle is ([`ObjectIdState`]).
    pub fn object_state_of(&mut self, realm: i64, number: i64) -> ObjectIdState {
        if realm != self.realm as i64 {
            return ObjectIdState::Gone;
        }
        if self.held_in_page(&Self::oid(realm, number)) {
            ObjectIdState::Held
        } else {
            ObjectIdState::Released
        }
    }

    /// The store has the id, and the page's own table still has its object.
    fn held_in_page(&mut self, object_id: &str) -> bool {
        if !self.object_store.contains_key(object_id) {
            return false;
        }
        let oid = object_id.to_string();
        self.runtime.with_scope(|scope| {
            let Some(table) = get_or_create_objects_table(scope) else {
                return false;
            };
            let Some(key) = v8::String::new(scope, &oid) else {
                return false;
            };
            table.has(scope, key.into()).unwrap_or(false)
        })
    }

    fn make_oid(&self, counter: u64) -> String {
        Self::oid(self.realm as i64, counter as i64)
    }

    fn oid(realm: i64, counter: i64) -> String {
        format!("{{\"injectedScriptId\":{realm},\"id\":{counter}}}")
    }

    pub(super) fn resolve_this(&self, object_id: Option<&str>) -> ResolvedThis {
        match object_id.map(Self::id_key) {
            Some(oid) => {
                if self.object_store.contains_key(oid) {
                    ResolvedThis::Held(oid.to_string())
                } else if let Some(nid) = oid
                    .strip_prefix("node-")
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    ResolvedThis::NodeId(nid)
                } else {
                    ResolvedThis::Global
                }
            }
            None => ResolvedThis::Global,
        }
    }

    /// Resolve `Runtime.callFunctionOn` arguments natively into V8 handles.
    fn build_args_native(
        &mut self,
        arguments: &[serde_json::Value],
    ) -> Result<Vec<v8::Global<v8::Value>>, String> {
        let mut out = Vec::with_capacity(arguments.len());
        let held_keys: Vec<Option<String>> = arguments
            .iter()
            .map(|arg| {
                arg.get("objectId")
                    .and_then(|v| v.as_str())
                    .map(Self::id_key)
                    .filter(|oid| self.object_store.contains_key(*oid))
                    .map(ToString::to_string)
            })
            .collect();

        self.runtime.with_scope(|scope| {
            let table = get_or_create_objects_table(scope);
            for (arg, held_oid) in arguments.iter().zip(held_keys.iter()) {
                let val: Local<v8::Value> = if arg
                    .get("objectId")
                    .and_then(|v| v.as_str())
                    .is_some()
                {
                    if let (Some(tbl), Some(oid)) = (table, held_oid.as_deref()) {
                        get_obj_prop(scope, tbl, oid).unwrap_or_else(|| v8::undefined(scope).into())
                    } else {
                        v8::undefined(scope).into()
                    }
                } else if let Some(value) = arg.get("value") {
                    let json_str =
                        serde_json::to_string(value).unwrap_or_else(|_| "null".to_string());
                    let Some(s) = v8::String::new(scope, &json_str) else {
                        return Err(BAD_CALL_ARGUMENT.to_string());
                    };
                    v8::json::parse(scope, s).unwrap_or_else(|| v8::undefined(scope).into())
                } else if let Some(text) = arg.get("unserializableValue").and_then(|v| v.as_str()) {
                    parse_unserializable_v8(scope, text)
                        .ok_or_else(|| BAD_CALL_ARGUMENT.to_string())?
                } else {
                    v8::undefined(scope).into()
                };
                out.push(v8::Global::new(scope, val));
            }
            Ok(out)
        })
    }
}
