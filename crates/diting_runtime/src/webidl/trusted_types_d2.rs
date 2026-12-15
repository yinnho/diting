//! W3C Trusted Types core enforcement engine, default-policy evaluation,
//! attribute/property type mappings, `[[ScriptText]]` checks, and V8
//! `eval`/`Function`/`WebAssembly` codegen callbacks.

use std::cell::Cell;

use super::blob_form_d1e::{get_prop, v8_str};
use super::convert::throw_type_error;
use super::html_insert_d1l::{read_tt_kind, read_tt_val_string, read_tt_val_v8_str};
use super::worker_d1m::call_method;
use v8::Local;

pub(super) const PRIV_SCRIPT_TEXT: &str = "diting#tt_script_text";
pub(super) const PRIV_SVG_SCRIPT_HREF: &str = "diting#svg_script_href";
const PRIV_CRYPTO_NONCE: &str = "diting#crypto_nonce";
const PRIV_TT_DEFAULT_POLICY: &str = "diting.tt.defaultPolicy";

thread_local! {
    static SKIP_ATTR_TT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

struct SkipAttrTtGuard;
impl Drop for SkipAttrTtGuard {
    fn drop(&mut self) {
        SKIP_ATTR_TT_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

pub(crate) fn with_skip_attr_tt_check<R>(f: impl FnOnce() -> R) -> R {
    SKIP_ATTR_TT_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
    let _g = SkipAttrTtGuard;
    f()
}

pub(crate) fn is_skip_attr_tt_check() -> bool {
    SKIP_ATTR_TT_DEPTH.with(|c| c.get() > 0)
}

pub(crate) enum EvalDefaultPolicyResult {
    Allowed(String),
    Rejected,
    Threw,
}

pub(super) fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn get_crypto_nonce_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::String>> {
    let pk = priv_key(scope, PRIV_CRYPTO_NONCE);
    if el.has_private(scope, pk) != Some(true) {
        return None;
    }
    el.get_private(scope, pk)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
}

pub(crate) fn set_crypto_nonce_slot(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key(scope, PRIV_CRYPTO_NONCE);
    let _ = el.set_private(scope, pk, val);
}

pub(crate) fn tt_type_name(kind: i32) -> &'static str {
    match kind {
        0 => "TrustedHTML",
        1 => "TrustedScript",
        _ => "TrustedScriptURL",
    }
}

/// W3C Trusted Types attribute type mapping (single source of truth for
/// `getAttributeType`, `setAttribute`, `setAttributeNS`, `setAttributeNode`,
/// and `Attr.prototype.{value,textContent,nodeValue}`).
pub(crate) fn tt_attr_expected_kind(
    tag_lower: &str,
    attr_lower: &str,
    elem_ns: Option<&str>,
    attr_ns: Option<&str>,
) -> Option<i32> {
    let is_html = matches!(
        elem_ns,
        None | Some("") | Some("http://www.w3.org/1999/xhtml")
    );
    let is_svg = elem_ns == Some("http://www.w3.org/2000/svg");
    let is_null_attr_ns = matches!(attr_ns, None | Some(""));
    let is_xlink_ns = attr_ns == Some("http://www.w3.org/1999/xlink");

    if (is_html || is_svg) && is_null_attr_ns && attr_lower.starts_with("on") {
        return Some(1);
    }
    if is_html && is_null_attr_ns {
        if tag_lower == "iframe" && attr_lower == "srcdoc" {
            return Some(0);
        }
        if tag_lower == "script" && attr_lower == "src" {
            return Some(2);
        }
    }
    if is_svg && tag_lower == "script" && (is_null_attr_ns || is_xlink_ns) && attr_lower == "href" {
        return Some(2);
    }
    None
}

/// W3C Trusted Types property type mapping (single source of truth for
/// `getPropertyType`). Legacy `embed[src]` and `object[data|codebase]` removed.
pub(crate) fn tt_prop_expected_kind(
    tag_lower: &str,
    prop: &str,
    elem_ns: Option<&str>,
) -> Option<i32> {
    let is_html = matches!(
        elem_ns,
        None | Some("") | Some("http://www.w3.org/1999/xhtml")
    );
    if !is_html {
        return None;
    }
    match prop {
        "innerHTML" | "outerHTML" => Some(0),
        "srcdoc" if tag_lower == "iframe" => Some(0),
        "text" | "textContent" | "innerText" if tag_lower == "script" => Some(1),
        "src" if tag_lower == "script" => Some(2),
        _ => None,
    }
}

pub(crate) fn tt_sink_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> i32 {
    v8::tc_scope!(let tc, scope);
    let flags = get_prop(tc, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(tc, ops, "op_csp_tt_sink_required", &[]))
        .and_then(|v| v.int32_value(tc))
        .unwrap_or(0);
    if tc.has_caught() {
        tc.reset();
    }
    flags
}

pub(crate) fn record_tt_violation_and_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sink_name: &str,
    val_sample: &str,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ops) =
        get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (file, line, col) = super::csp_report_d2::capture_js_callsite(tc);
    let sv = v8_str(tc, sink_name);
    let vv = v8_str(tc, val_sample);
    let fv = v8_str(tc, &file);
    let lv = v8::Integer::new_from_unsigned(tc, line);
    let cv = v8::Integer::new_from_unsigned(tc, col);
    let _ = call_method(
        tc,
        ops,
        "op_csp_tt_sink_violation",
        &[sv.into(), vv.into(), fv.into(), lv.into(), cv.into()],
    );
    if tc.has_caught() {
        tc.reset();
    }
    super::csp_report_d2::flush_csp_violations(tc, global);
}

fn find_default_policy_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
) -> Option<Local<'s, v8::Function>> {
    let tt = get_prop(scope, global, "trustedTypes")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let def_priv = priv_key(scope, PRIV_TT_DEFAULT_POLICY);
    let def_pol = tt
        .get_private(scope, def_priv)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sym_k = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, sym_k);
    let rec = def_pol
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let slot_k = match kind {
        0 => "html",
        1 => "script",
        _ => "url",
    };
    get_prop(scope, rec, slot_k).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

fn invoke_default_policy_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    input_str: &str,
    sink_name: &str,
) -> EvalDefaultPolicyResult {
    let Some(cb_fn) = find_default_policy_cb(scope, global, kind) else {
        return EvalDefaultPolicyResult::Rejected;
    };
    let in_v = v8_str(scope, input_str);
    let ty_v = v8_str(scope, tt_type_name(kind));
    let sk_v = v8_str(scope, sink_name);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let Some(res) = cb_fn.call(scope, undef, &[in_v.into(), ty_v.into(), sk_v.into()]) else {
        return EvalDefaultPolicyResult::Threw;
    };
    if res.is_null_or_undefined() {
        return EvalDefaultPolicyResult::Rejected;
    }
    let Some(res_s) = res.to_string(scope) else {
        return EvalDefaultPolicyResult::Threw;
    };
    EvalDefaultPolicyResult::Allowed(res_s.to_rust_string_lossy(scope))
}

pub(crate) fn get_trusted_type_compliant_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    expected_kind: i32,
    input: Local<'_, v8::Value>,
    sink_name: &str,
) -> Option<(Local<'s, v8::String>, bool)> {
    get_trusted_type_compliant_string_ex(scope, global, expected_kind, input, sink_name, false)
}

pub(super) fn get_trusted_type_compliant_string_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    expected_kind: i32,
    input: Local<'_, v8::Value>,
    sink_name: &str,
    legacy_null_to_empty: bool,
) -> Option<(Local<'s, v8::String>, bool)> {
    if let Ok(obj) = Local::<v8::Object>::try_from(input) {
        if read_tt_kind(scope, obj) == Some(expected_kind) {
            return Some((read_tt_val_v8_str(scope, obj), true));
        }
    }
    let raw_v8 = if legacy_null_to_empty && input.is_null() {
        v8::String::empty(scope)
    } else {
        input.to_string(scope)?
    };
    let flags = tt_sink_flags(scope, global);
    if flags == 0 {
        return Some((raw_v8, false));
    }
    let enforced = (flags & 1) != 0;
    let raw_str = raw_v8.to_rust_string_lossy(scope);
    match invoke_default_policy_raw(scope, global, expected_kind, &raw_str, sink_name) {
        EvalDefaultPolicyResult::Allowed(out) => {
            let out_s = v8::String::new(scope, &out).unwrap_or_else(|| v8::String::empty(scope));
            Some((out_s, enforced))
        }
        EvalDefaultPolicyResult::Threw => None,
        EvalDefaultPolicyResult::Rejected => {
            record_tt_violation_and_flush(scope, global, sink_name, &raw_str);
            if enforced {
                throw_type_error(
                    scope,
                    &format!(
                        "This document requires '{}' assignment.",
                        tt_type_name(expected_kind)
                    ),
                );
                None
            } else {
                Some((raw_v8, false))
            }
        }
    }
}

pub(crate) fn check_element_attribute_tt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_local_lower: &str,
    attr_ns: Option<&str>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let tag_lower = get_prop(scope, el, "localName")
        .or_else(|| get_prop(scope, el, "tagName"))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let elem_ns = get_prop(scope, el, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let Some(kind) =
        tt_attr_expected_kind(&tag_lower, attr_local_lower, elem_ns.as_deref(), attr_ns)
    else {
        return val.to_string(scope);
    };
    let sink = if attr_local_lower.starts_with("on") {
        format!("Element {attr_local_lower}")
    } else if tag_lower == "iframe" {
        "HTMLIFrameElement srcdoc".to_string()
    } else if elem_ns.as_deref() == Some("http://www.w3.org/2000/svg") {
        "SVGScriptElement href".to_string()
    } else {
        "HTMLScriptElement src".to_string()
    };
    get_trusted_type_compliant_string(scope, global, kind, val, &sink).map(|(s, _)| s)
}

pub(crate) fn check_script_text_on_prepare<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
    code_v: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if tt_sink_flags(scope, global) == 0 {
        return Some(code_v);
    }
    let cur_str = code_v.to_rust_string_lossy(scope);
    let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
    if script.has_private(scope, pk) == Some(true) {
        if let Some(saved) = script.get_private(scope, pk).filter(|v| v.is_string()) {
            if saved.to_rust_string_lossy(scope) == cur_str {
                return Some(code_v);
            }
        }
    }
    let elem_ns = get_prop(scope, script, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let sink = if elem_ns.as_deref() == Some("http://www.w3.org/2000/svg") {
        "SVGScriptElement text"
    } else {
        "HTMLScriptElement text"
    };
    let out_opt = {
        v8::tc_scope!(let tc, scope);
        let r = get_trusted_type_compliant_string(tc, global, 1, code_v, sink)
            .map(|(s, _)| s.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    out_opt.map(|s| v8_str(scope, &s).into())
}

pub(super) fn is_script_element(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, obj, "localName")
        .or_else(|| get_prop(scope, obj, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("script"))
}

fn decode_js_url_body(raw_trimmed: &str) -> Option<String> {
    if !raw_trimmed.to_ascii_lowercase().starts_with("javascript:") {
        return None;
    }
    let bytes = &raw_trimmed.as_bytes()["javascript:".len()..];
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(a), Some(b)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

pub(super) fn check_javascript_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_trimmed: &str,
    sink_name: &str,
) -> Option<String> {
    let body = decode_js_url_body(raw_trimmed)?;
    let flags = tt_sink_flags(scope, global);
    let mut final_body = body.clone();
    if flags != 0 {
        let enforced = (flags & 1) != 0;
        let outcome = {
            v8::tc_scope!(let tc, scope);
            let r = invoke_default_policy_raw(tc, global, 1, &body, sink_name);
            if tc.has_caught() {
                tc.reset();
                EvalDefaultPolicyResult::Threw
            } else {
                r
            }
        };
        match outcome {
            EvalDefaultPolicyResult::Allowed(new_body) => final_body = new_body,
            EvalDefaultPolicyResult::Threw => return None,
            EvalDefaultPolicyResult::Rejected => {
                record_tt_violation_and_flush(scope, global, sink_name, &body);
                if enforced {
                    return None;
                }
            }
        }
    }
    if !super::csp_report_d2::check_element_csp(scope, global, "script-attr", "", &final_body) {
        return None;
    }
    Some(format!("javascript:{final_body}"))
}

// ---- V8 eval / Function / WASM codegen callbacks (called from vm.rs) ----

fn read_eval_gate_state(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i32 {
    v8::tc_scope!(let tc, scope);
    let st = get_prop(tc, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(tc, ops, "op_csp_eval_gate_state", &[]))
        .and_then(|v| v.int32_value(tc))
        .unwrap_or(0);
    if tc.has_caught() {
        tc.reset();
    }
    st
}

/// True when the immediate JS caller is the engine's own `JsRuntime::evaluate` /
/// CDP `Runtime.evaluate` / `Runtime.callFunctionOn` trampoline (`eval_code.rs`),
/// so host probes (`settle_quiet`, CDP eval) are not blocked by page CSP while
/// user `eval`/`Function` calls *inside* evaluated expressions are still gated.
fn is_engine_eval_trampoline(scope: &mut v8::PinScope<'_, '_>) -> bool {
    let Some(trace) = v8::StackTrace::current_stack_trace(scope, 1) else {
        return false;
    };
    if trace.get_frame_count() < 1 {
        return false;
    }
    let Some(frame) = trace.get_frame(scope, 0) else {
        return false;
    };
    let Some(name) = frame.get_script_name(scope) else {
        return false;
    };
    matches!(
        name.to_rust_string_lossy(scope).as_str(),
        "<eval>" | "<eval-remote>" | "<callFnAsync>" | "<callFnRemote>"
    )
}

pub(crate) fn evaluate_codegen_from_strings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: Local<'s, v8::Value>,
    is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    let allow_as_is = || v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed: true,
        modified_source: None,
    };
    let deny = || v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed: false,
        modified_source: None,
    };
    if source.is_string() && is_engine_eval_trampoline(scope) {
        return allow_as_is();
    }
    let global = scope.get_current_context().global(scope);

    // 1. Direct `TrustedScript` passed to `eval(ts)`: unwrap even with no CSP.
    if let Ok(obj) = Local::<v8::Object>::try_from(source) {
        if read_tt_kind(scope, obj) == Some(1) {
            let inner = read_tt_val_string(scope, obj);
            if !super::csp_report_d2::check_eval_csp(scope, global, false, true, &inner) {
                return deny();
            }
            return v8::ModifyCodeGenerationFromStringsResult {
                codegen_allowed: true,
                modified_source: v8::String::new(scope, &inner),
            };
        }
    }
    // 2. Non-string, non-TrustedScript (`eval(42)`, `eval(trustedHTML)`): return unchanged.
    if !source.is_string() {
        return allow_as_is();
    }
    // 3. Fast path: zero overhead when no CSP eval or TT policy is active.
    let gate_state = read_eval_gate_state(scope, global);
    if gate_state == 0 {
        return allow_as_is();
    }

    let tt_enforced = (gate_state & 2) != 0;
    let tt_ro = (gate_state & 4) != 0;
    let all_trusted = is_code_like || crate::vm::is_trusted_function_args(scope);
    let in_fn_ctor = crate::vm::is_in_function_ctor(scope);
    let sink_name = if in_fn_ctor { "Function" } else { "eval" };
    let raw_src = source.to_rust_string_lossy(scope);
    // V8 wraps synthesized `new Function(...)` source in outer `(...)`, while
    // Trusted Types §4.3.2 passes the unwrapped `"function anonymous(\n) {\n...\n}"`
    // string to `defaultPolicy.createScript` and violation reports.
    let (wrapped_fn, src_str) = if in_fn_ctor && raw_src.starts_with('(') && raw_src.ends_with(')')
    {
        (true, raw_src[1..raw_src.len() - 1].to_string())
    } else {
        (false, raw_src)
    };
    let mut is_trusted_script = all_trusted;
    let mut final_str = src_str.clone();
    let mut modified_str: Option<String> = None;

    if (tt_enforced || tt_ro) && !all_trusted {
        match invoke_default_policy_raw(scope, global, 1, &src_str, sink_name) {
            EvalDefaultPolicyResult::Allowed(out) => {
                is_trusted_script = true;
                if out != src_str {
                    modified_str = Some(if wrapped_fn {
                        format!("({out})")
                    } else {
                        out.clone()
                    });
                }
                final_str = out;
            }
            EvalDefaultPolicyResult::Threw => return deny(),
            EvalDefaultPolicyResult::Rejected => {
                record_tt_violation_and_flush(scope, global, sink_name, &src_str);
                if tt_enforced {
                    return deny();
                }
            }
        }
    }

    if !super::csp_report_d2::check_eval_csp(scope, global, false, is_trusted_script, &final_str) {
        return deny();
    }
    v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed: true,
        modified_source: modified_str.and_then(|s| v8::String::new(scope, &s)),
    }
}

pub(crate) fn evaluate_wasm_codegen(
    scope: &mut v8::PinScope<'_, '_>,
    source: Local<'_, v8::String>,
) -> bool {
    let global = scope.get_current_context().global(scope);
    if (read_eval_gate_state(scope, global) & 1) == 0 {
        return true;
    }
    let sample = source.to_rust_string_lossy(scope);
    super::csp_report_d2::check_eval_csp(scope, global, true, false, &sample)
}
