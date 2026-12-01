//! `Runtime.*` / `Input.*` / `DOM.*` on the page isolate, and the sort for
//! every other page-level command the bridge forwards (those live in
//! `emulation`). Object ids live in the realm's store (`evaluate_remote` /
//! `callFunctionOn`); a thrown script comes back as `exceptionDetails`,
//! not a protocol error. An `objectId` the page does not hold is `-32000`
//! in Chrome's word for what is wrong with it ([`dead_handle`]) — the
//! engine would run the call against the global object — and an engine
//! failure (a watchdog, an eval budget) is a protocol error, `-32000` or
//! `-32603`, never a result.
//!
//! `DOM.*` names a node by `objectId` or by `backendNodeId`. The engine has
//! no node inspector, so the bridge keeps its own numbers: a registry on
//! the page that `DOM.describeNode` numbers nodes from. The registry is
//! new with every document and the hub holds the counter, so the numbers
//! go on through a navigation: an old one names nothing in the next
//! document.
//! `nodeId` is the frontend's numbering, handed out by `DOM.getDocument`,
//! which the bridge does not answer — so a `nodeId` is a node not found.
//! What Chrome answers for a node it cannot find or lay out is answered
//! here in the same words.
//! - `DOM.describeNode` answers the node on its own: `depth` and `pierce`
//!   are taken and not read, so there is no `children` under it.
//!
//! The parameters are read the way Chrome reads them (`params`), and a
//! refusal carries the code Chrome gives it.
//!
//! Where this engine's answers differ from Chrome's:
//! - An object id is this engine's own spelling, not Chrome's
//!   `<script>.<context>.<object>`: an id carries its realm's serial and
//!   its number, and an id from a realm that is gone, a number that was
//!   never handed out or a handle that was released is Chrome's word for
//!   it. A client has no way to tell the three apart by looking — only by
//!   the answer it gets, which is Chrome's. The blank in front of an id is
//!   nothing and the one behind it makes it no id, as in Chrome.
//! - `Runtime.evaluate` reads `expression` as Chrome does, as a script:
//!   statements, then an expression — and `{"a": 1}` on its own is a
//!   `SyntaxError`. (The HTTP and flow faces of an eval take the forgiving
//!   text an object literal is.)
//! - The engine runs one realm: a command naming a context the page
//!   announced runs in the page's world, an isolated world's name
//!   not withstanding.
//! - `Runtime.evaluate` / `Runtime.callFunctionOn` answer objects without a
//!   preview (`generatePreview` is taken and not used), and a script has
//!   the bridge's own 30 s (`timeout` is not read). `throwOnSideEffect`
//!   and `includeCommandLineAPI` are refused when true: nothing checks a
//!   script or a call for side effects, and there is no command line API.
//!   What cannot matter here is read and let go: `disableBreaks` (no
//!   debugger to break on), `replMode` (a script either way),
//!   `allowUnsafeEvalBlockedByCSP` (nothing is blocked). Of
//!   `serializationOptions`, `idOnly` is what they answer anyway and `json`
//!   is `returnByValue`; `deep` is refused, nothing here builds a
//!   DeepSerializedValue, and `maxDimensionDepth` is not read.
//! - `Runtime.callFunctionOn` on a declaration that comes to no function
//!   is Chrome's word for it ("Given expression does not evaluate to a
//!   function"), and the declaration may throw first.
//! - `unserializableValue` in a call argument is what V8 makes of it
//!   (`InjectedScript::resolveCallArgument`): a script of its own, run
//!   before the call — a text that will not run is "Couldn't parse value
//!   object in call argument".
//!   - A stack is the page's own frames in Chrome's spelling — the scripts
//!     an eval ran, and a `callFunctionOn` declaration, are shown as the
//!     scripts of their own Chrome compiles them as; the engine's wrappers,
//!     event loop and DOM are left out. What is not Chrome's: a page's
//!     inline `<script>` is named `<script>`, not by the document's URL; an
//!     external script's frames keep their URL; code the page compiled
//!     itself by `eval` or `new Function` loses the `eval at` that says
//!     which line of what called it (V8 keeps no such position for a nested
//!     eval); an inline event handler's function is named as the engine
//!     compiled it (`HTMLButtonElement.eval (eval at _resolveInlineHandler
//!     (unknown source), …)`), where Chrome writes `HTMLButtonElement.onclick
//!     (url:L:C)`. `exceptionDetails` differs as `exception_details` says.
//! - `Input.*` is what the session's own interaction dispatches, by script:
//!   a mouse event is the pointer and mouse events on what the page has at
//!   that point. A key event puts its `text` in the focused field — no
//!   `keydown` or `keyup` is dispatched, so a key without text moves
//!   nothing and `keyUp` is an empty ok — except Ctrl/Meta+A, which
//!   selects the field.
use diting::diting_js::runtime::{EvalOutcome, ExceptionInfo, RemoteObjectInfo};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

use super::objects;
use super::session_msg;
use super::Failure;
use crate::session::{
    mouse_button_code, mouse_button_mask, mouse_down_js, mouse_move_js, mouse_up_js, send_command,
    CallOnRequest, HandleParts, SessionCommand, INPUT_HELPERS,
};

use super::params::{
    integer, invalid, invalid_params, kinds, number, optional_boolean, optional_integer,
    optional_number, optional_string, string, Kind,
};

/// Playwright's setContent matches `console.debug` only. `dialog` is a
/// session-console record, not a page console API call.
pub(super) fn console_type(level: &str) -> Option<&'static str> {
    Some(match level {
        "dialog" => return None,
        "warn" | "warning" => "warning",
        "error" => "error",
        "debug" => "debug",
        "info" => "info",
        _ => "log",
    })
}

/// Fields `Runtime.evaluate` and `Runtime.callFunctionOn` both declare and
/// the bridge takes without reading.
const RUNTIME_UNREAD: &[(&str, Kind)] = &[
    ("objectGroup", Kind::Text),
    ("silent", Kind::Bool),
    ("generatePreview", Kind::Bool),
    ("userGesture", Kind::Bool),
];

/// Fields only `Runtime.evaluate` declares, and that cannot matter here.
/// The two of its sort that could — `includeCommandLineAPI`,
/// `throwOnSideEffect` — are read by [`no_such_flag`]. `callFunctionOn`
/// declares none of these, so there they are not read at all, as in Chrome.
const EVALUATE_UNREAD: &[(&str, Kind)] = &[
    ("disableBreaks", Kind::Bool),
    ("replMode", Kind::Bool),
    ("allowUnsafeEvalBlockedByCSP", Kind::Bool),
];

/// What `Runtime.evaluate` asks the engine for, already read off the
/// wire — the face's translation of the params into IR vocabulary.
pub(super) struct EvalArgs {
    pub script: String,
    pub await_promise: bool,
    pub return_by_value: bool,
}

/// `Runtime.evaluate`'s params, checked the way Chrome checks them —
/// everything up to the engine call, which is the session's
/// `EvalRemote` command now.
pub(super) fn eval_params(params: &Value) -> Result<EvalArgs, Failure> {
    const METHOD: &str = "Runtime.evaluate";
    let expression = string(params, "expression")?;
    kinds(params, RUNTIME_UNREAD)?;
    kinds(params, EVALUATE_UNREAD)?;
    kinds(params, &[("timeout", Kind::Number)])?;
    let return_by_value = by_value(METHOD, params)?;
    let await_promise = flag(params, "awaitPromise")?;
    let include_cli = flag(params, "includeCommandLineAPI")?;
    no_such_flag(
        METHOD,
        params,
        &[(
            "throwOnSideEffect",
            "nothing checks a script for side effects",
        )],
    )?;
    let context = optional_integer(params, "contextId")?;
    let unique = optional_string(params, "uniqueContextId")?;
    if context.is_some() && unique.is_some() {
        return Err(invalid(
            "contextId and uniqueContextId are mutually exclusive",
        ));
    }
    live_context(params, context, unique)?;
    let script = if include_cli {
        let expr_lit = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".into());
        format!(
            "(function(){{\
                var $ = function(s, el){{ return (el || document).querySelector(s); }};\
                var $$ = function(s, el){{ return Array.prototype.slice.call((el || document).querySelectorAll(s)); }};\
                var keys = Object.keys, values = Object.values;\
                return eval({expr_lit});\
            }})()"
        )
    } else {
        expression.to_string()
    };
    Ok(EvalArgs {
        script,
        await_promise,
        return_by_value,
    })
}

/// What `Runtime.callFunctionOn` asks the engine for, already read off
/// the wire — the face's translation into IR vocabulary, with every id
/// pre-read into [`HandleParts`] so the session thread never sees a
/// spelling.
pub(super) struct CallArgs {
    pub declaration: String,
    pub object_id: Option<String>,
    pub arguments: Vec<Value>,
    pub await_promise: bool,
    pub return_by_value: bool,
    pub receiver: Option<HandleParts>,
    pub arg_ids: Vec<Option<HandleParts>>,
}

/// `Runtime.callFunctionOn`'s params, checked the way Chrome checks
/// them — everything up to the engine call, which is the session's
/// `CallOn` command now.
pub(super) fn call_params(params: &Value) -> Result<CallArgs, Failure> {
    const METHOD: &str = "Runtime.callFunctionOn";
    let declaration = string(params, "functionDeclaration")?;
    let object_id = optional_string(params, "objectId")?;
    let arguments = arguments(params)?;
    kinds(params, RUNTIME_UNREAD)?;
    let return_by_value = by_value(METHOD, params)?;
    let await_promise = flag(params, "awaitPromise")?;
    no_such_flag(
        METHOD,
        params,
        &[(
            "throwOnSideEffect",
            "nothing checks a call for side effects",
        )],
    )?;
    let context = optional_integer(params, "executionContextId")?;
    let unique = optional_string(params, "uniqueContextId")?;
    match [object_id.is_some(), context.is_some(), unique.is_some()]
        .iter()
        .filter(|named| **named)
        .count()
    {
        0 => {
            return Err(invalid(
                "Either objectId or executionContextId or uniqueContextId must be specified",
            ))
        }
        // Chrome takes one of the three, never two.
        1 => {}
        _ => {
            return Err(invalid(
                "ObjectId, executionContextId and uniqueContextId must mutually exclude each other",
            ))
        }
    }
    live_context(params, context, unique)?;
    // Every id the call names, read once here — the session thread asks
    // the engine about the parts, never the spelling.
    let receiver = object_id.map(objects::handle_parts);
    let arg_ids = arguments
        .iter()
        .map(|argument| {
            argument
                .get("objectId")
                .and_then(Value::as_str)
                .map(objects::handle_parts)
        })
        .collect();
    Ok(CallArgs {
        declaration: declaration.to_string(),
        object_id: object_id.map(str::to_string),
        arguments,
        await_promise,
        return_by_value,
        receiver,
        arg_ids,
    })
}

/// The wire answer for an `EvalRemote`/`CallOn` outcome — what
/// `settled()` builds, with the by-value read already done on the
/// session thread. `pre_info` is the thrown value's info from before
/// that read, which is what `exceptionDetails` shows.
pub(super) fn eval_result(
    outcome: EvalOutcome,
    pre_info: Option<RemoteObjectInfo>,
) -> Result<Value, Failure> {
    let thrown = outcome.exception.as_ref().map(|_| {
        pre_info.map_or_else(|| remote_object(&outcome.info), |info| remote_object(&info))
    });
    Ok(outcome_result(outcome, thrown))
}

/// What the engine could not do, as Chrome says it. A value the engine
/// could not bring back comes in Chrome's own words, and the one Chrome
/// gives a code of its own is the getter that threw.
pub(super) fn engine_failure(err: String) -> Failure {
    match err.as_str() {
        "Internal error" => Failure::Internal(err),
        _ => Failure::from(err),
    }
}

/// A boolean flag as Chrome defaults it: false when left out.
fn flag(params: &Value, field: &str) -> Result<bool, Failure> {
    Ok(optional_boolean(params, field)?.unwrap_or(false))
}

/// The flags the engine has nothing behind, each with the reason: true is
/// refused — the call would have been made to mean something it cannot —
/// and false is what they do here.
pub(super) fn no_such_flag(
    method: &str,
    params: &Value,
    flags: &[(&str, &str)],
) -> Result<(), Failure> {
    for (field, why) in flags {
        if flag(params, field)? {
            return Err(Failure::from(format!(
                "{method}: {field} is not supported, {why}"
            )));
        }
    }
    Ok(())
}

/// `serializationOptions`: whether it asks for the value, when it is there
/// (Chrome 158, measured). The object is read whole first — a
/// `serializationOptions` without `serialization` is "Invalid parameters",
/// whatever else the call says. Then `idOnly` is what the bridge answers
/// anyway, `json` is `returnByValue` there; `deep` is refused, nothing here
/// builds a DeepSerializedValue. `maxDimensionDepth` is not read: the value
/// comes back whole.
fn serialization(method: &str, params: &Value) -> Result<Option<bool>, Failure> {
    let Some(options) = params.get("serializationOptions") else {
        return Ok(None);
    };
    if !options.is_object() {
        return Err(invalid_params());
    }
    if options
        .get("additionalParameters")
        .is_some_and(|more| !more.is_object())
    {
        return Err(invalid_params());
    }
    let name = options
        .get("serialization")
        .and_then(Value::as_str)
        .ok_or_else(invalid_params)?;
    match name {
        "idOnly" => Ok(Some(false)),
        "json" => Ok(Some(true)),
        "deep" => Err(Failure::from(format!(
            "{method}: serializationOptions.serialization 'deep' is not supported"
        ))),
        other => Err(invalid(&format!(
            "Unknown serializationOptions.serialization value {other}"
        ))),
    }
}

/// Whether the value is asked for: `serializationOptions` says when it is
/// there — `idOnly` is a handle, `returnByValue` or no — and else
/// `returnByValue` does. Both are read either way, as Chrome reads them.
fn by_value(method: &str, params: &Value) -> Result<bool, Failure> {
    let flag = flag(params, "returnByValue")?;
    Ok(serialization(method, params)?.unwrap_or(flag))
}

/// The contexts a command names have to be ones the page announced — the
/// bridge lists them under `__ditingContexts` before the command leaves it.
/// A context's `uniqueId` is its id spelled out, as the bridge announces it.
fn live_context(params: &Value, context: Option<i64>, unique: Option<&str>) -> Result<(), Failure> {
    if context.is_some_and(|named| !context_is_live(params, named)) {
        return Err(Failure::from("Cannot find context with specified id"));
    }
    if let Some(unique) = unique {
        let empty = Vec::new();
        let spelled = params
            .get("__ditingContexts")
            .and_then(Value::as_array)
            .unwrap_or(&empty)
            .iter()
            .filter_map(Value::as_i64)
            .any(|id| super::unique_id(id) == unique);
        if !spelled {
            return Err(invalid("invalid uniqueContextId"));
        }
    }
    Ok(())
}

/// Whether the page announced this context id.
fn context_is_live(params: &Value, context: i64) -> bool {
    let empty = Vec::new();
    params
        .get("__ditingContexts")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
        .iter()
        .any(|id| id.as_i64() == Some(context))
}

/// `arguments`: each one an object, carrying an `objectId` that is a string
/// and an `unserializableValue` that is a string.
fn arguments(params: &Value) -> Result<Vec<Value>, Failure> {
    let Some(list) = params.get("arguments") else {
        return Ok(Vec::new());
    };
    let list = list.as_array().ok_or_else(invalid_params)?;
    for argument in list {
        let Some(object) = argument.as_object() else {
            return Err(invalid_params());
        };
        // `value`, `objectId` and `unserializableValue` are the only keys an
        // argument may carry; anything else is not an argument at all.
        if !object
            .keys()
            .all(|key| matches!(key.as_str(), "value" | "objectId" | "unserializableValue"))
        {
            return Err(invalid_params());
        }
        if object.get("objectId").is_some_and(|id| !id.is_string())
            || argument
                .get("unserializableValue")
                .is_some_and(|value| !value.is_string())
        {
            return Err(invalid_params());
        }
    }
    Ok(list.clone())
}

/// `Runtime.releaseObject`'s params — the id and its pre-read parts for
/// the `ReleaseObject` IR command.
pub(super) fn release_params(params: &Value) -> Result<(String, HandleParts), Failure> {
    let id = string(params, "objectId")?;
    Ok((id.to_string(), objects::handle_parts(id)))
}

/// The mouse fields the bridge declares and does not read (`id` Chrome
/// does not read either).
const MOUSE_UNREAD: &[(&str, Kind)] = &[("timestamp", Kind::Number), ("pointerType", Kind::Text)];

fn mouse_event_script(params: &Value) -> Result<Option<String>, Failure> {
    let kind = string(params, "type")?;
    let x = number(params, "x")?;
    let y = number(params, "y")?;
    let button = optional_string(params, "button")?;
    let click_count = optional_integer(params, "clickCount")?;
    let buttons = optional_integer(params, "buttons")?;
    let modifiers = optional_integer(params, "modifiers")?;
    let deltas = (
        optional_number(params, "deltaX")?,
        optional_number(params, "deltaY")?,
    );
    let force = optional_number(params, "force")?;
    let pressure = optional_number(params, "tangentialPressure")?;
    let tilt = (
        optional_number(params, "tiltX")?,
        optional_number(params, "tiltY")?,
    );
    let twist = optional_integer(params, "twist")?;
    kinds(params, MOUSE_UNREAD)?;
    // In Chrome's order: the type, the button, then what the sort of event
    // needs.
    if !matches!(
        kind,
        "mousePressed" | "mouseReleased" | "mouseMoved" | "mouseWheel"
    ) {
        return Err(invalid(&format!("Unexpected event type '{kind}'")));
    }
    // Chrome's enum, and an empty button is none.
    if !matches!(
        button,
        None | Some("" | "none" | "left" | "middle" | "right" | "back" | "forward")
    ) {
        return Err(invalid("Invalid mouse button"));
    }
    let (dx, dy) = if kind == "mouseWheel" {
        let (Some(dx), Some(dy)) = (deltas.0, deltas.1) else {
            return Err(invalid(
                "'deltaX' and 'deltaY' are expected for mouseWheel event",
            ));
        };
        // What Chrome keeps a wheel delta to: a float's range.
        if [dx, dy]
            .iter()
            .any(|delta| !delta.is_finite() || delta.abs() > f32::MAX as f64)
        {
            return Err(invalid("Wheel deltas exceed the supported range"));
        }
        (dx, dy)
    } else {
        for (name, value, low, high, range) in [
            ("force", force, 0.0, 1.0, "[0,1]"),
            ("tangential_pressure", pressure, -1.0, 1.0, "[-1,1]"),
            ("tilt_x", tilt.0, -90.0, 90.0, "[-90,90]"),
            ("tilt_y", tilt.1, -90.0, 90.0, "[-90,90]"),
        ] {
            if value.is_some_and(|value| value < low || value > high) {
                return Err(invalid(&format!(
                    "'{name}' should be in the range of {range}"
                )));
            }
        }
        if twist.is_some_and(|twist| !(0..=359).contains(&twist)) {
            return Err(invalid("'twist' should be in the range of [0,359]"));
        }
        (0.0, 0.0)
    };
    // Left out, the press is a left one.
    let button = match button {
        Some("" | "none") => "none",
        Some(button) => button,
        None => "left",
    };
    let code = mouse_button_code(button);
    let buttons = buttons.map_or_else(|| mouse_button_mask(button), |buttons| buttons as u64);
    let click_count = click_count.map_or(1, |count| count as u64);
    let modifiers = modifiers.unwrap_or(0) as u64;
    let script = match kind {
        "mousePressed" => mouse_down_js(x, y, code, buttons, click_count, modifiers),
        "mouseReleased" => mouse_up_js(x, y, code, click_count, modifiers),
        "mouseMoved" => mouse_move_js(x, y, buttons, modifiers),
        _ => format!(
            "(function() {{\
                var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget({x},{y}) : null;\
                var target = (hit && hit.el) || document.body;\
                if (target) target.dispatchEvent(new WheelEvent('wheel', {{bubbles:true,cancelable:true,clientX:{x},clientY:{y},deltaX:{dx},deltaY:{dy}}}));\
                window.scrollBy({dx},{dy});\
            }})()",
            x = x,
            y = y,
            dx = dx,
            dy = dy,
        ),
    };
    Ok(Some(script))
}

fn insert_text_script(params: &Value) -> Result<Option<String>, Failure> {
    let text = string(params, "text")?;
    let literal = serde_json::to_string(text).map_err(|err| err.to_string())?;
    Ok(Some(insert_text_js(&literal)))
}

/// The key fields the bridge declares and does not read: a key event here
/// only inserts its `text` (see [`key_event`]).
const KEY_UNREAD: &[(&str, Kind)] = &[
    ("timestamp", Kind::Number),
    ("unmodifiedText", Kind::Text),
    ("keyIdentifier", Kind::Text),
    ("code", Kind::Text),
    ("nativeVirtualKeyCode", Kind::Integer),
    ("autoRepeat", Kind::Bool),
    ("isKeypad", Kind::Bool),
    ("isSystemKey", Kind::Bool),
    ("location", Kind::Integer),
    ("commands", Kind::Texts),
];

fn key_event_script(params: &Value) -> Result<Option<String>, Failure> {
    let kind = string(params, "type")?;
    let key = optional_string(params, "key")?;
    let code = optional_string(params, "code")?;
    let text = optional_string(params, "text")?;
    let modifiers = optional_integer(params, "modifiers")?;
    let virtual_key = optional_integer(params, "windowsVirtualKeyCode")?;
    kinds(params, KEY_UNREAD)?;
    if !matches!(kind, "keyDown" | "keyUp" | "rawKeyDown" | "char") {
        return Err(invalid(&format!("Unexpected event type '{kind}'")));
    }
    let (raw_key, text) = (key.unwrap_or(""), text.unwrap_or(""));
    let key = if raw_key == "\r" { "Enter" } else { raw_key };
    let code = code.unwrap_or("");
    let modifiers = modifiers.unwrap_or(0) as u64;
    // Chrome 158 (`key-probe.cjs`): every event is a KeyboardEvent on the
    // focused element. `keyDown` with a text inserts it — keydown, then
    // keypress, then the insertion and its input; `rawKeyDown` is only the
    // keydown; `char` is keypress plus the insertion, no keydown at all;
    // `keyUp` is the keyup. The modifiers bits are CDP's: 1 alt, 2 ctrl,
    // 4 meta, 8 shift. The legacy trio follows the probe: keydown/keyup
    // carry the windows virtual key as keyCode and which with charCode 0;
    // a keypress carries the char's code point in all three.
    let key_lit = serde_json::to_string(key).map_err(|err| err.to_string())?;
    let code_lit = serde_json::to_string(code).map_err(|err| err.to_string())?;
    let vk = virtual_key.unwrap_or(0);
    let press_code = text.chars().next().map_or(0, |c| c as u32) as i64;
    let dispatch = |event: &str| {
        let (key_code, char_code) = if event == "keypress" {
            (press_code, press_code)
        } else {
            (vk, 0)
        };
        let which = if event == "keypress" {
            press_code
        } else {
            key_code
        };
        format!(
            "var ev = new KeyboardEvent('{event}', {{key: {key_lit}, code: {code_lit}, bubbles: true, cancelable: true, altKey: {}, ctrlKey: {}, metaKey: {}, shiftKey: {}, keyCode: {key_code}, charCode: {char_code}, which: {which}}});var __ok = (document.activeElement || document.body).dispatchEvent(ev);",
            modifiers & 1 != 0,
            modifiers & 2 != 0,
            modifiers & 4 != 0,
            modifiers & 8 != 0,
        )
    };
    let select_all = "(function() {var el = document.activeElement;if (!el) return;if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') {try { el.setSelectionRange(0, el.value.length); } catch (e) {}} else if (el.isContentEditable) {var range = document.createRange();range.selectNodeContents(el);var sel = window.getSelection();if (sel) { sel.removeAllRanges(); sel.addRange(range); }}})()"
        .to_string();
    let text_literal = serde_json::to_string(text).map_err(|err| err.to_string())?;
    let insert = |out: &mut String| {
        if !text.is_empty() {
            out.push_str(&insert_text_js(&text_literal));
        }
    };
    let mut script = String::from("(function() {");
    match kind {
        "keyUp" => {
            script.push_str(&dispatch("keyup"));
        }
        "rawKeyDown" => {
            script.push_str(&dispatch("keydown"));
        }
        "keyDown" => {
            script.push_str(&dispatch("keydown"));
            script.push_str("if (__ok) {");
            if modifiers & 0b110 != 0 && key.eq_ignore_ascii_case("a") {
                script.push_str(&select_all);
            } else if key == "Backspace" && modifiers & 0b111 == 0 {
                script.push_str(
                    "(function() {\
                        var el = document.activeElement;\
                        if (!el || (el.tagName !== 'INPUT' && el.tagName !== 'TEXTAREA')) return;\
                        var s = el.selectionStart == null ? el.value.length : el.selectionStart;\
                        var e = el.selectionEnd == null ? s : el.selectionEnd;\
                        if (s === e && s > 0) s -= 1;\
                        if (s === e) return;\
                        var proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement : HTMLInputElement;\
                        var desc = Object.getOwnPropertyDescriptor(proto.prototype, 'value');\
                        var next = el.value.slice(0, s) + el.value.slice(e);\
                        if (desc && desc.set) desc.set.call(el, next); else el.value = next;\
                        try { el.setSelectionRange(s, s); } catch (err) {}\
                        el.dispatchEvent(new Event('input', {bubbles:true}));\
                    })();",
                );
            } else if !text.is_empty() {
                script.push_str(&dispatch("keypress"));
                script.push_str("if (__ok) {");
                insert(&mut script);
                if key == "Enter" || text == "\r" || text == "\n" {
                    script.push_str(
                        "(function() {\
                            var el = document.activeElement;\
                            if (el && el.tagName === 'INPUT' && el.form) {\
                                var t = (el.getAttribute('type') || 'text').toLowerCase();\
                                if (t !== 'button' && t !== 'reset') {\
                                    try { el.form.requestSubmit(); } catch (err) {}\
                                }\
                            }\
                        })();",
                    );
                }
                script.push('}');
            } else if key == "Enter" {
                script.push_str(&dispatch("keypress"));
                script.push_str(
                    "if (__ok) { (function() {\
                        var el = document.activeElement;\
                        if (el && el.tagName === 'INPUT' && el.form) {\
                            var t = (el.getAttribute('type') || 'text').toLowerCase();\
                            if (t !== 'button' && t !== 'reset') {\
                                try { el.form.requestSubmit(); } catch (err) {}\
                            }\
                        }\
                    })(); }",
                );
            }
            script.push('}');
        }
        _ => {
            // `char`: the press and the insertion, no keydown.
            script.push_str(&dispatch("keypress"));
            script.push_str("if (__ok) {");
            insert(&mut script);
            script.push('}');
        }
    }
    script.push_str("})()");
    Ok(Some(script))
}

fn insert_text_js(literal: &str) -> String {
    format!(
        "(function() {{\
            var text = {literal};\
            var el = document.activeElement;\
            if (!el || el === document.body || el === document.documentElement) return;\
            if (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') {{\
                if (el.tagName === 'INPUT') {{\
                    text = text.replace(/[\\r\\n]/g, '');\
                    if (!text) return;\
                }} else {{\
                    text = text.replace(/\\r\\n?/g, '\\n');\
                }}\
                var start = el.selectionStart == null ? el.value.length : el.selectionStart;\
                var end = el.selectionEnd == null ? start : el.selectionEnd;\
                var proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement : HTMLInputElement;\
                var desc = Object.getOwnPropertyDescriptor(proto.prototype, 'value');\
                var next = el.value.slice(0, start) + text + el.value.slice(end);\
                if (desc && desc.set) desc.set.call(el, next); else el.value = next;\
                var pos = start + text.length;\
                try {{ el.setSelectionRange(pos, pos); }} catch (e) {{}}\
                el.dispatchEvent(new Event('input', {{bubbles:true}}));\
                return;\
            }}\
            if (el.isContentEditable) document.execCommand('insertText', false, text);\
        }})()"
    )
}

/// The registry and the readers the `DOM.*` commands share, on the page —
/// one per document. A `backendNodeId` is a number of this page's own: a
/// node keeps its number for as long as the document does, and the numbers
/// keep their nodes. The numbers come from the hub (`fresh`), which counts
/// a page's nodes through its documents: a number of a document gone names
/// nothing in the next one (Chrome counts each document from 1).
/// Frontend `nodeId`s live in a separate table populated by `DOM.getDocument`,
/// `DOM.getFlattenedDocument`, `DOM.querySelector*`, `DOM.requestChildNodes`,
/// and `DOM.performSearch`.
pub(super) const NODE_JS: &str = r"(function(fresh) {
    var dom = globalThis.__diting_cdp_dom;
    if (dom && dom.reg.doc === document) {
        if (fresh && fresh > dom.reg.backendNext) dom.reg.backendNext = fresh;
        return dom;
    }
    var doc = document;
    var reg = {
        doc: doc,
        ids: new WeakMap(),
        nodes: Object.create(null),
        backendNext: (fresh && fresh > 0) ? fresh : 1,
        frontIds: new WeakMap(),
        frontNodes: Object.create(null),
        frontNext: 1,
        searches: Object.create(null),
        searchNext: 1,
    };
    dom = globalThis.__diting_cdp_dom = {
        reg: reg,
        byId: function(id) { return reg.nodes[id] || null; },
        byFrontId: function(id) { return reg.frontNodes[id] || null; },
        frontId: function(node) {
            var id = reg.frontIds.get(node);
            if (!id) {
                id = reg.frontNext++;
                reg.frontIds.set(node, id);
                reg.frontNodes[id] = node;
            }
            return id;
        },
        attached: function(node) {
            if (node === doc) return true;
            if (doc.documentElement && doc.documentElement.contains(node)) return true;
            if (typeof node.isConnected === 'boolean') return node.isConnected;
            return false;
        },
        laidOut: function(node) {
            if (!dom.attached(node)) return false;
            for (var at = node; at && at.nodeType === 1; at = at.parentElement) {
                if (getComputedStyle(at).display === 'none') return false;
            }
            return true;
        },
        // Chrome's spelling of a node: `div#id.class`, `#text`, `#document`.
        label: function(node) {
            var name = String(node.nodeName || 'node').toLowerCase();
            if (node.nodeType !== 1) return name;
            if (node.hasAttribute('id')) name += '#' + node.getAttribute('id');
            if (node.hasAttribute('class')) {
                name += '.' + String(node.getAttribute('class')).split(/\s+/).filter(Boolean).join('.');
            }
            return name;
        },
        describeTree: function(node, frameId, depth, pierce, assignFront, fresh) {
            var type = node.nodeType;
            var nid = assignFront ? dom.frontId(node) : (reg.frontIds.get(node) || 0);
            var out = {
                nodeId: nid,
                backendNodeId: dom.id(node, fresh),
                nodeType: type,
                nodeName: node.nodeName,
                localName: node.localName || '',
                nodeValue: node.nodeValue == null ? '' : String(node.nodeValue),
                childNodeCount: node.childNodes ? node.childNodes.length : 0,
            };
            if (type === 1) {
                var attributes = [];
                for (var i = 0; node.attributes && i < node.attributes.length; i++) {
                    attributes.push(node.attributes[i].name, node.attributes[i].value);
                }
                out.attributes = attributes;
                if (frameId && node === doc.documentElement) out.frameId = frameId;
                if (pierce && node.shadowRoot) {
                    var sr = dom.describeTree(node.shadowRoot, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                    sr.shadowRootType = node.shadowRoot.mode || 'open';
                    out.shadowRoots = [sr];
                }
                if (node.tagName === 'TEMPLATE' && node.content) {
                    out.templateContent = dom.describeTree(node.content, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                }
                if (pierce && node.tagName === 'IFRAME') {
                    try {
                        if (node.contentDocument) {
                            out.contentDocument = dom.describeTree(node.contentDocument, null, depth === -1 ? -1 : Math.max(0, depth - 1), pierce, assignFront);
                        }
                    } catch (e) {}
                }
            } else if (type === 9) {
                out.documentURL = node.URL || '';
                out.baseURL = node.baseURI || '';
                out.xmlVersion = '';
                out.compatibilityMode = node.compatMode === 'BackCompat' ? 'QuirksMode' : 'NoQuirksMode';
            } else if (type === 10) {
                out.publicId = node.publicId || '';
                out.systemId = node.systemId || '';
            }
            if (depth !== null && depth !== undefined && (depth === -1 || depth > 0) && node.childNodes) {
                var nextDepth = depth === -1 ? -1 : depth - 1;
                var children = [];
                for (var c = 0; c < node.childNodes.length; c++) {
                    children.push(dom.describeTree(node.childNodes[c], frameId, nextDepth, pierce, assignFront));
                }
                out.children = children;
            }
            return out;
        },
        // `fresh` is the number the hub reserved for this call: a node
        // without one takes it.
        describe: function(node, frameId, fresh, depth, pierce) {
            return dom.describeTree(node, frameId, depth, !!pierce, false, fresh);
        },
        id: function(node, fresh) {
            var id = reg.ids.get(node);
            if (!id) {
                id = (fresh && fresh > 0 && !reg.nodes[fresh]) ? fresh : reg.backendNext++;
                if (id >= reg.backendNext) reg.backendNext = id + 1;
                reg.ids.set(node, id);
                reg.nodes[id] = node;
            }
            return id;
        },
        // Four quads in CSS pixels of the viewport: the corners of the
        // content, padding, border and margin boxes, clockwise from the
        // top left.
        box: function(node) {
            var r = node.getBoundingClientRect(), cs = getComputedStyle(node);
            // A border edge is `border-top-width`; padding and margin are
            // `padding-top` and `margin-top` — no `Width` on those.
            var edge = function(prefix, side, suffix) {
                var value = parseFloat(cs[prefix + side + suffix]);
                return isNaN(value) ? 0 : value;
            };
            var sides = function(prefix, suffix) {
                return {
                    t: edge(prefix, 'Top', suffix), r: edge(prefix, 'Right', suffix),
                    b: edge(prefix, 'Bottom', suffix), l: edge(prefix, 'Left', suffix),
                };
            };
            var b = sides('border', 'Width'), p = sides('padding', ''), m = sides('margin', '');
            var quad = function(x0, y0, x1, y1) {
                return [x0, y0, x1, y0, x1, y1, x0, y1];
            };
            return {
                content: quad(r.left + b.l + p.l, r.top + b.t + p.t,
                              r.right - b.r - p.r, r.bottom - b.b - p.b),
                padding: quad(r.left + b.l, r.top + b.t, r.right - b.r, r.bottom - b.b),
                border: quad(r.left, r.top, r.right, r.bottom),
                margin: quad(r.left - m.l, r.top - m.t, r.right + m.r, r.bottom + m.b),
                width: Math.round(r.width),
                height: Math.round(r.height),
            };
        },
    };
    return dom;
})";

/// The key a `DOM.*` script reports its verdict under.
pub(super) const VERDICT: &str = "__diting";
pub(super) const EITHER: &str = "Either nodeId, backendNodeId or objectId must be specified";
const NO_NODE: &str = "No node with given id found";
const NO_BOX: &str = "Could not compute box model.";

/// Why a `DOM.*` script did not run. All but the last are Chrome's own
/// answers — see [`words`].
pub(super) enum Refusal {
    /// `objectId` names nothing the page holds: Chrome's word for the way
    /// `backendNodeId` is no number this page gave.
    NoNumber,
    /// A `nodeId` not found in the frontend node table.
    NoFrontendNode,
    /// A field is of the wrong kind: `objectId` no string, `backendNodeId`
    /// no whole number, `nodeId` no whole number.
    Invalid,
    /// The `objectId` is not a node's.
    NotANode,
    /// The node left the document.
    Detached,
    /// The node is in the document, and nothing displays it.
    NoLayout,
    /// No node was named, in the command's own words.
    Unnamed(&'static str),
    /// The bridge's script threw, or the page has no runtime.
    Fault(String),
}

/// The failure a refusal is, in Chrome's words: a `backendNodeId` that is
/// no whole number is `-32602` there, every other refusal `-32000`.
pub(super) fn words(refusal: Refusal) -> Failure {
    match refusal {
        Refusal::NoNumber => "No node found for given backend id".into(),
        Refusal::NoFrontendNode => "Could not find node with given id".into(),
        Refusal::Invalid => invalid_params(),
        Refusal::NotANode => "Object id doesn't reference a Node".into(),
        Refusal::Detached => "Node is detached from document".into(),
        Refusal::NoLayout => "Node does not have a layout object".into(),
        Refusal::Unnamed(words) => words.into(),
        Refusal::Fault(message) => Failure::from(message),
    }
}

/// What a by-value script returned.
pub(super) fn value_of(outcome: &EvalOutcome) -> Result<Value, Refusal> {
    if let Some(exception) = &outcome.exception {
        return Err(Refusal::Fault(format!(
            "the DOM script threw: {}",
            exception.description
        )));
    }
    Ok(outcome.info.value.clone().unwrap_or(Value::Null))
}

/// `DOM.resolveNode` words a number it does not know its own way — and a
/// `nodeId`, the frontend's, by whether a number came beside it, as Chrome
/// does.
fn resolve_words(refusal: Refusal, numbered: bool) -> Failure {
    match (refusal, numbered) {
        (Refusal::NoNumber, _) | (Refusal::NoFrontendNode, false) => NO_NODE.into(),
        (Refusal::NoFrontendNode, true) => UNNAMED.into(),
        (other, _) => words(other),
    }
}

/// `DOM.resolveNode`: the node as a handle. Two scripts — one to read what
/// the handle should say of it, one to hand it back. A number names the
/// node here, never a handle: an `objectId` is not read, as Chrome refuses
/// one outright. The node has to be of the document of the context it is
/// asked for.
const UNNAMED: &str = "Either nodeId or backendNodeId must be specified.";

/// One `DOM.*` node call through the `CallOn` IR command — what `on_node`
/// was, with the param reads and wire wrapping kept here and the engine
/// work on the session thread. `calls`/`write_nav` are the page-side
/// drain the face projects as events.
pub(super) struct DomOut {
    pub(super) outcome: EvalOutcome,
    pub(super) calls: Vec<(String, String, String)>,
    pub(super) write_nav: bool,
}

/// The selector a `DOM.*` command names, read the way Chrome reads it —
/// every field first, `objectId` typed only where the command can take
/// one, `nodeId` resolved from the frontend table first, then `backendNodeId`,
/// then `objectId`.
pub(super) async fn dom_call(
    engine: &str,
    params: &Value,
    guards: u64,
    by_handle: bool,
    as_handle: bool,
    body: &str,
    unnamed: &'static str,
) -> Result<DomOut, Refusal> {
    let mut handle = if by_handle {
        optional_string(params, "objectId")
            .map_err(|_| Refusal::Invalid)?
            .map(str::to_string)
    } else {
        None
    };
    let backend_id = optional_integer(params, "backendNodeId").map_err(|_| Refusal::Invalid)?;
    let front_id = optional_integer(params, "nodeId").map_err(|_| Refusal::Invalid)?;
    if !by_handle && front_id.is_some() && backend_id.is_some() {
        return Err(Refusal::Unnamed(unnamed));
    }
    let (lookup_kind, lookup_id) = if let Some(fid) = front_id {
        if fid <= 0 {
            return Err(Refusal::NoFrontendNode);
        }
        handle = None;
        ("front", Some(fid))
    } else if let Some(bid) = backend_id {
        if bid <= 0 {
            return Err(Refusal::NoNumber);
        }
        handle = None;
        ("backend", Some(bid))
    } else if handle.is_some() {
        ("this", None)
    } else {
        return Err(Refusal::Unnamed(unnamed));
    };
    let fresh = params.get("__ditingNodeId").cloned().unwrap_or(Value::Null);
    let declaration = format!(
        "function(__kind, __id, __guards, __fresh) {{\
            var dom = ({NODE_JS})(__fresh);\
            var node = __kind === 'front' ? dom.byFrontId(__id) : (__kind === 'backend' ? dom.byId(__id) : this);\
            if (!node) return {{ {VERDICT}: __kind === 'front' ? 'noFront' : 'noNumber' }};\
            if (!(node instanceof Node)) return {{ {VERDICT}: 'notANode' }};\
            if (__guards > 0 && !dom.attached(node)) return {{ {VERDICT}: 'detached' }};\
            if (__guards > 1 && !dom.laidOut(node)) return {{ {VERDICT}: 'noLayout' }};\
            {body}\
        }}"
    );
    let arguments = vec![
        json!({ "value": lookup_kind }),
        json!({ "value": lookup_id }),
        json!({ "value": guards }),
        json!({ "value": fresh }),
    ];
    let receiver = handle.as_deref().map(objects::handle_parts);
    let (outcome, _pre, calls, write_nav) = send_command(engine, |reply| SessionCommand::CallOn {
        args: CallOnRequest {
            declaration,
            object_id: handle.clone(),
            arguments,
            by_value: !as_handle,
            await_promise: false,
            return_by_value: false,
            timeout_ms: None,
            receiver,
            arg_ids: vec![None, None, None, None],
        },
        reply,
    })
    .await
    .map_err(|err| Refusal::Fault(super::session_msg(err)))?;
    if as_handle {
        return match outcome.exception.as_ref() {
            Some(_) => Err(Refusal::Fault(
                "DOM.resolveNode: the node did not come back".into(),
            )),
            None => Ok(DomOut {
                outcome,
                calls,
                write_nav,
            }),
        };
    }
    match value_of(&outcome)?.get(VERDICT).and_then(Value::as_str) {
        Some("noFront") => Err(Refusal::NoFrontendNode),
        Some("noNumber") => Err(Refusal::NoNumber),
        Some("notANode") => Err(Refusal::NotANode),
        Some("detached") => Err(Refusal::Detached),
        Some("noLayout") => Err(Refusal::NoLayout),
        _ => Ok(DomOut {
            outcome,
            calls,
            write_nav,
        }),
    }
}

/// Shape merged page-side console/write_nav drains for `side_frames`.
pub(super) fn side_value(
    calls: Vec<(String, String, String)>,
    write_nav: bool,
    params: &Value,
) -> Option<Value> {
    let console: Vec<Value> = calls
        .into_iter()
        .filter_map(|(level, text, url)| {
            let kind = console_type(&level)?;
            Some(json!({ "type": kind, "text": text, "url": url }))
        })
        .collect();
    if console.is_empty() && !write_nav {
        return None;
    }
    let context_id = params
        .get("contextId")
        .or_else(|| params.get("executionContextId"))
        .and_then(|v| v.as_i64())
        .filter(|id| *id > 0);
    Some(json!({
        "console": console,
        "writeNav": write_nav,
        "contextId": context_id,
    }))
}

/// The five `DOM.*` node commands as IR — params checked and bodies built
/// here, every engine call a `CallOn` on the session thread. Returns the
/// wire result and the merged page-side drain for `side_frames`.
pub(super) async fn dom_run(
    engine: &str,
    method: &str,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let mut calls: Vec<(String, String, String)> = Vec::new();
    let mut write_nav = false;
    let mut take = |out: DomOut| {
        calls.extend(out.calls);
        write_nav |= out.write_nav;
        out.outcome
    };
    let result = match method {
        "DOM.describeNode" => {
            kinds(params, &[("depth", Kind::Integer), ("pierce", Kind::Bool)])?;
            let frame =
                serde_json::to_string(params.get("__ditingFrameId").unwrap_or(&Value::Null))
                    .unwrap_or_else(|_| "null".to_string());
            let depth = params
                .get("depth")
                .and_then(Value::as_i64)
                .map(|d| d.to_string())
                .unwrap_or_else(|| "null".to_string());
            let pierce = params
                .get("pierce")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let out = dom_call(
                engine,
                params,
                0,
                true,
                false,
                &format!("return dom.describe(node, {frame}, __fresh, {depth}, {pierce});"),
                EITHER,
            )
            .await
            .map_err(words)?;
            let outcome = take(out);
            let node = value_of(&outcome).map_err(words)?;
            json!({ "node": node })
        }
        "DOM.resolveNode" => {
            kinds(
                params,
                &[
                    ("objectGroup", Kind::Text),
                    ("executionContextId", Kind::Integer),
                ],
            )?;
            let numbered = params.get("backendNodeId").is_some();
            const FOUND: &str = "return { className: (node.constructor && node.constructor.name) \
                                 || node.nodeName, label: dom.label(node) };";
            let found = dom_call(engine, params, 0, false, false, FOUND, UNNAMED)
                .await
                .map_err(|refusal| resolve_words(refusal, numbered))?;
            let found_outcome = take(found);
            let found = value_of(&found_outcome).map_err(words)?;
            if let Some(context) = params.get("executionContextId").and_then(Value::as_i64) {
                if !context_is_live(params, context) {
                    return Err("Node with given id does not belong to the document".into());
                }
            }
            let held = dom_call(engine, params, 0, false, true, "return node;", UNNAMED)
                .await
                .map_err(|refusal| resolve_words(refusal, numbered))?;
            let held_outcome = take(held);
            let object_id = held_outcome
                .info
                .object_id
                .ok_or("DOM.resolveNode: the node did not come back")?;
            json!({ "object": {
                "type": "object",
                "subtype": "node",
                "className": found["className"],
                "description": found["label"],
                "objectId": object_id,
            } })
        }
        "DOM.getBoxModel" => {
            let out = match dom_call(
                engine,
                params,
                2,
                true,
                false,
                "return dom.box(node);",
                EITHER,
            )
            .await
            {
                Ok(out) => out,
                Err(Refusal::Detached | Refusal::NoLayout) => return Err(NO_BOX.into()),
                Err(other) => return Err(words(other)),
            };
            let outcome = take(out);
            let model = value_of(&outcome).map_err(words)?;
            json!({ "model": model })
        }
        "DOM.getContentQuads" => {
            const BODY: &str = "\
                if (!dom.laidOut(node)) return [];\
                var r = node.getBoundingClientRect();\
                if (r.width <= 0 || r.height <= 0) return [];\
                return [[r.left, r.top, r.right, r.top, r.right, r.bottom, r.left, r.bottom]];";
            let out = match dom_call(engine, params, 0, true, false, BODY, EITHER).await {
                Ok(out) => out,
                Err(Refusal::Detached | Refusal::NoLayout) => {
                    return Ok((json!({ "quads": [] }), None));
                }
                Err(other) => return Err(words(other)),
            };
            let outcome = take(out);
            let quads = value_of(&outcome).map_err(words)?;
            let quads = quads.as_array().cloned().unwrap_or_default();
            json!({ "quads": quads })
        }
        "DOM.scrollIntoViewIfNeeded" => {
            let rect = match params.get("rect") {
                None => Value::Null,
                Some(rect) => {
                    for side in ["x", "y", "width", "height"] {
                        integer(rect, side)?;
                    }
                    rect.clone()
                }
            };
            let rect = serde_json::to_string(&rect).unwrap_or_else(|_| "null".to_string());
            let body = format!(
                "\
                if (!dom.laidOut(node)) return {{ {VERDICT}: 'noLayout' }};\
                if (node.nodeType === 1) node.scrollIntoView({{block:'nearest', inline:'nearest'}});\
                var rect = {rect};\
                if (!rect || typeof rect !== 'object' || node.nodeType !== 1) return 1;\
                var box = node.getBoundingClientRect();\
                var x = box.x + (+rect.x || 0);\
                var y = box.y + (+rect.y || 0);\
                var w = rect.width == null ? box.width : +rect.width;\
                var h = rect.height == null ? box.height : +rect.height;\
                var vw = window.innerWidth || 0, vh = window.innerHeight || 0;\
                var dx = x < 0 ? x : (x + w > vw ? x + w - vw : 0);\
                var dy = y < 0 ? y : (y + h > vh ? y + h - vh : 0);\
                if (!dx && !dy) return 1;\
                var root = document.scrollingElement || document.documentElement;\
                if (!root) return 1;\
                if (dx) root.scrollLeft = (root.scrollLeft || 0) + dx;\
                if (dy) root.scrollTop = (root.scrollTop || 0) + dy;\
                return 1;"
            );
            let out = dom_call(engine, params, 1, true, false, &body, EITHER)
                .await
                .map_err(words)?;
            let outcome = take(out);
            value_of(&outcome).map_err(words)?;
            json!({})
        }
        _ => return Err(Failure::from("not a DOM command")),
    };
    // The merged page-side drain, shaped the way `page_side` shapes it —
    // the face turns it into events.
    let console: Vec<Value> = calls
        .into_iter()
        .filter_map(|(level, text, url)| {
            let kind = console_type(&level)?;
            Some(json!({ "type": kind, "text": text, "url": url }))
        })
        .collect();
    let side = if console.is_empty() && !write_nav {
        None
    } else {
        let context_id = params
            .get("contextId")
            .or_else(|| params.get("executionContextId"))
            .and_then(|v| v.as_i64())
            .filter(|id| *id > 0);
        Some(json!({
            "console": console,
            "writeNav": write_nav,
            "contextId": context_id,
        }))
    };
    Ok((result, side))
}

/// An `Input.*` script on the IR: `INPUT_HELPERS` and the event script
/// as one `EvalRemote` — the helpers are a const prefix, so one Script
/// eval is the same two evaluations `dispatch_input` made. The reply's
/// outcome is not read (input answers `{}`); the side drain still goes
/// out, as `dispatch`'s `page_side` did for these commands.
pub(super) async fn input_run(
    engine: &str,
    script: &str,
) -> Result<(Value, Option<Value>), Failure> {
    let (_outcome, _pre, calls, write_nav) =
        send_command(engine, |reply| SessionCommand::EvalRemote {
            script: format!("{INPUT_HELPERS}\n{script}"),
            await_promise: false,
            return_by_value: false,
            timeout_ms: None,
            reply,
        })
        .await
        .map_err(|err| engine_failure(session_msg(err)))?;
    let console: Vec<Value> = calls
        .into_iter()
        .filter_map(|(level, text, url)| {
            let kind = console_type(&level)?;
            Some(json!({ "type": kind, "text": text, "url": url }))
        })
        .collect();
    let side = if console.is_empty() && !write_nav {
        None
    } else {
        Some(json!({ "console": console, "writeNav": write_nav }))
    };
    Ok((json!({}), side))
}

/// The `Input.*` params as the script they run — `None` when the command
/// is a no-op in Chrome's shape (keyUp, a key with no text).
pub(super) fn input_script(method: &str, params: &Value) -> Result<Option<String>, Failure> {
    match method {
        "Input.dispatchMouseEvent" => mouse_event_script(params),
        "Input.insertText" => insert_text_script(params),
        "Input.dispatchKeyEvent" => key_event_script(params),
        _ => Err(Failure::from("not an input command")),
    }
}

/// Chrome sends the exception as `result` too, beside `exceptionDetails` —
/// "for compatibility reasons, even though it's accessible through
/// exceptionDetails.exception" (its inspector's own words). So does the
/// bridge: a reply never has the one without the other.
fn outcome_result(outcome: EvalOutcome, thrown: Option<Value>) -> Value {
    let mut reply = serde_json::Map::new();
    reply.insert("result".into(), remote_object(&outcome.info));
    if let (Some(exception), Some(thrown)) = (outcome.exception, thrown) {
        reply.insert(
            "exceptionDetails".into(),
            exception_details(&exception, thrown),
        );
    }
    Value::Object(reply)
}

static EXCEPTION_IDS: AtomicU64 = AtomicU64::new(0);

/// `exceptionDetails` (Chrome 158, measured): the thrown value as a result
/// is shown; the position is 0-based. What a promise was rejected with has
/// none — 0, 0 and no script — and its text carries the message of an
/// Error and of nothing else.
///
/// Where this engine differs: the position is where the Error was made —
/// the innermost frame of its stack — where Chrome's is where it was
/// thrown (the two are one for a fault of the engine's own, such as reading
/// a property of `null`). With no frame to go by there is none (`-1`):
/// Chrome has the `throw` there, and the parser's position for a script
/// that does not parse. `scriptId` is always `"0"`: the engine numbers no
/// scripts.
fn exception_details(exception: &ExceptionInfo, thrown: Value) -> Value {
    let mut details = json!({
        "exceptionId": EXCEPTION_IDS.fetch_add(1, Ordering::Relaxed) + 1,
        "text": exception.text(),
        "lineNumber": 0,
        "columnNumber": 0,
    });
    if exception.in_promise {
        if exception.is_error {
            details["text"] = format!("{} {}", exception.text(), exception.description).into();
        }
    } else {
        details["lineNumber"] = json!(-1);
        details["columnNumber"] = json!(-1);
        if let Some(frame) = exception.own_frame() {
            details["lineNumber"] = json!(frame.line - 1);
            details["columnNumber"] = json!(frame.column - 1);
        }
        details["scriptId"] = json!("0");
    }
    details["exception"] = thrown;
    details
}

fn remote_object(info: &RemoteObjectInfo) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("type".into(), json!(info.js_type));
    if let Some(subtype) = &info.subtype {
        obj.insert("subtype".into(), json!(subtype));
    }
    if !info.class_name.is_empty() {
        obj.insert("className".into(), json!(info.class_name));
    }
    if !info.description.is_empty() {
        obj.insert("description".into(), json!(info.description));
    }
    if let Some(id) = &info.object_id {
        obj.insert("objectId".into(), json!(id));
    }
    if let Some(value) = &info.unserializable_value {
        obj.insert("unserializableValue".into(), json!(value));
    }
    if let Some(value) = &info.value {
        obj.insert("value".into(), value.clone());
    }
    Value::Object(obj)
}
