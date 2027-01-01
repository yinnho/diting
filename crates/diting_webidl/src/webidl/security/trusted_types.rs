//! W3C Trusted Types core enforcement engine, default-policy evaluation,
//! attribute/property type mappings, `[[ScriptText]]` checks, and V8
//! `eval`/`Function`/`WebAssembly` codegen callbacks.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, idx_obj, istr, owner_doc_get, priv_get, priv_get_fn,
    priv_get_map, priv_get_obj, prop_bool, prop_fn, prop_obj, prop_str, prop_u32, set_prop_bool,
    set_prop_str, tc_reset_safe,
};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::webidl::core::convert::throw_type_error_in_caller_realm as throw_type_error;
pub(crate) use crate::webidl::core::v8_util::priv_key;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::html::html_insert::{read_tt_kind, read_tt_val_string, read_tt_val_v8_str};
use crate::webidl::worker::worker_core::call_method;
use v8::Local;

pub(crate) const PRIV_SCRIPT_TEXT: &str = "diting#tt_script_text";
pub(crate) const PRIV_SCRIPT_TAINTED: &str = "diting#tt_script_tainted";
pub(crate) const PRIV_SVG_SCRIPT_HREF: &str = "diting#svg_script_href";
const PRIV_CRYPTO_NONCE: &str = "diting#crypto_nonce";
const PRIV_TT_DEFAULT_POLICY: &str = "diting.tt.defaultPolicy";

static ACTIVE_SKIP_ATTR_TT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_SKIP_DOC_TT_POLICY: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TT_SKIP_TLS: (Cell<u32>, Cell<u32>) = const { (Cell::new(0), Cell::new(0)) };
}

struct TtSkipGuard(u32, bool, Option<&'static AtomicUsize>);
impl Drop for TtSkipGuard {
    fn drop(&mut self) {
        TT_SKIP_TLS.with(|s| {
            if self.1 {
                s.1.set(self.0)
            } else {
                s.0.set(self.0)
            }
        });
        if let Some(ctr) = self.2 {
            ctr.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn with_skip_attr_tt_check<R>(f: impl FnOnce() -> R) -> R {
    ACTIVE_SKIP_ATTR_TT.fetch_add(1, Ordering::Relaxed);
    let prev = TT_SKIP_TLS.with(|s| s.0.replace(s.0.get().saturating_add(1)));
    let _g = TtSkipGuard(prev, false, Some(&ACTIVE_SKIP_ATTR_TT));
    f()
}

pub(crate) fn with_attr_tt_check_enabled<R>(f: impl FnOnce() -> R) -> R {
    let prev = TT_SKIP_TLS.with(|s| s.0.replace(0));
    let _g = TtSkipGuard(prev, false, None);
    f()
}

#[inline(always)]
pub(crate) fn is_skip_attr_tt_check() -> bool {
    ACTIVE_SKIP_ATTR_TT.load(Ordering::Relaxed) != 0 && TT_SKIP_TLS.with(|s| s.0.get() > 0)
}

pub(crate) fn with_skip_doc_tt_policy_check<R>(f: impl FnOnce() -> R) -> R {
    ACTIVE_SKIP_DOC_TT_POLICY.fetch_add(1, Ordering::Relaxed);
    let prev = TT_SKIP_TLS.with(|s| s.1.replace(s.1.get().saturating_add(1)));
    let _g = TtSkipGuard(prev, true, Some(&ACTIVE_SKIP_DOC_TT_POLICY));
    f()
}

pub(crate) enum EvalDefaultPolicyResult {
    Allowed(String),
    Rejected,
    Threw,
}

pub(crate) fn get_crypto_nonce_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::String>> {
    let pk = priv_key(scope, PRIV_CRYPTO_NONCE);
    if el.has_private(scope, pk) != Some(true) {
        return None;
    }
    el.get_private(scope, pk).and_then(as_str)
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

/// Detect V8's synthesized `Function` / `AsyncFunction` / `GeneratorFunction` /
/// `AsyncGeneratorFunction` constructor wrapper when invoked from a bare child
/// context (e.g. `SharedWorker` or iframe) whose intrinsics aren't wrapped by
/// `trusted_types_sinks`.
fn is_v8_synthesized_fn_ctor(raw: &str) -> bool {
    raw.ends_with(')')
        && (raw.starts_with("(function anonymous(")
            || raw.starts_with("(async function anonymous(")
            || raw.starts_with("(function* anonymous(")
            || raw.starts_with("(async function* anonymous("))
}

/// Sorted allowlist of HTML/SVG/MathML event handler content attributes
/// (`GlobalEventHandlers`, `WindowEventHandlers`, `HTMLMediaElement`,
/// `SVGAnimationElement`, plus `fullscreen` / pointer / webkit handlers).
#[rustfmt::skip]
const EVENT_HANDLER_CONTENT_ATTRS: &[&str] = &[
    "onabort", "onafterprint", "onanimationcancel", "onanimationend", "onanimationiteration",
    "onanimationstart", "onauxclick", "onbeforecopy", "onbeforecut", "onbeforeinput",
    "onbeforematch", "onbeforepaste", "onbeforeprint", "onbeforetoggle", "onbeforeunload",
    "onbeforexrselect", "onbegin", "onblur", "oncancel", "oncanplay", "oncanplaythrough",
    "onchange", "onclick", "onclose", "oncommand", "oncontentvisibilityautostatechange",
    "oncontextlost", "oncontextmenu", "oncontextrestored", "oncopy", "oncuechange", "oncut",
    "ondblclick", "ondrag", "ondragend", "ondragenter", "ondragleave", "ondragover",
    "ondragstart", "ondrop", "ondurationchange", "onemptied", "onencrypted", "onend", "onended",
    "onerror", "onfencedtreeclick", "onfocus", "onformdata", "onfullscreenchange",
    "onfullscreenerror", "ongamepadconnected", "ongamepaddisconnected", "ongotpointercapture",
    "onhashchange", "oninput", "oninstallresult", "oninvalid", "onkeydown", "onkeypress",
    "onkeyup", "onlanguagechange", "onload", "onloadeddata", "onloadedmetadata", "onloadstart",
    "onlostpointercapture", "onmessage", "onmessageerror", "onmousedown", "onmouseenter",
    "onmouseleave", "onmousemove", "onmouseout", "onmouseover", "onmouseup", "onmousewheel",
    "onoffline", "ononline", "onopenerchange", "onoverscrollcancel", "onoverscrollchanging",
    "onoverscrollend", "onoverscrollstart", "onpagehide", "onpagereveal", "onpageshow",
    "onpageswap", "onpaste", "onpause", "onplay", "onplaying", "onpointercancel",
    "onpointerdown", "onpointerenter", "onpointerleave", "onpointermove", "onpointerout",
    "onpointerover", "onpointerrawupdate", "onpointerup", "onpopstate", "onportalactivate",
    "onprogress", "onratechange", "onrejectionhandled", "onrepeat", "onreset", "onresize",
    "onscroll", "onscrollend", "onscrollsnapchange", "onscrollsnapchanging", "onsearch",
    "onsecuritypolicyviolation", "onseeked", "onseeking", "onselect", "onselectionchange",
    "onselectstart", "onslotchange", "onsnapchanged", "onsnapchanging", "onstalled",
    "onstorage", "onsubmit", "onsuspend", "ontimeupdate", "ontoggle", "ontouchcancel",
    "ontouchend", "ontouchmove", "ontouchstart", "ontransitioncancel", "ontransitionend",
    "ontransitionrun", "ontransitionstart", "onunhandledrejection", "onunload",
    "onvolumechange", "onwaiting", "onwaitingforkey", "onwebkitanimationend",
    "onwebkitanimationiteration", "onwebkitanimationstart", "onwebkitfullscreenchange",
    "onwebkitfullscreenerror", "onwebkittransitionend", "onwheel",
];

fn is_event_handler_content_attr(attr_lower: &str) -> bool {
    EVENT_HANDLER_CONTENT_ATTRS
        .binary_search(&attr_lower)
        .is_ok()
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
    let is_mathml = elem_ns == Some("http://www.w3.org/1998/Math/MathML");
    let is_null_attr_ns = matches!(attr_ns, None | Some(""));
    let is_xlink_ns = attr_ns == Some("http://www.w3.org/1999/xlink");

    if (is_html || is_svg || is_mathml)
        && is_null_attr_ns
        && is_event_handler_content_attr(attr_lower)
    {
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

const PRIV_SVG_SCRIPTS_SEEDED: &str = "diting#tt_svg_scripts_seeded";

pub(crate) fn seed_parser_svg_scripts_once(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let seeded_pk = priv_key(scope, PRIV_SVG_SCRIPTS_SEEDED);
    if global.has_private(scope, seeded_pk) == Some(true) {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(doc) = prop_obj(tc, global, "document") else {
        return;
    };
    let ready = prop_str(tc, doc, "readyState").unwrap_or_default();
    let sel = v8_str(tc, "script");
    let Some(list) = call_method(tc, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };
    let len = prop_u32(tc, list, "length").unwrap_or(0);
    if len == 0 && ready == "loading" {
        return;
    }
    if ready != "loading" {
        let tv = v8::Boolean::new(tc, true);
        let _ = global.set_private(tc, seeded_pk, tv.into());
    }
    let st_pk = priv_key(tc, PRIV_SCRIPT_TEXT);
    let taint_pk = priv_key(tc, PRIV_SCRIPT_TAINTED);
    for i in 0..len {
        let Some(el) = idx_obj(tc, list, i) else {
            continue;
        };
        if el.has_private(tc, st_pk) == Some(true) || el.has_private(tc, taint_pk) == Some(true) {
            continue;
        }
        if let Some(txt) = get_prop(tc, el, "textContent").filter(|v| v.is_string()) {
            let _ = el.set_private(tc, st_pk, txt);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(crate) fn tt_sink_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> i32 {
    if crate::webidl::security::csp_report::layout_host_has_doc_csp(scope) == Some(false) {
        return 0;
    }
    v8::tc_scope!(let tc, scope);
    let flags = prop_obj(tc, global, "_OPS")
        .and_then(|ops| call_method(tc, ops, "op_csp_tt_sink_required", &[]))
        .and_then(|v| v.int32_value(tc))
        .unwrap_or(0);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    if flags != 0 {
        seed_parser_svg_scripts_once(tc, global);
    }
    flags
}

pub(crate) fn capture_js_callsite(scope: &mut v8::PinScope<'_, '_>) -> (String, u32, u32) {
    capture_js_callsite_inner(scope, true)
}

pub(crate) fn capture_js_callsite_raw(scope: &mut v8::PinScope<'_, '_>) -> (String, u32, u32) {
    capture_js_callsite_inner(scope, false)
}

fn capture_js_callsite_inner(scope: &mut v8::PinScope<'_, '_>, adjust: bool) -> (String, u32, u32) {
    let Some(trace) = v8::StackTrace::current_stack_trace(scope, 8) else {
        return (String::new(), 0, 0);
    };
    for i in 0..trace.get_frame_count().min(8) {
        let Some(frame) = trace.get_frame(scope, i) else {
            continue;
        };
        let line = frame.get_line_number();
        if line == 0 {
            continue;
        }
        let mut script = frame
            .get_script_name_or_source_url(scope)
            .or_else(|| frame.get_script_name(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if script.is_empty()
            || script == "<anonymous>"
            || script == "undefined"
            || script.starts_with("<subresource-boot")
            || (script.starts_with('<')
                && script.ends_with('>')
                && !matches!(script.as_str(), "<script>" | "<inline>"))
        {
            continue;
        }
        if script == "<script>" || script.starts_with("<inline>") {
            let global = scope.get_current_context().global(scope);
            script = prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "URL"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .or_else(|| {
                    prop_obj(scope, global, "location")
                        .and_then(|l| get_prop(scope, l, "href"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                })
                .unwrap_or_default();
        }
        if let Some(hash) = script.find('#') {
            script.truncate(hash);
        }
        if script.is_empty() {
            continue;
        }
        let raw_col = (frame.get_column() as u32).max(1);
        let col = if adjust {
            adjust_setter_callsite_col(scope, frame.get_script_id() as i32, line as u32, raw_col)
        } else {
            raw_col
        };
        return (script, line as u32, col);
    }
    (String::new(), 0, 0)
}

fn adjust_setter_callsite_col(
    scope: &v8::PinScope<'_, '_>,
    script_id: i32,
    line_1based: u32,
    col_1based: u32,
) -> u32 {
    let Some(line) = crate::document::lookup_script_source_line(scope, script_id, line_1based)
    else {
        return col_1based;
    };
    let units: Vec<u16> = line.encode_utf16().collect();
    let idx = (col_1based.saturating_sub(1)) as usize;
    if idx >= units.len() || units[idx] != u16::from(b'=') {
        return col_1based;
    }
    let next = units.get(idx + 1).copied();
    if matches!(next, Some(c) if c == u16::from(b'=') || c == u16::from(b'>')) {
        return col_1based;
    }
    let prev = idx.checked_sub(1).and_then(|p| units.get(p).copied());
    if matches!(
        prev,
        Some(c) if c == u16::from(b'=') || c == u16::from(b'!') || c == u16::from(b'<') || c == u16::from(b'>')
    ) {
        return col_1based;
    }
    let mut pos = idx;
    while pos > 0 && matches!(units[pos - 1], 0x20 | 0x09) {
        pos -= 1;
    }
    let lhs_end = pos;
    let mut bracket_depth: usize = 0;
    while pos > 0 {
        let ch = units[pos - 1];
        if bracket_depth > 0 {
            if ch == u16::from(b']') {
                bracket_depth += 1;
            } else if ch == u16::from(b'[') {
                bracket_depth -= 1;
            }
            pos -= 1;
            continue;
        }
        if ch == u16::from(b']') {
            bracket_depth += 1;
            pos -= 1;
            continue;
        }
        let is_lhs = ch > 127
            || (ch as u8).is_ascii_alphanumeric()
            || matches!(ch as u8, b'_' | b'$' | b'.' | b'?');
        if is_lhs {
            pos -= 1;
        } else {
            break;
        }
    }
    if pos < lhs_end {
        (pos as u32) + 1
    } else {
        col_1based
    }
}

pub(crate) fn format_callsite_sample(scope: &mut v8::PinScope<'_, '_>, sample: &str) -> String {
    if ACTIVE_SKIP_DOC_TT_POLICY.load(Ordering::Relaxed) != 0 && TT_SKIP_TLS.with(|s| s.1.get() > 0)
    {
        return "\x01SW_SKIP\x01".to_string();
    }
    let (file, line, col) = capture_js_callsite(scope);
    if file.is_empty() && line == 0 && col == 0 {
        sample.to_string()
    } else {
        format!("\0{file}\0{line}\0{col}\0{sample}")
    }
}

pub(crate) fn record_tt_violation_and_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sink_name: &str,
    val_sample: &str,
) {
    record_tt_violation_with_callsite(scope, global, sink_name, val_sample, None);
}

pub(crate) fn record_tt_violation_with_callsite(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sink_name: &str,
    val_sample: &str,
    callsite: Option<(&str, u32, u32)>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ops) = prop_obj(tc, global, "_OPS") else {
        return;
    };
    let (file, line, col) = match callsite {
        Some((f, l, c)) => (f.to_string(), l, c),
        None => capture_js_callsite(tc),
    };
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
        diting_runtime::tc_reset_safe!(tc);
    }
    super::csp_report::flush_csp_violations(tc, global);
}

fn find_default_policy_cb_on_factory<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tt: Local<'_, v8::Object>,
    kind: i32,
) -> Option<Local<'s, v8::Function>> {
    let def_priv = priv_key(scope, PRIV_TT_DEFAULT_POLICY);
    let def_pol = tt.get_private(scope, def_priv).and_then(as_obj)?;
    let sym_k = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, sym_k);
    let rec = def_pol.get(scope, sym.into()).and_then(as_obj)?;
    let slot_k = match kind {
        0 => "html",
        1 => "script",
        _ => "url",
    };
    prop_fn(scope, rec, slot_k)
}

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, bytes);
    obj.get(scope, k.into())
}

#[inline]
fn iframe_csp_has_policies(scope: &mut v8::PinScope<'_, '_>, ic: Local<'_, v8::Object>) -> bool {
    let non_empty_str = |sc: &mut v8::PinScope<'_, '_>, k: &[u8]| {
        iget(sc, ic, k)
            .and_then(as_str)
            .is_some_and(|s| s.length() > 0)
    };
    let non_empty_arr = |sc: &mut v8::PinScope<'_, '_>, k: &[u8]| {
        iget(sc, ic, k)
            .and_then(as_arr)
            .is_some_and(|a| a.length() > 0)
    };
    non_empty_str(scope, b"csp")
        || non_empty_str(scope, b"cspRo")
        || non_empty_arr(scope, b"metaPolicies")
        || non_empty_arr(scope, b"inheritedMetaPolicies")
}

pub(crate) fn invoke_default_policy_on_factory(
    scope: &mut v8::PinScope<'_, '_>,
    tt: Local<'_, v8::Object>,
    kind: i32,
    input_str: &str,
    sink_name: &str,
) -> EvalDefaultPolicyResult {
    let Some(cb_fn) = find_default_policy_cb_on_factory(scope, tt, kind) else {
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

pub(crate) fn invoke_default_policy_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    input_str: &str,
    sink_name: &str,
) -> EvalDefaultPolicyResult {
    match prop_obj(scope, global, "trustedTypes") {
        Some(tt) => invoke_default_policy_on_factory(scope, tt, kind, input_str, sink_name),
        None => EvalDefaultPolicyResult::Rejected,
    }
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

fn finish_sink_dp_result<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    dp_res: EvalDefaultPolicyResult,
    raw_v8: Local<'s, v8::String>,
    enforced: bool,
    expected_kind: i32,
    on_reject: impl FnOnce(&mut v8::PinScope<'s, '_>),
) -> Option<(Local<'s, v8::String>, bool)> {
    match dp_res {
        EvalDefaultPolicyResult::Allowed(out) => {
            let out_s = v8::String::new(scope, &out).unwrap_or_else(|| v8::String::empty(scope));
            Some((out_s, enforced))
        }
        EvalDefaultPolicyResult::Threw => None,
        EvalDefaultPolicyResult::Rejected => {
            on_reject(scope);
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

pub(crate) fn get_trusted_type_compliant_string_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    expected_kind: i32,
    input: Local<'_, v8::Value>,
    sink_name: &str,
    legacy_null_to_empty: bool,
) -> Option<(Local<'s, v8::String>, bool)> {
    let res = if let Some(obj) = as_obj(input)
        && read_tt_kind(scope, obj) == Some(expected_kind)
    {
        Some((read_tt_val_v8_str(scope, obj), true))
    } else {
        let raw_v8 = if legacy_null_to_empty && input.is_null() {
            v8::String::empty(scope)
        } else {
            input.to_string(scope)?
        };
        if is_skip_attr_tt_check() {
            Some((raw_v8, false))
        } else {
            let flags = tt_sink_flags(scope, global);
            if flags == 0 {
                Some((raw_v8, false))
            } else {
                let raw_str = raw_v8.to_rust_string_lossy(scope);
                let dp_res =
                    invoke_default_policy_raw(scope, global, expected_kind, &raw_str, sink_name);
                finish_sink_dp_result(
                    scope,
                    dp_res,
                    raw_v8,
                    (flags & 1) != 0,
                    expected_kind,
                    |sc| {
                        record_tt_violation_and_flush(sc, global, sink_name, &raw_str);
                    },
                )
            }
        }
    };
    if sink_name == "Worker constructor"
        && let Some((url_s, _)) = res
    {
        crate::webidl::perf::initiator_url::record_worker_ctor_initiator(scope, global, url_s);
    }
    res
}

pub(crate) fn check_element_attribute_tt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_local_lower: &str,
    attr_ns: Option<&str>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    if !matches!(attr_local_lower, "src" | "srcdoc" | "href") && !attr_local_lower.starts_with("on")
    {
        return val.to_string(scope);
    }
    // fast-path: non-packed/proxy elements fall back to `dom_node_nid_and_brand` or `localName`/`namespaceURI` below
    let (tag_lower, elem_ns): (
        std::borrow::Cow<'static, str>,
        Option<std::borrow::Cow<'static, str>>,
    ) = if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, el))
    {
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        if tid != 0 && (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
            let lo = crate::dom_wrapper::html_tag_pair(tid).map_or("", |(l, _)| l);
            (lo.into(), Some("http://www.w3.org/1999/xhtml".into()))
        } else {
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                    n.as_element().map(|q| {
                        (
                            q.local.as_str().to_ascii_lowercase().into(),
                            (!q.ns.as_str().is_empty()).then(|| q.ns.as_str().to_string().into()),
                        )
                    })
                })
                .flatten()
            })
            .flatten()
            .unwrap_or(("".into(), None))
        }
    } else {
        let tl = iget(scope, el, b"localName")
            .or_else(|| iget(scope, el, b"tagName"))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let ns = iget(scope, el, b"namespaceURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).into());
        (tl.into(), ns)
    };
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
    if let Some((iframe_csp, doc, win)) = find_owner_iframe_csp(scope, global, el) {
        return check_iframe_tt_sink(scope, global, iframe_csp, doc, win, kind, val, &sink, false)
            .map(|(s, _)| s);
    }
    get_trusted_type_compliant_string(scope, global, kind, val, &sink).map(|(s, _)| s)
}

pub(crate) fn eval_iframe_csp_action<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    opts: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let fn_v = priv_get_fn(scope, global, b"diting#g:evalIframeCspAction")?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let res = fn_v.call(
        scope,
        undef,
        &[
            iframe_csp.into(),
            doc.into(),
            win.into(),
            target.into(),
            opts.into(),
        ],
    )?;
    as_obj(res)
}

pub(crate) fn queue_iframe_csp_violations(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    res_obj: Local<'_, v8::Object>,
) {
    let Some(viols) = get_prop(scope, res_obj, "violations").filter(|v| v.is_array()) else {
        return;
    };
    let Some(qfn) = priv_get_fn(scope, global, b"diting#g:queueIframeSpvs") else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let _ = qfn.call(
        scope,
        undef,
        &[doc.into(), win.into(), target.into(), viols],
    );
}

pub(crate) fn find_owner_iframe_csp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
)> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    let owner_doc_opt: Option<Local<'s, v8::Object>> = if let Some((nid, brand)) =
        crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
            .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, obj))
    {
        if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            Some(Local::new(scope, obj))
        } else if let Some(d) = owner_doc_get(scope, obj.into()).and_then(as_obj) {
            Some(d)
        } else {
            let walk = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                if h.is_connected(nid) {
                    return (true, -1i32, 0i32);
                }
                let view = h.0.read_view();
                let mut cur = diting_dom::NodeId::new(nid as u32);
                for _ in 0..256 {
                    let Some(p) = view.get(cur).and_then(|n| n.parent) else {
                        break;
                    };
                    cur = p;
                }
                let top_nt = view.get(cur).map_or(0, |n| match &n.data {
                    diting_dom::NodeData::Document => 9,
                    diting_dom::NodeData::DocumentFragment => 11,
                    _ => 1,
                });
                (false, cur.raw() as i32, top_nt)
            });
            match walk {
                Some((true, _, _)) => return None,
                Some((false, top_nid, _))
                    if top_nid >= 0 && crate::dom_wrapper::is_doc_root_nid(scope, top_nid) =>
                {
                    Some(
                        crate::dom_wrapper::wrapper_get_fast(scope, top_nid)
                            .and_then(|r| iget(scope, r, b"_ownerDoc"))
                            .and_then(as_obj)?,
                    )
                }
                Some((false, top_nid, top_nt)) if top_nt != 11 => {
                    let rid = crate::dom_wrapper::node_creation_realm(scope, top_nid);
                    if rid != 0
                        && let Some((_, Some(w))) =
                            crate::dom_wrapper::lookup_creation_realm(scope, rid)
                    {
                        let ic = priv_get_obj(scope, w, b"diting#iframeCsp")?;
                        let doc = iget(scope, w, b"document").and_then(as_obj).unwrap_or(w);
                        return Some((ic, doc, w));
                    }
                    None
                }
                _ => None,
            }
        }
    } else if priv_get_obj(scope, obj, b"diting#iframeCsp").is_some() {
        Some(Local::new(scope, obj))
    } else {
        None
    };
    let owner_doc = owner_doc_opt.unwrap_or_else(|| {
        iget(scope, obj, b"ownerDocument")
            .and_then(as_obj)
            .unwrap_or_else(|| Local::new(scope, obj))
    });
    let iframe_csp = priv_get_obj(scope, owner_doc, b"diting#iframeCsp")?;
    let doc = priv_get_obj(scope, owner_doc, b"diting#ctorIframeDoc").unwrap_or(owner_doc);
    let win = priv_get_obj(scope, owner_doc, b"diting#ctorIframeWin")
        .or_else(|| {
            priv_get_obj(scope, owner_doc, b"diting#iframeEl")
                .and_then(|fe| priv_get_obj(scope, fe, b"diting#iframeWin"))
        })
        .or_else(|| iget(scope, owner_doc, b"defaultView").and_then(as_obj))
        .or_else(|| priv_get_obj(scope, owner_doc, b"diting#iframeWin"))
        .unwrap_or_else(|| Local::new(scope, global));
    Some((iframe_csp, doc, win))
}

fn query_iframe_tt_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> (bool, bool) {
    let q_opts = v8::Object::new(scope);
    set_prop_str(scope, q_opts, "kind", "tt-sink");
    set_prop_bool(scope, q_opts, "recordViolation", false);
    let q_res = eval_iframe_csp_action(scope, global, iframe_csp, doc, win, doc, q_opts);
    let enf = q_res
        .and_then(|o| iget(scope, o, b"ttEnforced"))
        .is_some_and(|v| v.boolean_value(scope));
    let ro = q_res
        .and_then(|o| iget(scope, o, b"ttReportOnly"))
        .is_some_and(|v| v.boolean_value(scope));
    (enf, ro)
}

fn set_callsite_props(scope: &mut v8::PinScope<'_, '_>, opts: Local<'_, v8::Object>) {
    let (file, line, col) = capture_js_callsite(scope);
    set_prop_str(scope, opts, "sourceFile", &file);
    let ln = v8::Integer::new_from_unsigned(scope, line);
    let cn = v8::Integer::new_from_unsigned(scope, col);
    set_prop(scope, opts, "lineNumber", ln.into());
    set_prop(scope, opts, "columnNumber", cn.into());
}

#[allow(clippy::too_many_arguments)]
fn record_iframe_tt_violation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    sink_name: &str,
    sample: &str,
) {
    let r_opts = v8::Object::new(scope);
    set_prop_str(scope, r_opts, "kind", "tt-sink");
    set_prop_bool(scope, r_opts, "recordViolation", true);
    set_prop_str(scope, r_opts, "sinkName", sink_name);
    set_prop_str(scope, r_opts, "sample", sample);
    set_callsite_props(scope, r_opts);
    if let Some(r_res) = eval_iframe_csp_action(scope, global, iframe_csp, doc, win, doc, r_opts) {
        queue_iframe_csp_violations(scope, global, doc, win, doc, r_res);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_iframe_eval_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    is_ts: bool,
    is_wasm: bool,
    sample: &str,
) -> bool {
    let opts = v8::Object::new(scope);
    set_prop_str(scope, opts, "kind", "eval");
    set_prop_bool(scope, opts, "isInline", false);
    set_prop_bool(
        scope,
        opts,
        if is_wasm { "isWasm" } else { "isTrustedScript" },
        is_wasm || is_ts,
    );
    set_prop_str(scope, opts, "inlineCode", sample);
    set_callsite_props(scope, opts);
    let Some(res) = eval_iframe_csp_action(scope, global, iframe_csp, doc, win, doc, opts) else {
        return true;
    };
    queue_iframe_csp_violations(scope, global, doc, win, doc, res);
    !prop_bool(scope, res, "blocked")
}

// Carries the V8 handles (global, iframe CSP/doc/win) and sink descriptor directly to avoid an extra helper struct across callers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_iframe_tt_sink<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    expected_kind: i32,
    input: Local<'_, v8::Value>,
    sink_name: &str,
    legacy_null_to_empty: bool,
) -> Option<(Local<'s, v8::String>, bool)> {
    if let Some(obj) = as_obj(input)
        && read_tt_kind(scope, obj) == Some(expected_kind)
    {
        return Some((read_tt_val_v8_str(scope, obj), true));
    }
    let raw_v8 = if legacy_null_to_empty && input.is_null() {
        v8::String::empty(scope)
    } else {
        input.to_string(scope)?
    };
    if is_skip_attr_tt_check() || !iframe_csp_has_policies(scope, iframe_csp) {
        return Some((raw_v8, false));
    }
    let (tt_enforced, tt_ro) = query_iframe_tt_flags(scope, global, iframe_csp, doc, win);
    if !tt_enforced && !tt_ro {
        return Some((raw_v8, false));
    }
    let raw_str = raw_v8.to_rust_string_lossy(scope);
    let dp_res = match prop_obj(scope, win, "trustedTypes") {
        Some(tt) => invoke_default_policy_on_factory(scope, tt, expected_kind, &raw_str, sink_name),
        None => EvalDefaultPolicyResult::Rejected,
    };
    finish_sink_dp_result(scope, dp_res, raw_v8, tt_enforced, expected_kind, |sc| {
        record_iframe_tt_violation(sc, global, iframe_csp, doc, win, sink_name, &raw_str);
    })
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
    if script.has_private(scope, pk) == Some(true)
        && let Some(saved) = script.get_private(scope, pk).filter(|v| v.is_string())
        && saved.to_rust_string_lossy(scope) == cur_str
    {
        return Some(code_v);
    }
    let elem_ns = prop_str(scope, script, "namespaceURI");
    let sink = if elem_ns.as_deref() == Some("http://www.w3.org/2000/svg") {
        "SVGScriptElement text"
    } else {
        "HTMLScriptElement text"
    };
    let out_opt = with_attr_tt_check_enabled(|| {
        v8::tc_scope!(let tc, scope);
        let r = get_trusted_type_compliant_string(tc, global, 1, code_v, sink)
            .map(|(s, _)| s.to_rust_string_lossy(tc));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            r
        }
    });
    out_opt.map(|s| v8_str(scope, &s).into())
}

pub(crate) fn is_script_element(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj) {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            return false;
        }
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        if tid != 0 {
            return tid == crate::dom_wrapper::HTML_TAG_SCRIPT;
        }
        if let Some(res) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                n.as_element()
                    .is_some_and(|q| q.local.as_str().eq_ignore_ascii_case("script"))
            })
            .unwrap_or(false)
        }) {
            return res;
        }
    }
    iget(scope, obj, b"localName")
        .or_else(|| iget(scope, obj, b"tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("script"))
}

pub(crate) fn decode_js_url_body(raw_trimmed: &str) -> Option<String> {
    // HTML §7.1.6.1 ("Evaluating a javascript: URL"):
    // 1. Parse through the WHATWG URL parser (which strips C0/space edges and
    //    ASCII tab/newline, validates authority/host/port, and normalizes path
    //    dot segments such as `javascript://host/1%0a//../0/...`).
    // 2. Reject inputs that fail URL parsing or whose scheme is not `javascript`.
    // 3. Serialize excluding fragment (`#...`), drop leading `javascript:`, and
    //    UTF-8 percent-decode the remaining path + query.
    let parsed = url::Url::parse(raw_trimmed).ok()?;
    if parsed.scheme() != "javascript" {
        return None;
    }
    let full = parsed.as_str();
    let without_frag = full.split('#').next().unwrap_or(full);
    let body = without_frag
        .strip_prefix("javascript:")
        .or_else(|| without_frag.get(11..))?;
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(a), Some(b)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((a << 4) | b) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

// ---- V8 eval / Function / WASM codegen callbacks (called from vm.rs) ----

fn read_eval_gate_state(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i32 {
    v8::tc_scope!(let tc, scope);
    let mut st = prop_obj(tc, global, "_OPS")
        .and_then(|ops| call_method(tc, ops, "op_csp_eval_gate_state", &[]))
        .and_then(|v| v.int32_value(tc))
        .unwrap_or(0);
    if (st & 1) == 0 && super::csp_eval_hash::doc_has_eval_hash_csp(tc, global) {
        st |= 1;
    }
    tc_reset_safe!(tc);
    st
}

fn codegen_report_sample(src: &str, in_fn_ctor: bool) -> &str {
    if !in_fn_ctor {
        return src;
    }
    for prefix in [
        "async function* anonymous",
        "async function anonymous",
        "function* anonymous",
        "function anonymous",
    ] {
        if let Some(rest) = src.strip_prefix(prefix) {
            return rest;
        }
    }
    src
}

fn find_active_shared_worker_meta<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if let Some(meta) = priv_get(scope, global, b"diting#swCspMeta").and_then(as_arr) {
        return Some(meta);
    }
    if let Some(meta) = prop_obj(scope, global, "self")
        .and_then(|s| priv_get(scope, s, b"diting#swCspMeta"))
        .and_then(as_arr)
    {
        return Some(meta);
    }
    let map = priv_get_map(scope, global, b"diting#g:swMetaByUrl")?;
    if map.size() == 0 {
        return None;
    }
    let trace = v8::StackTrace::current_stack_trace(scope, 8)?;
    for i in 0..trace.get_frame_count().min(8) {
        let Some(frame) = trace.get_frame(scope, i) else {
            continue;
        };
        let script = frame
            .get_script_name_or_source_url(scope)
            .or_else(|| frame.get_script_name(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if script.is_empty() || script == "<anonymous>" {
            continue;
        }
        let sk = v8_str(scope, &script);
        if let Some(meta) = map.get(scope, sk.into()).and_then(as_arr) {
            return Some(meta);
        }
        if !script.starts_with('<') {
            return None;
        }
    }
    None
}

fn sw_check_eval(
    scope: &mut v8::PinScope<'_, '_>,
    sw_meta: Local<'_, v8::Array>,
    is_wasm: bool,
    is_trusted_script: bool,
    sample: &str,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let (file, line, col) = capture_js_callsite(tc);
    let args = [
        v8::Boolean::new(tc, is_wasm).into(),
        v8::Boolean::new(tc, is_trusted_script).into(),
        v8_str(tc, sample).into(),
        v8_str(tc, &file).into(),
        v8::Integer::new_from_unsigned(tc, line).into(),
        v8::Integer::new_from_unsigned(tc, col).into(),
    ];
    // Fail closed if the internal `checkEval` callback slot is missing or throws.
    let ok = sw_meta
        .get_index(tc, 4)
        .and_then(as_fn)
        .and_then(|f| f.call(tc, sw_meta.into(), &args))
        .is_some_and(|v| v.boolean_value(tc));
    if tc.has_caught() {
        tc_reset_safe!(tc);
        return false;
    }
    ok
}

fn sw_record_tt_sink(
    scope: &mut v8::PinScope<'_, '_>,
    sw_meta: Local<'_, v8::Array>,
    sink_name: &str,
    sample: &str,
) {
    v8::tc_scope!(let tc, scope);
    let (file, line, col) = capture_js_callsite(tc);
    let args = [
        v8_str(tc, sink_name).into(),
        v8_str(tc, sample).into(),
        v8_str(tc, &file).into(),
        v8::Integer::new_from_unsigned(tc, line).into(),
        v8::Integer::new_from_unsigned(tc, col).into(),
    ];
    if let Some(f) = sw_meta.get_index(tc, 5).and_then(as_fn) {
        let _ = f.call(tc, sw_meta.into(), &args);
    }
    tc_reset_safe!(tc);
}

#[inline]
fn codegen_res<'s>(codegen_allowed: bool) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed,
        modified_source: None,
    }
}

fn unpack_codegen_source(
    scope: &mut v8::PinScope<'_, '_>,
    source: Local<'_, v8::Value>,
    check_synth: bool,
) -> (String, &'static str, bool) {
    let raw_src = source.to_rust_string_lossy(scope);
    let in_fn_ctor = diting_runtime::vm::is_in_function_ctor(scope)
        || (check_synth && is_v8_synthesized_fn_ctor(&raw_src));
    let sink_name = if in_fn_ctor { "Function" } else { "eval" };
    let src_str = if in_fn_ctor && raw_src.starts_with('(') && raw_src.ends_with(')') {
        raw_src[1..raw_src.len() - 1].to_string()
    } else {
        raw_src
    };
    (src_str, sink_name, in_fn_ctor)
}

/// Apply `defaultPolicy` evaluation result for string-compilation (`eval`/`Function`).
/// Returns `None` to deny codegen, or `Some(is_trusted_script)` to continue to CSP check.
fn apply_codegen_dp_result(
    dp_res: EvalDefaultPolicyResult,
    src_str: &str,
    tt_enforced: bool,
    on_reject: impl FnOnce(),
) -> Option<bool> {
    match dp_res {
        EvalDefaultPolicyResult::Allowed(out) if out == src_str => Some(true),
        EvalDefaultPolicyResult::Threw => None,
        EvalDefaultPolicyResult::Allowed(_) | EvalDefaultPolicyResult::Rejected => {
            on_reject();
            (!tt_enforced).then_some(false)
        }
    }
}

fn try_eval_trusted_script<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: Local<'_, v8::Value>,
    check_csp: impl FnOnce(&mut v8::PinScope<'s, '_>, &str) -> bool,
) -> Option<v8::ModifyCodeGenerationFromStringsResult<'s>> {
    let obj = as_obj(source)?;
    if read_tt_kind(scope, obj) != Some(1) {
        return None;
    }
    let inner = read_tt_val_string(scope, obj);
    if !check_csp(scope, &inner) {
        return Some(codegen_res(false));
    }
    Some(v8::ModifyCodeGenerationFromStringsResult {
        codegen_allowed: true,
        modified_source: v8::String::new(scope, &inner),
    })
}

fn evaluate_shared_worker_codegen<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sw_meta: Local<'_, v8::Array>,
    source: Local<'s, v8::Value>,
    is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    if let Some(res) = try_eval_trusted_script(scope, source, |sc, inner| {
        sw_check_eval(sc, sw_meta, false, true, inner)
    }) {
        return res;
    }
    if !source.is_string() {
        return codegen_res(true);
    }
    let gate_state = {
        v8::tc_scope!(let tc, scope);
        let st = sw_meta
            .get_index(tc, 3)
            .and_then(as_fn)
            .and_then(|f| f.call(tc, sw_meta.into(), &[]))
            .and_then(|v| v.int32_value(tc));
        if tc.has_caught() {
            tc_reset_safe!(tc);
            return codegen_res(false);
        }
        let Some(st) = st else {
            return codegen_res(false);
        };
        st
    };
    if gate_state == 0 {
        return codegen_res(true);
    }
    let (tt_enforced, tt_ro) = ((gate_state & 2) != 0, (gate_state & 4) != 0);
    let all_trusted = is_code_like || diting_runtime::vm::is_trusted_function_args(scope);
    let (src_str, sink_name, in_fn_ctor) = unpack_codegen_source(scope, source, true);
    let report_sample = codegen_report_sample(&src_str, in_fn_ctor);
    let mut is_trusted_script = all_trusted;
    if (tt_enforced || tt_ro) && !all_trusted {
        let sw_tt = sw_meta
            .get_index(scope, 2)
            .and_then(as_obj)
            .and_then(|s| get_prop(scope, s, "trustedTypes"))
            .and_then(as_obj);
        let dp_res = match sw_tt {
            Some(tt) => invoke_default_policy_on_factory(scope, tt, 1, &src_str, sink_name),
            None => EvalDefaultPolicyResult::Rejected,
        };
        let Some(tr) = apply_codegen_dp_result(dp_res, &src_str, tt_enforced, || {
            sw_record_tt_sink(scope, sw_meta, sink_name, report_sample);
        }) else {
            return codegen_res(false);
        };
        is_trusted_script |= tr;
    }
    codegen_res(sw_check_eval(
        scope,
        sw_meta,
        false,
        is_trusted_script,
        report_sample,
    ))
}

fn evaluate_iframe_codegen<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    source: Local<'s, v8::Value>,
    is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    let is_ts_source = as_obj(source).is_some_and(|o| read_tt_kind(scope, o) == Some(1));
    if !is_ts_source && !iframe_csp_has_policies(scope, iframe_csp) {
        return codegen_res(true);
    }
    if let Some(res) = try_eval_trusted_script(scope, source, |sc, inner| {
        eval_iframe_eval_csp(sc, global, iframe_csp, doc, win, true, false, inner)
    }) {
        return res;
    }
    if !source.is_string() {
        return codegen_res(true);
    }
    let all_trusted = is_code_like || diting_runtime::vm::is_trusted_function_args(scope);
    let (src_str, sink_name, in_fn_ctor) = unpack_codegen_source(scope, source, true);
    let report_sample = codegen_report_sample(&src_str, in_fn_ctor);
    let mut is_trusted_script = all_trusted;
    if !all_trusted {
        let (tt_enforced, tt_ro) = query_iframe_tt_flags(scope, global, iframe_csp, doc, win);
        if tt_enforced || tt_ro {
            let dp_res = match prop_obj(scope, win, "trustedTypes") {
                Some(tt) => invoke_default_policy_on_factory(scope, tt, 1, &src_str, sink_name),
                None => EvalDefaultPolicyResult::Rejected,
            };
            let Some(tr) = apply_codegen_dp_result(dp_res, &src_str, tt_enforced, || {
                record_iframe_tt_violation(
                    scope,
                    global,
                    iframe_csp,
                    doc,
                    win,
                    sink_name,
                    report_sample,
                );
            }) else {
                return codegen_res(false);
            };
            is_trusted_script |= tr;
        }
    }
    codegen_res(eval_iframe_eval_csp(
        scope,
        global,
        iframe_csp,
        doc,
        win,
        is_trusted_script,
        false,
        report_sample,
    ))
}

pub(crate) fn evaluate_codegen_from_strings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: Local<'s, v8::Value>,
    is_code_like: bool,
) -> v8::ModifyCodeGenerationFromStringsResult<'s> {
    let cur_global = scope.get_current_context().global(scope);
    if crate::webidl::iframe::iframe_context::is_isolated_world_global(scope, cur_global) {
        return codegen_res(true);
    }
    let global = if let Some(child_win) =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, cur_global)
    {
        let top_global =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
                .unwrap_or(cur_global);
        if let Some(iframe_csp) = priv_get_obj(scope, child_win, b"diting#iframeCsp") {
            let doc = prop_obj(scope, child_win, "document").unwrap_or(child_win);
            return evaluate_iframe_codegen(
                scope,
                top_global,
                iframe_csp,
                doc,
                child_win,
                source,
                is_code_like,
            );
        }
        top_global
    } else {
        if super::csp_report::is_caller_in_xo_child(scope, cur_global) {
            return codegen_res(false);
        }
        if let Some(sw_meta) = find_active_shared_worker_meta(scope, cur_global) {
            return evaluate_shared_worker_codegen(scope, sw_meta, source, is_code_like);
        }
        cur_global
    };

    if let Some(res) = try_eval_trusted_script(scope, source, |sc, inner| {
        super::csp_report::check_eval_csp(sc, global, false, true, inner)
    }) {
        return res;
    }
    if !source.is_string() {
        return codegen_res(true);
    }
    let gate_state = read_eval_gate_state(scope, global);
    if gate_state == 0 {
        return codegen_res(true);
    }
    let (tt_enforced, tt_ro) = ((gate_state & 2) != 0, (gate_state & 4) != 0);
    let all_trusted = is_code_like || diting_runtime::vm::is_trusted_function_args(scope);
    let (src_str, sink_name, in_fn_ctor) = unpack_codegen_source(scope, source, false);
    let report_sample = codegen_report_sample(&src_str, in_fn_ctor);
    let mut is_trusted_script = all_trusted;
    if (tt_enforced || tt_ro) && !all_trusted {
        let dp_res = invoke_default_policy_raw(scope, global, 1, &src_str, sink_name);
        let Some(tr) = apply_codegen_dp_result(dp_res, &src_str, tt_enforced, || {
            record_tt_violation_and_flush(scope, global, sink_name, report_sample);
        }) else {
            return codegen_res(false);
        };
        is_trusted_script |= tr;
    }
    codegen_res(super::csp_report::check_eval_csp(
        scope,
        global,
        false,
        is_trusted_script,
        report_sample,
    ))
}

pub(crate) fn evaluate_wasm_codegen(
    scope: &mut v8::PinScope<'_, '_>,
    source: Local<'_, v8::String>,
) -> bool {
    let cur_global = scope.get_current_context().global(scope);
    if crate::webidl::iframe::iframe_context::is_isolated_world_global(scope, cur_global) {
        return true;
    }
    let global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
    if let Some(child_win) =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, cur_global)
    {
        if let Some(iframe_csp) = priv_get_obj(scope, child_win, b"diting#iframeCsp") {
            let doc = prop_obj(scope, child_win, "document").unwrap_or(child_win);
            let sample = source.to_rust_string_lossy(scope);
            return eval_iframe_eval_csp(
                scope, global, iframe_csp, doc, child_win, false, true, &sample,
            );
        }
    } else if super::csp_report::is_caller_in_xo_child(scope, cur_global) {
        return false;
    }
    if let Some(sw_meta) = find_active_shared_worker_meta(scope, global) {
        let sample = source.to_rust_string_lossy(scope);
        return sw_check_eval(scope, sw_meta, true, false, &sample);
    }
    if (read_eval_gate_state(scope, global) & 1) == 0 {
        return true;
    }
    let sample = source.to_rust_string_lossy(scope);
    super::csp_report::check_eval_csp(scope, global, true, false, &sample)
}
