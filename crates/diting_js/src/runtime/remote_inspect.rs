//! Native Rust V8 inspection, serialization, and evaluation helpers for
//! `Runtime.evaluate` / `Runtime.callFunctionOn` / `value_of` (Phase A5).
//!
//! Replaces the former `eval_code.rs` embedded JS builders (`meta_fn_js`,
//! `by_value_js`, `exception_meta_extract_js`, and the per-eval JS wrappers)
//! with direct V8 C++ API calls — zero JS wrapper compilation, zero `JSON`
//! round-trips for metadata, and direct `dom_wrapper::dom_node_nid` reads
//! instead of `v._nid` JS property lookups.

use super::remote_object::{EVAL_SCRIPT_ORIGIN, page_frames, stack_description};
use super::{EvalInput, EvalOutcome, ExceptionInfo, JsRuntime, RemoteObjectInfo};
use v8::Local;

const MAX_BY_VALUE_DEPTH: usize = 256;
const MAX_BY_VALUE_NODES: usize = 100_000;
const MAX_BY_VALUE_JSON_CHARS: usize = 32 * 1024 * 1024;

/// Failure modes of Chrome's `returnByValue` walk ([`v8_by_value`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ByValueError {
    /// Circular reference, depth > 256, or node count > 100,000.
    Ring,
    /// Non-serializable primitive (bigint/symbol) or JSON > 32 MiB.
    Plain,
    /// Getter or proxy trap threw during walk.
    Throw,
    /// Held slot was `undefined` / absent.
    NotHeld,
}

/// Result of compiling and executing a user script or `callFunctionOn` body.
pub(super) enum NativeExecOutcome {
    /// Script/function returned a value normally.
    Ok(v8::Global<v8::Value>),
    /// Script/function threw a JS exception synchronously.
    Thrown(v8::Global<v8::Value>),
    /// `callFunctionOn` declaration evaluated to a non-function value.
    NotAFunction,
    /// Isolate execution was terminated (watchdog or CDP terminate).
    Terminated,
}

/// Normalize the script text for `EvalInput::Script` vs `EvalInput::Forgiving`.
pub(super) fn script_text(expression: &str, input: EvalInput) -> String {
    if input != EvalInput::Forgiving {
        return expression.to_string();
    }
    let trimmed = expression.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        format!("({trimmed})")
    } else {
        trimmed.to_string()
    }
}

fn eval_script_origin<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::ScriptOrigin<'s> {
    let name = v8::String::new(scope, EVAL_SCRIPT_ORIGIN).expect("origin name fits");
    v8::ScriptOrigin::new(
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
    )
}

/// Invoke `globalThis._namedBoot()` if present (one-flag no-op after first scan).
fn call_named_boot(scope: &mut v8::PinScope<'_, '_>) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    if let Some(f) = get_prop_fn(tc, global, "_namedBoot") {
        let _ = f.call(tc, global.into(), &[]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn is_syntax_error(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let global = scope.get_current_context().global(scope);
    let Some(se_ctor) = get_prop_obj(scope, global, "SyntaxError") else {
        return false;
    };
    let Some(se_proto) = get_prop_obj(scope, se_ctor, "prototype") else {
        return false;
    };
    proto_chain_contains(scope, obj, se_proto)
}

/// Compile and run a user script natively in V8 via indirect `eval` (so top-level
/// `const`/`let`/`class` get their own eval lexical environment and never collide
/// with page `<script>` declarations) tagged with `//# sourceURL=<eval-script>`
/// so stack frames match Chrome's `<anonymous>` line/column coordinates exactly.
pub(super) fn eval_script_native(
    scope: &mut v8::PinScope<'_, '_>,
    expression: &str,
    input: EvalInput,
) -> NativeExecOutcome {
    call_named_boot(scope);
    let source = script_text(expression, input);
    let tagged = if source.contains("//# sourceURL=") || source.contains("//@ sourceURL=") {
        source.clone()
    } else {
        format!("{source}\n//# sourceURL={EVAL_SCRIPT_ORIGIN}")
    };

    let first_err: v8::Global<v8::Value>;
    {
        v8::tc_scope!(let tc, scope);
        let global = tc.get_current_context().global(tc);
        let res = if let Some(eval_fn) = get_prop_fn(tc, global, "eval") {
            let Some(src) = v8::String::new(tc, &tagged) else {
                let u: Local<v8::Value> = v8::undefined(tc).into();
                return NativeExecOutcome::Ok(v8::Global::new(tc, u));
            };
            diting_runtime::vm::with_next_codegen_allowed_once(tc, |s| {
                eval_fn.call(s, global.into(), &[src.into()])
            })
        } else {
            let origin = eval_script_origin(tc);
            let Some(src) = v8::String::new(tc, &source) else {
                let u: Local<v8::Value> = v8::undefined(tc).into();
                return NativeExecOutcome::Ok(v8::Global::new(tc, u));
            };
            v8::Script::compile(tc, src, Some(&origin)).and_then(|s| s.run(tc))
        };
        match res {
            Some(val) => return NativeExecOutcome::Ok(v8::Global::new(tc, val)),
            None => {
                if tc.has_terminated() {
                    return NativeExecOutcome::Terminated;
                }
                let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                if input != EvalInput::Forgiving || !is_syntax_error(tc, exc) {
                    return NativeExecOutcome::Thrown(v8::Global::new(tc, exc));
                }
                first_err = v8::Global::new(tc, exc);
            }
        }
    }

    // Forgiving fallback: scripts with a top-level `return` run as a function body.
    let origin = eval_script_origin(scope);
    let body_src = format!("(function() {{\n{source}\n}})()");
    v8::tc_scope!(let tc, scope);
    let Some(src) = v8::String::new(tc, &body_src) else {
        return NativeExecOutcome::Thrown(first_err);
    };
    let Some(script) = v8::Script::compile(tc, src, Some(&origin)) else {
        if tc.has_terminated() {
            return NativeExecOutcome::Terminated;
        }
        let err2 = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        tc.reset();
        let err1_local = Local::new(tc, &first_err);
        let err1_msg = try_get_prop_str(tc, err1_local, "message").unwrap_or_default();
        if is_syntax_error(tc, err2) && !err1_msg.contains("Illegal return statement") {
            return NativeExecOutcome::Thrown(first_err);
        }
        return NativeExecOutcome::Thrown(v8::Global::new(tc, err2));
    };
    match script.run(tc) {
        Some(val) => NativeExecOutcome::Ok(v8::Global::new(tc, val)),
        None => {
            if tc.has_terminated() {
                return NativeExecOutcome::Terminated;
            }
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            NativeExecOutcome::Thrown(v8::Global::new(tc, exc))
        }
    }
}

/// Compile `({fn_decl})` natively, verify it is a function, and invoke it with
/// `this_val` and `args`.
pub(super) fn call_function_native(
    scope: &mut v8::PinScope<'_, '_>,
    fn_decl: &str,
    this_val: Local<'_, v8::Value>,
    args: &[Local<'_, v8::Value>],
) -> NativeExecOutcome {
    call_named_boot(scope);
    let wrapped = format!("({fn_decl})");
    let origin = eval_script_origin(scope);
    v8::tc_scope!(let tc, scope);
    let Some(src) = v8::String::new(tc, &wrapped) else {
        return NativeExecOutcome::NotAFunction;
    };
    let Some(script) = v8::Script::compile(tc, src, Some(&origin)) else {
        if tc.has_terminated() {
            return NativeExecOutcome::Terminated;
        }
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        return NativeExecOutcome::Thrown(v8::Global::new(tc, exc));
    };
    let Some(val) = script.run(tc) else {
        if tc.has_terminated() {
            return NativeExecOutcome::Terminated;
        }
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        return NativeExecOutcome::Thrown(v8::Global::new(tc, exc));
    };
    let Ok(func) = Local::<v8::Function>::try_from(val) else {
        return NativeExecOutcome::NotAFunction;
    };
    match func.call(tc, this_val, args) {
        Some(res) => NativeExecOutcome::Ok(v8::Global::new(tc, res)),
        None => {
            if tc.has_terminated() {
                return NativeExecOutcome::Terminated;
            }
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            NativeExecOutcome::Thrown(v8::Global::new(tc, exc))
        }
    }
}

/// Parse a CDP `Runtime.UnserializableValue` into a native V8 value with zero
/// JS compilation (handles `NaN`, `Infinity`, `-Infinity`, `-0`, and arbitrary
/// signed decimal BigInts up to 1,024 digits).
pub(super) fn parse_unserializable_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    text: &str,
) -> Option<Local<'s, v8::Value>> {
    match text {
        "NaN" => Some(v8::Number::new(scope, f64::NAN).into()),
        "Infinity" => Some(v8::Number::new(scope, f64::INFINITY).into()),
        "-Infinity" => Some(v8::Number::new(scope, f64::NEG_INFINITY).into()),
        "-0" => Some(v8::Number::new(scope, -0.0).into()),
        other => {
            let digits = other.strip_suffix('n')?;
            let (negative, digits) = match digits.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, digits),
            };
            if digits.is_empty()
                || digits.len() > 1024
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let words = decimal_to_u64_words(digits);
            let sign_bit = negative && !words.is_empty();
            v8::BigInt::new_from_words(scope, sign_bit, &words).map(Into::into)
        }
    }
}

fn decimal_to_u64_words(digits: &str) -> Vec<u64> {
    let mut words: Vec<u64> = Vec::new();
    for b in digits.bytes() {
        let mut carry = (b - b'0') as u128;
        for w in &mut words {
            let v = (*w as u128) * 10 + carry;
            *w = v as u64;
            carry = v >> 64;
        }
        if carry != 0 {
            words.push(carry as u64);
        }
    }
    words
}

/// Attach native fulfillment/rejection callbacks to a thenable if `val` has a
/// callable `.then` property. Returns:
/// - `Ok(None)` if `val` is NOT a thenable (already synchronously settled).
/// - `Ok(Some(box_arr))` if attached (`box_arr = [0|1|2, value]`).
/// - `Err(exc)` if reading `.then` or invoking `.then(...)` threw synchronously.
pub(super) fn attach_thenable_native(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Result<Option<v8::Global<v8::Array>>, v8::Global<v8::Value>> {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return Ok(None);
    };
    v8::tc_scope!(let tc, scope);
    let Some(then_key) = v8::String::new(tc, "then") else {
        return Ok(None);
    };
    let Some(then_val) = obj.get(tc, then_key.into()) else {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        return Err(v8::Global::new(tc, exc));
    };
    let Ok(then_fn) = Local::<v8::Function>::try_from(then_val) else {
        return Ok(None);
    };
    let box_arr = v8::Array::new(tc, 2);
    let _ = box_arr.set_index(tc, 0, v8::Integer::new(tc, 0).into());
    let _ = box_arr.set_index(tc, 1, v8::undefined(tc).into());
    let Some(on_ok) = v8::Function::builder(cb_await_ok)
        .data(box_arr.into())
        .build(tc)
    else {
        return Ok(None);
    };
    let Some(on_err) = v8::Function::builder(cb_await_err)
        .data(box_arr.into())
        .build(tc)
    else {
        return Ok(None);
    };
    if then_fn
        .call(tc, val, &[on_ok.into(), on_err.into()])
        .is_none()
    {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        return Err(v8::Global::new(tc, exc));
    }
    Ok(Some(v8::Global::new(tc, box_arr)))
}

fn cb_await_ok(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    rv: v8::ReturnValue,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        if let Ok(arr) = Local::<v8::Array>::try_from(args.data()) {
            let state = arr
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if state == 0 {
                let _ = arr.set_index(scope, 0, v8::Integer::new(scope, 1).into());
                let _ = arr.set_index(scope, 1, args.get(0));
            }
        }
    });
}

fn cb_await_err(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    rv: v8::ReturnValue,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        if let Ok(arr) = Local::<v8::Array>::try_from(args.data()) {
            let state = arr
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if state == 0 {
                let _ = arr.set_index(scope, 0, v8::Integer::new(scope, 2).into());
                let _ = arr.set_index(scope, 1, args.get(0));
            }
        }
    });
}

// ============================================================================
// Native V8 -> RemoteObjectInfo & ExceptionInfo inspection
// ============================================================================

/// Inspect any V8 value directly into Chrome's `RemoteObjectInfo` shape.
///
/// Mirrors Chrome 158's inspector rules (verified by `remote_object.rs` and
/// `cdp/tests/runtime.rs`) with zero JS compilation and zero `v._nid` property
/// reads (uses `diting_webidl::dom_wrapper::dom_node_nid` directly).
pub(super) fn inspect_v8_meta(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    object_id: Option<String>,
) -> RemoteObjectInfo {
    if val.is_undefined() {
        return JsRuntime::undefined_info();
    }
    if val.is_null() {
        return RemoteObjectInfo {
            js_type: "object".into(),
            subtype: Some("null".into()),
            class_name: String::new(),
            description: String::new(),
            object_id: None,
            value: Some(serde_json::Value::Null),
            unserializable_value: None,
        };
    }
    if val.is_boolean() {
        return RemoteObjectInfo {
            js_type: "boolean".into(),
            subtype: None,
            class_name: String::new(),
            description: String::new(),
            object_id: None,
            value: Some(serde_json::Value::Bool(val.boolean_value(scope))),
            unserializable_value: None,
        };
    }
    if val.is_string() {
        return RemoteObjectInfo {
            js_type: "string".into(),
            subtype: None,
            class_name: String::new(),
            description: String::new(),
            object_id: None,
            value: Some(serde_json::Value::String(val.to_rust_string_lossy(scope))),
            unserializable_value: None,
        };
    }
    if val.is_number() {
        let n = val.number_value(scope).unwrap_or(f64::NAN);
        if !n.is_finite() || (n == 0.0 && n.is_sign_negative()) {
            let s = if n == 0.0 && n.is_sign_negative() {
                "-0".to_string()
            } else if n.is_nan() {
                "NaN".to_string()
            } else if n.is_sign_negative() {
                "-Infinity".to_string()
            } else {
                "Infinity".to_string()
            };
            return RemoteObjectInfo {
                js_type: "number".into(),
                subtype: None,
                class_name: String::new(),
                description: s.clone(),
                object_id: None,
                value: None,
                unserializable_value: Some(s),
            };
        }
        let desc = val.to_rust_string_lossy(scope);
        let json_num = f64_to_chrome_json(n);
        return RemoteObjectInfo {
            js_type: "number".into(),
            subtype: None,
            class_name: String::new(),
            description: desc,
            object_id: None,
            value: Some(json_num),
            unserializable_value: None,
        };
    }
    if val.is_big_int() {
        let s = format!("{}n", val.to_rust_string_lossy(scope));
        return RemoteObjectInfo {
            js_type: "bigint".into(),
            subtype: None,
            class_name: String::new(),
            description: s.clone(),
            object_id: None,
            value: None,
            unserializable_value: Some(s),
        };
    }
    if let Ok(sym) = Local::<v8::Symbol>::try_from(val) {
        let d = sym.description(scope);
        let desc = if d.is_undefined() {
            "Symbol()".to_string()
        } else {
            format!("Symbol({})", d.to_rust_string_lossy(scope))
        };
        return RemoteObjectInfo {
            js_type: "symbol".into(),
            subtype: None,
            class_name: String::new(),
            description: desc,
            object_id,
            value: None,
            unserializable_value: None,
        };
    }

    if val.is_function() {
        return inspect_v8_function(scope, val, object_id);
    }

    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        return inspect_v8_object(scope, obj, object_id);
    }

    RemoteObjectInfo {
        js_type: "undefined".into(),
        subtype: None,
        class_name: String::new(),
        description: val.to_rust_string_lossy(scope),
        object_id: None,
        value: None,
        unserializable_value: None,
    }
}

fn inspect_v8_function(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    object_id: Option<String>,
) -> RemoteObjectInfo {
    v8::tc_scope!(let tc, scope);
    let mut cn = "Function".to_string();
    let mut desc = "function () { [native code] }".to_string();
    if let Ok(obj) = Local::<v8::Object>::try_from(val)
        && let Some(ctor_name) = read_ctor_name_direct(tc, obj)
        && !ctor_name.is_empty()
    {
        cn = ctor_name;
    }
    let global = tc.get_current_context().global(tc);
    let to_str = get_prop_obj(tc, global, "Function")
        .and_then(|f| get_prop_obj(tc, f, "prototype"))
        .and_then(|p| get_prop_fn(tc, p, "toString"))
        .and_then(|f| f.call(tc, val, &[]))
        .map(|v| v.to_rust_string_lossy(tc));
    if !tc.has_caught() {
        if let Some(s) = to_str {
            desc = s;
        }
    } else {
        diting_runtime::tc_reset_safe!(tc);
        cn = "Function".to_string();
        desc = "function () { [native code] }".to_string();
    }
    RemoteObjectInfo {
        js_type: "function".into(),
        subtype: None,
        class_name: cn,
        description: desc,
        object_id,
        value: None,
        unserializable_value: None,
    }
}

fn inspect_v8_object(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    object_id: Option<String>,
) -> RemoteObjectInfo {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let val: Local<v8::Value> = obj.into();

    // 1. Array (including Proxy over Array)
    if is_js_array(tc, val) {
        let cn = read_ctor_name_direct(tc, obj)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Array".to_string());
        let len = get_prop_num_str(tc, obj, "length").unwrap_or_else(|| "0".to_string());
        if !tc.has_caught() {
            return RemoteObjectInfo {
                js_type: "object".into(),
                subtype: Some("array".into()),
                description: format!("{cn}({len})"),
                class_name: cn,
                object_id,
                value: None,
                unserializable_value: None,
            };
        }
        diting_runtime::tc_reset_safe!(tc);
        return fallback_object_info(object_id);
    }

    // 2. Native DOM node (direct V8 InternalField read — zero `_nid` JS lookup)
    if diting_webidl::dom_wrapper::dom_node_nid(tc, obj).is_some() {
        let node_type = get_prop_i32(tc, obj, "nodeType").unwrap_or(0);
        let tag_opt = get_prop_nonempty_str(tc, obj, "tagName");
        let cn = if node_type == 9 {
            "HTMLDocument".to_string()
        } else if node_type == 1 {
            let tag = tag_opt.as_deref().unwrap_or("Element");
            let mut chars = tag.chars();
            let first = chars.next().map(|c| c.to_string()).unwrap_or_default();
            let rest = chars.as_str().to_lowercase();
            format!("HTML{first}{rest}Element")
        } else {
            read_ctor_name_direct(tc, obj).unwrap_or_else(|| "Node".to_string())
        };
        let mut desc = if let Some(tag) = tag_opt {
            tag.to_lowercase()
        } else {
            get_prop_nonempty_str(tc, obj, "nodeName").unwrap_or_else(|| "node".to_string())
        };
        if node_type == 1 {
            if let Some(id) = get_prop_nonempty_str(tc, obj, "id") {
                desc.push('#');
                desc.push_str(&id);
            }
            if let Some(cls) = get_prop_exact_str(tc, obj, "className") {
                let parts: Vec<&str> = cls.split_whitespace().collect();
                if !parts.is_empty() {
                    desc.push('.');
                    desc.push_str(&parts.join("."));
                }
            }
        }
        if !tc.has_caught() {
            return RemoteObjectInfo {
                js_type: "object".into(),
                subtype: Some("node".into()),
                class_name: cn,
                description: desc,
                object_id,
                value: None,
                unserializable_value: None,
            };
        }
        diting_runtime::tc_reset_safe!(tc);
        return fallback_object_info(object_id);
    }

    // 3. Attr node (nodeType === 2)
    if get_prop_i32(tc, obj, "nodeType") == Some(2) {
        let desc = get_prop_val(tc, obj, "name")
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        if !tc.has_caught() {
            return RemoteObjectInfo {
                js_type: "object".into(),
                subtype: Some("node".into()),
                class_name: "Attr".into(),
                description: desc,
                object_id,
                value: None,
                unserializable_value: None,
            };
        }
        diting_runtime::tc_reset_safe!(tc);
        return fallback_object_info(object_id);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return fallback_object_info(object_id);
    }

    // 4. General object: resolve class name via own-data `constructor` walk
    //    (never invokes an accessor getter on `constructor`).
    let own = resolve_class_name_no_getter(tc, obj);
    let mut cn = if own.is_empty() {
        "Object".to_string()
    } else {
        own.clone()
    };
    let mut desc = cn.clone();
    let mut st: Option<String> = None;
    let mut stack = String::new();

    let to_string_tag = read_data_to_string_tag(tc, obj);

    if val.is_map_iterator() {
        st = Some("iterator".into());
        cn = "MapIterator".into();
        desc = cn.clone();
    } else if val.is_set_iterator() {
        st = Some("iterator".into());
        cn = "SetIterator".into();
        desc = cn.clone();
    } else if to_string_tag.as_deref() == Some("String Iterator")
        && is_real_string_iterator(tc, global, obj)
    {
        cn = "StringIterator".into();
        desc = cn.clone();
    } else if to_string_tag.as_deref() == Some("RegExp String Iterator")
        && is_real_regexp_iterator(tc, global, obj)
    {
        cn = "RegExpStringIterator".into();
        desc = cn.clone();
    } else if to_string_tag.as_deref() == Some("Array Iterator") && is_real_array_iterator(tc, obj)
    {
        cn = "Array Iterator".into();
        desc = cn.clone();
    } else if val.is_generator_object() {
        st = Some("generator".into());
        if to_string_tag.as_deref() == Some("AsyncGenerator") {
            cn = "AsyncGenerator".into();
        } else {
            cn = "Generator".into();
        }
        desc = cn.clone();
    } else if val.is_date() {
        st = Some("date".into());
        desc = val
            .to_string(tc)
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default();
    } else if val.is_reg_exp() {
        st = Some("regexp".into());
        desc = val
            .to_string(tc)
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default();
    } else if let Ok(map) = Local::<v8::Map>::try_from(val) {
        st = Some("map".into());
        desc = format!("{cn}({})", map.size());
    } else if let Ok(set) = Local::<v8::Set>::try_from(val) {
        st = Some("set".into());
        desc = format!("{cn}({})", set.size());
    } else if val.is_weak_map() {
        st = Some("weakmap".into());
    } else if val.is_weak_set() {
        st = Some("weakset".into());
    } else if val.is_promise() {
        st = Some("promise".into());
    } else if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        st = Some("arraybuffer".into());
        desc = format!("{cn}({})", ab.byte_length());
    } else if let Ok(dv) = Local::<v8::DataView>::try_from(val) {
        st = Some("dataview".into());
        desc = format!("{cn}({})", dv.byte_length());
    } else if let Ok(ta) = Local::<v8::TypedArray>::try_from(val) {
        st = Some("typedarray".into());
        desc = format!("{cn}({})", ta.length());
    } else if val.is_arguments_object() || cn == "NodeList" || cn == "HTMLCollection" {
        st = Some("array".into());
        if val.is_arguments_object() {
            cn = "Arguments".into();
        }
        let len = get_prop_num_str(tc, obj, "length").unwrap_or_else(|| "0".to_string());
        desc = format!("{cn}({len})");
    } else if to_string_tag.as_deref() == Some("DOMException") || is_error_instance(tc, global, obj)
    {
        let is_dom_exc = to_string_tag.as_deref() == Some("DOMException");
        st = Some("error".into());
        cn = if own.is_empty() { "Error".into() } else { own };
        desc = error_message_line(tc, obj, &cn);
        if !is_dom_exc && let Some(s) = try_get_prop_str(tc, val, "stack") {
            stack = s;
        }
    } else if cn == "Object"
        && let Some(named) = to_string_tag.filter(|s| !s.is_empty())
    {
        cn = named.clone();
        desc = named;
    }

    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return fallback_object_info(object_id);
    }

    if st.as_deref() == Some("error") {
        desc = stack_description(&desc, &stack);
    }

    RemoteObjectInfo {
        js_type: "object".into(),
        subtype: st,
        class_name: cn,
        description: desc,
        object_id,
        value: None,
        unserializable_value: None,
    }
}

fn fallback_object_info(object_id: Option<String>) -> RemoteObjectInfo {
    RemoteObjectInfo {
        js_type: "object".into(),
        subtype: None,
        class_name: "Object".into(),
        description: "Object".into(),
        object_id,
        value: None,
        unserializable_value: None,
    }
}

/// Inspect a thrown or rejected V8 value into Chrome's `EvalOutcome`
/// (`RemoteObjectInfo` + `ExceptionInfo`).
pub(super) fn inspect_v8_exception(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    in_promise: bool,
    object_id: Option<String>,
) -> EvalOutcome {
    let info = inspect_v8_meta(scope, val, object_id);
    let mut name = String::new();
    let mut msg = String::new();
    let mut stk = String::new();
    let mut is_err = false;
    let mut desc = "Uncaught exception".to_string();

    {
        v8::tc_scope!(let tc, scope);
        let global = tc.get_current_context().global(tc);
        if !val.is_null_or_undefined() {
            if let Ok(obj) = Local::<v8::Object>::try_from(val) {
                let is_dom_exc =
                    read_data_to_string_tag(tc, obj).as_deref() == Some("DOMException");
                let err_inst = is_error_instance(tc, global, obj);
                is_err = err_inst && !is_dom_exc;

                if let Some(n) = try_get_prop_nonempty_str(tc, obj, "name") {
                    name = n;
                } else if let Some(cn) = read_ctor_name_direct(tc, obj) {
                    name = cn;
                }
                if let Some(m) = try_get_prop_str(tc, val, "message") {
                    msg = m;
                }
                if let Some(s) = try_get_prop_str(tc, val, "stack") {
                    stk = s;
                }

                if err_inst {
                    let raw_name = try_get_prop_nonempty_str(tc, obj, "name").unwrap_or_default();
                    let mut eff_name = if !is_err && raw_name == "Error" {
                        String::new()
                    } else {
                        raw_name
                    };
                    if eff_name.is_empty() {
                        eff_name = read_ctor_name_direct(tc, obj).unwrap_or_default();
                    }
                    if eff_name.is_empty() && is_err {
                        eff_name = "Error".to_string();
                    }
                    name = eff_name;
                    msg = try_get_prop_str(tc, val, "message").unwrap_or_default();
                }
            } else {
                msg = val.to_rust_string_lossy(tc);
            }
        }
        if !tc.has_caught() {
            desc = if !msg.is_empty() {
                if !name.is_empty() {
                    format!("{name}: {msg}")
                } else {
                    msg
                }
            } else if !name.is_empty() {
                name
            } else {
                "Uncaught exception".to_string()
            };
        } else {
            diting_runtime::tc_reset_safe!(tc);
        }
    }

    EvalOutcome {
        info,
        exception: Some(ExceptionInfo {
            in_promise,
            description: desc,
            frames: page_frames(&stk),
            is_error: is_err,
        }),
    }
}

// ============================================================================
// Native Chrome `returnByValue` walker (replaces `by_value_js`)
// ============================================================================

/// Walk a held V8 value into JSON using Chrome 158's `returnByValue` rules:
/// own enumerable string properties only, getters invoked, `toJSON` ignored,
/// functions become `{}`, non-finite numbers become `null`, `-0` becomes `0`,
/// `undefined` properties omitted, bigint/symbol fail with `Plain`, cycles /
/// depth > 256 / > 100k nodes fail with `Ring`, throwing getters fail with `Throw`.
pub(super) fn v8_by_value(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Result<serde_json::Value, ByValueError> {
    if val.is_undefined() {
        return Err(ByValueError::NotHeld);
    }
    let mut stack: Vec<v8::Global<v8::Object>> = Vec::new();
    let mut nodes: usize = 0;
    let out = copy_by_value(scope, val, &mut stack, &mut nodes)?.ok_or(ByValueError::NotHeld)?;
    let encoded_len = serde_json::to_string(&out)
        .map(|s| s.len())
        .unwrap_or(usize::MAX);
    if encoded_len > MAX_BY_VALUE_JSON_CHARS {
        return Err(ByValueError::Plain);
    }
    Ok(out)
}

fn copy_by_value(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    stack: &mut Vec<v8::Global<v8::Object>>,
    nodes: &mut usize,
) -> Result<Option<serde_json::Value>, ByValueError> {
    if val.is_null() {
        return Ok(Some(serde_json::Value::Null));
    }
    if val.is_undefined() {
        return Ok(None);
    }
    if val.is_boolean() {
        return Ok(Some(serde_json::Value::Bool(val.boolean_value(scope))));
    }
    if val.is_string() {
        return Ok(Some(serde_json::Value::String(
            val.to_rust_string_lossy(scope),
        )));
    }
    if val.is_number() {
        let n = val.number_value(scope).unwrap_or(f64::NAN);
        if !n.is_finite() {
            return Ok(Some(serde_json::Value::Null));
        }
        if n == 0.0 {
            return Ok(Some(serde_json::Value::Number(0.into())));
        }
        return Ok(Some(f64_to_chrome_json(n)));
    }
    if val.is_function() {
        return Ok(Some(serde_json::Value::Object(serde_json::Map::new())));
    }
    if val.is_big_int() || val.is_symbol() {
        return Err(ByValueError::Plain);
    }
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return Err(ByValueError::Plain);
    };

    if stack
        .iter()
        .any(|s| Local::new(scope, s).strict_equals(val))
        || stack.len() >= MAX_BY_VALUE_DEPTH
    {
        return Err(ByValueError::Ring);
    }
    *nodes += 1;
    if *nodes > MAX_BY_VALUE_NODES {
        return Err(ByValueError::Ring);
    }
    stack.push(v8::Global::new(scope, obj));

    let is_arr = is_js_array(scope, val);
    v8::tc_scope!(let tc, scope);
    let args = v8::GetPropertyNamesArgsBuilder::new()
        .mode(v8::KeyCollectionMode::OwnOnly)
        .property_filter(v8::PropertyFilter::ONLY_ENUMERABLE | v8::PropertyFilter::SKIP_SYMBOLS)
        .index_filter(v8::IndexFilter::IncludeIndices)
        .build();
    let keys = obj.get_own_property_names(tc, args);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        stack.pop();
        return Err(ByValueError::Throw);
    }

    let result = if is_arr {
        let mut arr_out: Vec<serde_json::Value> = Vec::new();
        if let Some(keys) = keys {
            let len = keys.length();
            for i in 0..len {
                let Some(k) = keys.get_index(tc, i) else {
                    continue;
                };
                let child = obj.get(tc, k);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    stack.pop();
                    return Err(ByValueError::Throw);
                }
                let Some(child) = child else {
                    continue;
                };
                let copied = match copy_by_value(tc, child, stack, nodes) {
                    Ok(v) => v,
                    Err(e) => {
                        stack.pop();
                        return Err(e);
                    }
                };
                if let Some(copied) = copied
                    && let Ok(idx) = k.to_rust_string_lossy(tc).parse::<usize>()
                {
                    if idx >= arr_out.len() {
                        arr_out.resize(idx + 1, serde_json::Value::Null);
                    }
                    arr_out[idx] = copied;
                }
            }
        }
        serde_json::Value::Array(arr_out)
    } else {
        let mut map_out = serde_json::Map::new();
        if let Some(keys) = keys {
            let len = keys.length();
            for i in 0..len {
                let Some(k) = keys.get_index(tc, i) else {
                    continue;
                };
                let child = obj.get(tc, k);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    stack.pop();
                    return Err(ByValueError::Throw);
                }
                let Some(child) = child else {
                    continue;
                };
                let copied = match copy_by_value(tc, child, stack, nodes) {
                    Ok(v) => v,
                    Err(e) => {
                        stack.pop();
                        return Err(e);
                    }
                };
                if let Some(copied) = copied {
                    map_out.insert(k.to_rust_string_lossy(tc), copied);
                }
            }
        }
        serde_json::Value::Object(map_out)
    };

    stack.pop();
    Ok(Some(result))
}

/// Convert a local V8 value to `serde_json::Value` using the same rules as
/// [`JsRuntime::v8_to_json`].
pub(super) fn v8_local_to_json(
    scope: &mut v8::PinScope<'_, '_>,
    local: Local<'_, v8::Value>,
) -> serde_json::Value {
    if local.is_undefined() || local.is_null() {
        return serde_json::Value::Null;
    }
    if local.is_boolean() {
        return serde_json::Value::Bool(local.boolean_value(scope));
    }
    if local.is_number() {
        let n = local.number_value(scope).unwrap_or(0.0);
        return serde_json::json!(n);
    }
    if local.is_string() {
        return serde_json::Value::String(local.to_rust_string_lossy(scope));
    }
    let global = scope.get_current_context().global(scope);
    if let Some(json_obj) = get_prop_obj(scope, global, "JSON")
        && let Some(stringify_fn) = get_prop_fn(scope, json_obj, "stringify")
    {
        v8::tc_scope!(let tc, scope);
        if let Some(result) = stringify_fn.call(tc, json_obj.into(), &[local])
            && !tc.has_caught()
        {
            let json_str = result.to_rust_string_lossy(tc);
            if let Ok(val) = serde_json::from_str(&json_str) {
                return val;
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    serde_json::Value::String(local.to_rust_string_lossy(scope))
}

// ============================================================================
// Private V8 helper utilities
// ============================================================================

fn f64_to_chrome_json(n: f64) -> serde_json::Value {
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        serde_json::Value::Number((n as i64).into())
    } else {
        serde_json::Number::from_f64(n)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null)
    }
}

fn is_js_array(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    if val.is_array() {
        return true;
    }
    let mut cur = val;
    for _ in 0..32 {
        let Ok(px) = Local::<v8::Proxy>::try_from(cur) else {
            break;
        };
        if px.is_revoked() {
            return false;
        }
        cur = px.get_target(scope);
        if cur.is_array() {
            return true;
        }
    }
    false
}

fn get_prop_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name)?;
    obj.get(scope, k.into())
}

fn get_prop_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    get_prop_val(scope, obj, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn get_prop_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop_val(scope, obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

fn get_prop_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<i32> {
    let v = get_prop_val(scope, obj, name)?;
    v.is_number().then(|| v.int32_value(scope)).flatten()
}

fn get_prop_exact_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let v = get_prop_val(scope, obj, name)?;
    v.is_string().then(|| v.to_rust_string_lossy(scope))
}

fn get_prop_nonempty_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop_exact_str(scope, obj, name).filter(|s| !s.is_empty())
}

fn get_prop_num_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let v = get_prop_val(scope, obj, name)?;
    Some(v.to_rust_string_lossy(scope))
}

fn try_get_prop_str(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    name: &str,
) -> Option<String> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    v8::tc_scope!(let tc, scope);
    let out = get_prop_exact_str(tc, obj, name);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    out
}

fn try_get_prop_nonempty_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let out = get_prop_nonempty_str(tc, obj, name);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    out
}

fn read_ctor_name_direct(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let ctor = get_prop_obj(tc, obj, "constructor")?;
    let name = get_prop_exact_str(tc, ctor, "name");
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    name
}

/// Walk the prototype chain reading `key` ONLY as a data property (accessors
/// return `None` without invoking getters).
fn data_prop_walk(
    scope: &mut v8::PinScope<'_, '_>,
    start: Local<'_, v8::Object>,
    key: Local<'_, v8::Name>,
) -> Option<v8::Global<v8::Value>> {
    let mut cur = v8::Global::new(scope, start);
    for _ in 0..64 {
        v8::tc_scope!(let tc, scope);
        let cur_local = Local::new(tc, &cur);
        let desc_val = cur_local.get_own_property_descriptor(tc, key);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            return None;
        }
        if let Some(desc_obj) = desc_val.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            let has_get = get_prop_val(tc, desc_obj, "get").is_some_and(|v| !v.is_undefined());
            let has_set = get_prop_val(tc, desc_obj, "set").is_some_and(|v| !v.is_undefined());
            if has_get || has_set {
                return None;
            }
            return get_prop_val(tc, desc_obj, "value").map(|v| v8::Global::new(tc, v));
        }
        let next = cur_local
            .get_prototype(tc)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|p| v8::Global::new(tc, p));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            return None;
        }
        cur = next?;
    }
    None
}

fn resolve_class_name_no_getter(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> String {
    let Some(ctor_key) = v8::String::new(scope, "constructor") else {
        return String::new();
    };
    let Some(ctor_global) = data_prop_walk(scope, obj, ctor_key.into()) else {
        return String::new();
    };
    let mut cur_ctor = Local::new(scope, &ctor_global);
    for _ in 0..64 {
        if !cur_ctor.is_function() {
            break;
        }
        let Ok(ctor_obj) = Local::<v8::Object>::try_from(cur_ctor) else {
            break;
        };
        if let Some(name) = try_get_prop_nonempty_str(scope, ctor_obj, "name") {
            return name;
        }
        match ctor_obj.get_prototype(scope) {
            Some(p) => cur_ctor = p,
            None => break,
        }
    }
    String::new()
}

fn read_data_to_string_tag(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<String> {
    let sym = v8::Symbol::get_to_string_tag(scope);
    let val_g = data_prop_walk(scope, obj, sym.into())?;
    let val = Local::new(scope, &val_g);
    val.is_string().then(|| val.to_rust_string_lossy(scope))
}

fn proto_chain_contains(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    needle: Local<'_, v8::Object>,
) -> bool {
    let needle_v: Local<v8::Value> = needle.into();
    v8::tc_scope!(let tc, scope);
    let mut cur = obj;
    for _ in 0..64 {
        let proto = cur.get_prototype(tc);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            return false;
        }
        let Some(p) = proto.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
            return false;
        };
        if p.strict_equals(needle_v) {
            return true;
        }
        cur = p;
    }
    false
}

fn is_error_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let val: Local<v8::Value> = obj.into();
    if val.is_native_error() {
        return true;
    }
    let Some(err_proto) =
        get_prop_obj(scope, global, "Error").and_then(|c| get_prop_obj(scope, c, "prototype"))
    else {
        return false;
    };
    proto_chain_contains(scope, obj, err_proto)
}

fn error_message_line(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    head: &str,
) -> String {
    let n = try_get_prop_nonempty_str(scope, obj, "name")
        .filter(|s| s != "Error")
        .unwrap_or_else(|| head.to_string());
    let val: Local<v8::Value> = obj.into();
    match try_get_prop_str(scope, val, "message").filter(|s| !s.is_empty()) {
        Some(m) => format!("{n}: {m}"),
        None => n,
    }
}

fn is_real_array_iterator(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    v8::tc_scope!(let tc, scope);
    let arr = v8::Array::new(tc, 0);
    let sym = v8::Symbol::get_iterator(tc);
    let Some(it_fn) = arr
        .get(tc, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let Some(sample) = it_fn
        .call(tc, arr.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(proto) = sample
        .get_prototype(tc)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    proto_chain_contains(tc, obj, proto)
}

fn is_real_string_iterator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let sym = v8::Symbol::get_iterator(tc);
    let Some(it_fn) = get_prop_obj(tc, global, "String")
        .and_then(|s| get_prop_obj(tc, s, "prototype"))
        .and_then(|p| p.get(tc, sym.into()))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let empty: Local<v8::Value> = v8::String::empty(tc).into();
    let Some(sample) = it_fn
        .call(tc, empty, &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(proto) = sample
        .get_prototype(tc)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    proto_chain_contains(tc, obj, proto)
}

fn is_real_regexp_iterator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let Some(ma_fn) = get_prop_obj(tc, global, "String")
        .and_then(|s| get_prop_obj(tc, s, "prototype"))
        .and_then(|p| get_prop_fn(tc, p, "matchAll"))
    else {
        return false;
    };
    let (Some(re_ctor), Some(pat), Some(flags)) = (
        get_prop_fn(tc, global, "RegExp"),
        v8::String::new(tc, "a"),
        v8::String::new(tc, "g"),
    ) else {
        return false;
    };
    let Some(re) = re_ctor.new_instance(tc, &[pat.into(), flags.into()]) else {
        return false;
    };
    let empty: Local<v8::Value> = v8::String::empty(tc).into();
    let Some(sample) = ma_fn
        .call(tc, empty, &[re.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(proto) = sample
        .get_prototype(tc)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    proto_chain_contains(tc, obj, proto)
}
