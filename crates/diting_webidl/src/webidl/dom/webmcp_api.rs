//! Pure native V8 implementation of the WebMCP imperative and declarative APIs:
//! `ModelContext`, `Tool`, `Document.prototype.modelContext`,
//! `SubmitEvent.prototype.{agentInvoked, respondWith}`, and the frozen
//! `globalThis.__diting_webmcp` DevTools bridge.
//!
//! `ToolActivatedEvent` and `ToolCancelEvent` come from `event_subclasses.rs`;
//! pure algorithms live in `crate::webmcp`. Imperative registry & execution
//! live in `webmcp_core_d2.rs`; declarative `<form toolname>` discovery &
//! execution live in `webmcp_forms_d2.rs`.

#[path = "webmcp_core.rs"]
mod core_d2;
#[path = "webmcp_error.rs"]
mod error_d2;
#[path = "webmcp_forms.rs"]
mod forms_d2;
#[path = "webmcp_manager.rs"]
mod manager_d2;
#[path = "webmcp_origin.rs"]
mod origin_d2;
pub(crate) use error_d2::{make_tool_execution_error_v8_str, read_tee_cause, set_tee_cause};
use origin_d2::{
    active, frame_el_of, frame_id_of, origin_of, policy_ok, same_origin_docs, same_tree, top_of,
};

use super::domcore_node::{nid_val, ops_obj};
use super::event_hooks::is_instance_of_ctor;
use crate::webidl::core::convert::{throw_range_error, throw_type_error};
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_str, cb_noop, get_priv_bool, get_priv_val, idx_arr, idx_fn, idx_i32,
    idx_obj, istr, prop_bool, prop_fn, prop_i32, prop_obj, prop_u32, set_priv_bool, set_priv_val,
    set_prop_bool, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, build_sub_iface, define_method_on, seal_iface,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use crate::webidl::perf::notification_api::call_event_state_trusted;
use v8::{Local, Name};

type Scope<'s, 'i> = v8::PinScope<'s, 'i>;
type Obj<'a> = Local<'a, v8::Object>;
type Val<'a> = Local<'a, v8::Value>;
type Arr<'a> = Local<'a, v8::Array>;
type FnL<'a> = Local<'a, v8::Function>;

const MAX_WEBMCP_EMIT_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOOLS_PER_DOC: usize = 256;
const MAX_TOOL_META_BYTES: usize = 64 * 1024;
const WHAT_EXECUTE: &str = "Failed to execute 'executeTool' on 'ModelContext'";

const PRIV_DOC_BRAND: &str = "diting:document_brand";
const PRIV_CTORS: &str = "diting:webmcp_ctors";
const PRIV_REALM: &str = "diting:webmcp_realm";
const PRIV_MC_STATE: &str = "diting:webmcp_mc_state";
const PRIV_DOC_MC: &str = "diting:webmcp_doc_mc";
const PRIV_DOC_TM: &str = "diting:webmcp_doc_tm";
const PRIV_TM_STATE: &str = "diting:webmcp_tm_state";
const PRIV_TS_STATE: &str = "diting:webmcp_ts_state";
const PRIV_TOOL_DATA: &str = "diting:webmcp_tool_data";
const PRIV_SUBMIT_EX: &str = "diting:webmcp_submit_ex";
const PRIV_SUBMIT_UNRELATED: &str = "diting:webmcp_submit_unrelated";
const PRIV_OPAQUE_ORIGIN_ID: &str = "diting:webmcp_opaque_origin_id";

const CTOR_MC: u32 = 0;
const CTOR_TOOL: u32 = 1;
const CTOR_ET: u32 = 2;
const CTOR_ET_DISPATCH: u32 = 3;
const CTOR_ABORT_SIG: u32 = 4;
const CTOR_SUBMIT_EV: u32 = 5;
const CTOR_ABORT_CTRL: u32 = 6;
const CTOR_SET_TIMEOUT: u32 = 7;
const CTOR_TM: u32 = 8;
const CTOR_NAV_SENTINEL: u32 = 9;
const CTOR_CLEAR_TIMEOUT: u32 = 10;

// Lazy realm state array (`global[PRIV_REALM]`, len 5)
const REALM_LIVE: u32 = 0;
const REALM_CDP_SEQ: u32 = 1;
const REALM_CDP_LAST: u32 = 2;
const REALM_CDP_INV: u32 = 3;
const REALM_SOURCES: u32 = 4;

// Per-document state array (`mc[PRIV_MC_STATE]` / `tm[PRIV_TM_STATE]`, len 16)
const ST_MC: u32 = 0;
const ST_DOC: u32 = 1;
const ST_WIN: u32 = 2;
const ST_TOOLS: u32 = 3;
const ST_ON_TOOLCHANGE: u32 = 4;
const ST_ON_TOOLACTIVATED: u32 = 5;
const ST_ON_TOOLCANCEL: u32 = 6;
const ST_OUTGOING: u32 = 7;
const ST_INCOMING: u32 = 8;
const ST_FLAGS: u32 = 9;
const ST_DECLARED: u32 = 10;
const ST_PENDING: u32 = 11;
const ST_TM: u32 = 12;
const ST_TM_ON_TOOLACTIVATED: u32 = 13;
const ST_TM_ON_TOOLCANCEL: u32 = 14;
const ST_WAIT_COUNT: u32 = 15;

const FLAG_UNLOADED: i32 = 1 << 0;
const FLAG_DETACHED: i32 = 1 << 1;
const FLAG_ELIGIBLE: i32 = 1 << 2;

// Tool record array (len 14)
const REC_STATE: u32 = 0;
const REC_NAME: u32 = 1;
const REC_DESCRIPTION: u32 = 2;
const REC_TITLE: u32 = 3;
const REC_ANNOTATIONS: u32 = 4;
const REC_EXECUTE: u32 = 5;
const REC_SCHEMA: u32 = 6;
const REC_OUTPUT_SCHEMA: u32 = 7;
const REC_EXPOSED: u32 = 8;
const REC_FORM: u32 = 9;
const REC_SIG: u32 = 10;
const REC_IS_DECL: u32 = 11;
const REC_CDP_SENT: u32 = 12;
const REC_HAS_NLP: u32 = 13;

// Tool wrapper data array (`tool[PRIV_TOOL_DATA]`, len 4)
const TD_REC: u32 = 0;
const TD_OWNER: u32 = 1;
const TD_ORIGIN: u32 = 2;
const TD_CALLER: u32 = 3;

// Shared slots of declarative form execution state (`ExState`)
const EX_FLAGS: u32 = 4;
const EX_RESPOND: u32 = 5;
const EX_FLAG_RESPONDED: i32 = 1 << 2;
const EX_FLAG_CLOSED: i32 = 1 << 4;

const CONTROL_TAGS: &[&str] = &[
    "input", "select", "textarea", "button", "output", "meter", "progress",
];
#[rustfmt::skip]
const KNOWN_TYPES: &[&str] = &[
    "text", "search", "tel", "url", "email", "password", "number", "range", "date",
    "datetime-local", "month", "week", "time", "color", "checkbox", "radio", "hidden", "submit",
    "reset", "button", "image", "file",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_doc_mc_get,
    cb_win_tm_get,
    cb_mc_handler_get,
    cb_mc_handler_set,
    cb_tool_getter,
    cb_submit_event_agent_invoked,
    cb_submit_event_respond_with,
    cb_cdp_tools,
    cb_cdp_flush_unannounced,
    cb_cdp_invoke,
    cb_cdp_cancel,
    cb_cdp_on_unload,
    cb_webmcp_ns_get,
    core_d2::cb_mc_wait_for_tools_until,
    core_d2::cb_mc_register_tool,
    core_d2::cb_mc_get_tools,
    core_d2::cb_mc_execute_tool,
    manager_d2::cb_mc_resume_tool,
    core_d2::cb_reg_early_abort,
    core_d2::cb_reg_microtask,
    core_d2::cb_reg_abort_unregister,
    core_d2::cb_get_tools_microtask,
    core_d2::cb_inv_on_abort,
    core_d2::cb_inv_cancel_later,
    core_d2::cb_inv_fulfilled,
    core_d2::cb_inv_rejected,
    forms_d2::cb_decl_iframe_load,
    forms_d2::cb_decl_mo,
    forms_d2::cb_decl_toolcancel_later,
    forms_d2::cb_decl_submit_cap,
    forms_d2::cb_decl_submit_shadow,
    forms_d2::cb_decl_outcome,
    forms_d2::cb_decl_respond_ok,
    forms_d2::cb_decl_respond_err,
    forms_d2::cb_decl_reset,
    forms_d2::cb_decl_abort,
    forms_d2::cb_decl_autosubmit,
    manager_d2::cb_tm_register_tool,
    manager_d2::cb_tm_wait_for_tools_until,
    manager_d2::cb_tm_handler_get,
    manager_d2::cb_tm_handler_set,
    manager_d2::cb_tool_execute,
    manager_d2::cb_ts_ctor,
    manager_d2::cb_ts_source_get,
    manager_d2::cb_ts_tools_get,
    manager_d2::cb_ts_ready_get,
    manager_d2::cb_ts_onchange_get,
    manager_d2::cb_ts_onchange_set,
    manager_d2::cb_ts_refresh,
    manager_d2::cb_ts_abort,
    manager_d2::cb_ts_fire_change,
    manager_d2::cb_wait_settle,
    error_d2::cb_tee_cause_get,
);

// ============================================================================
// Document branding & shared V8 / realm / frame / event helpers
// ============================================================================

pub(crate) fn stamp_document_brand(scope: &mut Scope<'_, '_>, doc: Obj<'_>) {
    if let Some(raw) = unwrap_platform_proxy(scope, doc) {
        set_priv_bool(scope, raw, PRIV_DOC_BRAND, true);
    }
}

fn is_branded_document(scope: &mut Scope<'_, '_>, val: Val<'_>) -> bool {
    let Some(obj) = as_obj(val) else {
        return false;
    };
    if unwrap_platform_proxy(scope, obj)
        .is_some_and(|raw| get_priv_bool(scope, raw, PRIV_DOC_BRAND))
    {
        return true;
    }
    let global = scope.get_current_context().global(scope);
    get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(val))
}

#[inline]
fn ctors_arr<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>) -> Option<Arr<'s>> {
    get_priv_val(s, g, PRIV_CTORS).and_then(as_arr)
}

#[inline]
fn mk_cb<'s>(
    s: &mut Scope<'s, '_>,
    cb: RawCb,
    arity: i32,
    data: Option<Val<'_>>,
) -> Option<FnL<'s>> {
    let d = data.map(|v| Local::new(s, v));
    make_native_fn(s, cb, "", arity, d)
}

#[inline]
fn flag_has(s: &mut Scope<'_, '_>, arr: Arr<'_>, slot: u32, flag: i32) -> bool {
    (idx_i32(s, arr, slot).unwrap_or(0) & flag) != 0
}

#[inline]
fn flag_set(s: &mut Scope<'_, '_>, arr: Arr<'_>, slot: u32, flag: i32, on: bool) {
    let cur = idx_i32(s, arr, slot).unwrap_or(0);
    let next = if on { cur | flag } else { cur & !flag };
    arr.set_index(s, slot, v8::Integer::new(s, next).into());
}

fn get_realm<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>) -> Option<Arr<'s>> {
    get_priv_val(s, g, PRIV_REALM).and_then(as_arr)
}

fn get_or_init_realm<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>) -> Arr<'s> {
    if let Some(r) = get_realm(s, g) {
        return r;
    }
    let elems: [Val<'s>; 5] = [
        v8::Set::new(s).into(),
        v8::Number::new(s, 0.0).into(),
        v8::null(s).into(),
        v8::Map::new(s).into(),
        v8::Set::new(s).into(),
    ];
    let realm = v8::Array::new_with_elements(s, &elems);
    set_priv_val(s, g, PRIV_REALM, realm.into());
    realm
}

fn nav_sentinel<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>) -> Val<'s> {
    ctors_arr(s, g)
        .and_then(|c| c.get_index(s, CTOR_NAV_SENTINEL))
        .unwrap_or_else(|| v8::undefined(s).into())
}

fn state_of_mc<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, as_obj(val)?)?;
    get_priv_val(s, obj, PRIV_MC_STATE).and_then(as_arr)
}

fn need_mc_state<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    state_of_mc(s, val).or_else(|| fail_type(s, "Illegal invocation"))
}

fn state_of_tm<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, as_obj(val)?)?;
    get_priv_val(s, obj, PRIV_TM_STATE).and_then(as_arr)
}

fn need_tm_state<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    state_of_tm(s, val).or_else(|| fail_type(s, "Illegal invocation"))
}

fn state_of_ts<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, as_obj(val)?)?;
    get_priv_val(s, obj, PRIV_TS_STATE).and_then(as_arr)
}

fn need_ts_state<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    state_of_ts(s, val).or_else(|| fail_type(s, "Illegal invocation"))
}

fn state_of_doc<'s>(s: &mut Scope<'s, '_>, doc: Obj<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, doc)?;
    let mc = get_priv_val(s, obj, PRIV_DOC_MC).and_then(as_obj)?;
    state_of_mc(s, mc.into())
}

fn tool_data_of<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, as_obj(val)?)?;
    get_priv_val(s, obj, PRIV_TOOL_DATA).and_then(as_arr)
}

fn need_tool_data<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Arr<'s>> {
    tool_data_of(s, val).or_else(|| fail_type(s, "Illegal invocation"))
}

fn fail_type<T>(s: &mut Scope<'_, '_>, msg: &str) -> Option<T> {
    throw_type_error(s, msg);
    None
}

fn fail_range<T>(s: &mut Scope<'_, '_>, msg: &str) -> Option<T> {
    throw_range_error(s, msg);
    None
}

fn direct_win_of_doc<'s>(s: &mut Scope<'s, '_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    prop_obj(s, doc, "_win")
        .or_else(|| prop_obj(s, doc, "defaultView"))
        .or_else(|| prop_obj(s, doc, "_iframeEl").and_then(|fe| prop_obj(s, fe, "_iframeWin")))
}

fn win_of_doc<'s>(s: &mut Scope<'s, '_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    if let Some(w) = direct_win_of_doc(s, doc).filter(|w| prop_fn(s, *w, "DOMException").is_some())
    {
        return Some(w);
    }
    let cd = prop_obj(s, doc, "_creatorDoc").filter(|c| !c.strict_equals(doc.into()))?;
    direct_win_of_doc(s, cd).filter(|w| prop_fn(s, *w, "DOMException").is_some())
}

fn realm_of<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, st: Option<Arr<'_>>) -> Obj<'s> {
    if let Some(st_arr) = st {
        v8::tc_scope!(let tc, s);
        let found = idx_obj(tc, st_arr, ST_WIN)
            .filter(|w| prop_fn(tc, *w, "DOMException").is_some())
            .or_else(|| idx_obj(tc, st_arr, ST_DOC).and_then(|d| win_of_doc(tc, d)));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if let Some(w) = found {
            return w;
        }
    }
    Local::new(s, g)
}

fn dex<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    msg: &str,
    name: &str,
    st: Option<Arr<'_>>,
) -> Val<'s> {
    let realm = realm_of(s, g, st);
    let ctor = prop_fn(s, realm, "DOMException").or_else(|| prop_fn(s, g, "DOMException"));
    let (m, n) = (v8_str(s, msg), v8_str(s, name));
    if let Some(obj) = ctor.and_then(|c| c.new_instance(s, &[m.into(), n.into()])) {
        return obj.into();
    }
    let fb = v8_str(s, &format!("{name}: {msg}"));
    v8::Exception::error(s, fb)
}

fn fail_dex<T>(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    msg: &str,
    name: &str,
    st: Option<Arr<'_>>,
) -> Option<T> {
    let exc = dex(s, g, msg, name, st);
    s.throw_exception(exc);
    None
}

fn is_dom_exception_for_realm(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st: Option<Arr<'_>>,
    err: Val<'_>,
) -> bool {
    if prop_obj(s, g, "DOMException").is_some_and(|c| is_instance_of_ctor(s, err, c)) {
        return true;
    }
    let r = realm_of(s, g, st);
    !r.strict_equals(g.into())
        && prop_obj(s, r, "DOMException").is_some_and(|c| is_instance_of_ctor(s, err, c))
}

fn later(s: &mut Scope<'_, '_>, g: Obj<'_>, cb: RawCb, data: Option<Val<'_>>) {
    let Some(f) = mk_cb(s, cb, 0, data) else {
        return;
    };
    let st_fn = ctors_arr(s, g)
        .and_then(|c| idx_fn(s, c, CTOR_SET_TIMEOUT))
        .or_else(|| prop_fn(s, g, "setTimeout"));
    if let Some(tf) = st_fn {
        let (u, z): (Val, Val) = (v8::undefined(s).into(), v8::Integer::new(s, 0).into());
        let _ = tf.call(s, u, &[f.into(), z]);
    }
}

fn schedule_microtask<'s>(
    s: &mut Scope<'s, '_>,
    cb: RawCb,
    data: Option<Val<'_>>,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(s)?;
    let u: Val = v8::undefined(s).into();
    let _ = resolver.resolve(s, u);
    let f = mk_cb(s, cb, 0, data)?;
    resolver.get_promise(s).then(s, f)
}

fn attach_noop_catch(s: &mut Scope<'_, '_>, val: Val<'_>) {
    if let Ok(p) = Local::<v8::Promise>::try_from(val)
        && let (Some(ok), Some(err)) = (mk_cb(s, cb_noop, 0, None), mk_cb(s, cb_noop, 0, None))
    {
        let _ = p.then2(s, ok, err);
    }
}

fn promise_resolve_val<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Local<'s, v8::Promise>> {
    if let Ok(p) = Local::<v8::Promise>::try_from(Local::new(s, val)) {
        return Some(p);
    }
    let r = v8::PromiseResolver::new(s)?;
    let _ = r.resolve(s, val);
    Some(r.get_promise(s))
}

fn add_ev_once(s: &mut Scope<'_, '_>, target: Obj<'_>, ty: &str, cb: FnL<'_>) {
    let opts = v8::Object::new(s);
    set_prop_bool(s, opts, "once", true);
    let (t, cb_l) = (v8_str(s, ty), Local::new(s, cb));
    let _ = call_method(
        s,
        target,
        "addEventListener",
        &[t.into(), cb_l.into(), opts.into()],
    );
}

fn rm_ev_tc(s: &mut Scope<'_, '_>, target: Obj<'_>, ty: &str, cb: FnL<'_>, capture: bool) {
    v8::tc_scope!(let tc, s);
    let (t, cb_l) = (v8_str(tc, ty), Local::new(tc, cb));
    if capture {
        let cap = v8::Boolean::new(tc, true);
        let _ = call_method(
            tc,
            target,
            "removeEventListener",
            &[t.into(), cb_l.into(), cap.into()],
        );
    } else {
        let _ = call_method(tc, target, "removeEventListener", &[t.into(), cb_l.into()]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Ships one DevTools event (`{method, params}`) through the console drain.
fn emit_cdp_event(s: &mut Scope<'_, '_>, g: Obj<'_>, method: &str, params: Obj<'_>) {
    v8::tc_scope!(let tc, s);
    let env = v8::Object::new(tc);
    set_prop_str(tc, env, "method", method);
    set_prop(tc, env, "params", params.into());
    if let Some(json_s) = v8::json::stringify(tc, env.into()) {
        let payload = json_s.to_rust_string_lossy(tc);
        if payload.len() <= MAX_WEBMCP_EMIT_BYTES
            && let Some(ops) = prop_obj(tc, g, "_OPS")
        {
            let body = format!("\0__diting_cdp_ev__:{payload}");
            let (lvl, txt) = (istr(tc, b"debug"), v8_str(tc, &body));
            let _ = call_method(tc, ops, "op_console_msg", &[lvl.into(), txt.into()]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Flips `:tool-form-active` (form) or `:tool-submit-active` (submit button).
fn set_tool_active(s: &mut Scope<'_, '_>, g: Obj<'_>, el: Obj<'_>, submit: bool, on: bool) {
    let nid = nid_val(s, el);
    if !nid.is_number() {
        return;
    }
    if let Some(ops) = ops_obj(s, g) {
        let (sub_v, on_v) = (v8::Boolean::new(s, submit), v8::Boolean::new(s, on));
        let _ = call_method(
            s,
            ops,
            "op_set_tool_active",
            &[nid, sub_v.into(), on_v.into()],
        );
    }
    crate::webidl::core::bootstrap::bump_mutation_epoch(s, g);
}

fn target_incumbent_for_state<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, st: Arr<'_>) -> Val<'s> {
    if let Some(w) = idx_obj(s, st, ST_WIN)
        && !w.strict_equals(g.into())
    {
        return w.into();
    }
    v8::undefined(s).into()
}

fn settle_promise_in_realm(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    resolver: Local<'_, v8::PromiseResolver>,
    resolve: bool,
    val: Val<'_>,
) {
    let inc = target_incumbent_for_state(s, g, st);
    let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(s, g, inc);
    let _ = if resolve {
        resolver.resolve(s, val)
    } else {
        resolver.reject(s, val)
    };
    crate::webidl::iframe::iframe_nav::restore_incumbent_window(s, g, saved);
}

fn fire_event_on_target(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    target: Obj<'_>,
    st_opt: Option<Arr<'_>>,
    ctor_name: &str,
    ev_type: &str,
    tool_name: Option<Val<'_>>,
) {
    let Some(ev_ctor) = prop_fn(s, g, ctor_name) else {
        return;
    };
    let ty_s = v8_str(s, ev_type);
    let ev_opt = if let Some(tn) = tool_name {
        let init = v8::Object::new(s);
        set_prop(s, init, "toolName", tn);
        ev_ctor.new_instance(s, &[ty_s.into(), init.into()])
    } else {
        ev_ctor.new_instance(s, &[ty_s.into()])
    };
    let Some(ev) = ev_opt else {
        return;
    };
    call_event_state_trusted(s, g, ev.into());
    let dispatch = ctors_arr(s, g)
        .and_then(|c| idx_fn(s, c, CTOR_ET_DISPATCH))
        .or_else(|| {
            get_proto(s, g, "EventTarget").and_then(|(_, p)| prop_fn(s, p, "dispatchEvent"))
        });
    if let Some(df) = dispatch {
        let inc = st_opt
            .map(|st| target_incumbent_for_state(s, g, st))
            .unwrap_or_else(|| v8::undefined(s).into());
        let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(s, g, inc);
        let _ = df.call(s, target.into(), &[ev.into()]);
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(s, g, saved);
    }
}

fn fire_event(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    ctor_name: &str,
    ev_type: &str,
    tool_name: Option<Val<'_>>,
) {
    if let Some(mc) = idx_obj(s, st, ST_MC) {
        fire_event_on_target(s, g, mc, Some(st), ctor_name, ev_type, tool_name);
    }
    if matches!(ev_type, "toolactivated" | "toolcancel")
        && let Some(tm) = idx_obj(s, st, ST_TM)
    {
        fire_event_on_target(s, g, tm, Some(st), ctor_name, ev_type, tool_name);
    }
}

// ============================================================================
// DOM form-query helpers (frame/origin/policy/liveness live in `webmcp_origin.rs`)
// ============================================================================

#[inline]
fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn norm_ws(s: &str) -> String {
    s.split(is_js_ws)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn get_attr_v8<'s>(
    s: &mut Scope<'s, '_>,
    el: Obj<'_>,
    name: &str,
) -> Option<Local<'s, v8::String>> {
    let k = v8_str(s, name);
    let v = call_method(s, el, "getAttribute", &[k.into()])?;
    (!v.is_null_or_undefined())
        .then(|| v.to_string(s))
        .flatten()
}

fn get_attr(s: &mut Scope<'_, '_>, el: Obj<'_>, name: &str) -> Option<String> {
    get_attr_v8(s, el, name).map(|st| st.to_rust_string_lossy(s))
}

fn has_attr(s: &mut Scope<'_, '_>, el: Obj<'_>, name: &str) -> bool {
    let k = v8_str(s, name);
    call_method(s, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(s))
}

fn local_name_of(s: &mut Scope<'_, '_>, el: Obj<'_>) -> String {
    get_prop(s, el, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(s))
        .unwrap_or_default()
}

fn collect_objs<'s>(s: &mut Scope<'s, '_>, list: Obj<'_>) -> Vec<Obj<'s>> {
    let len = prop_u32(s, list, "length").unwrap_or(0).min(65_536);
    (0..len).filter_map(|i| idx_obj(s, list, i)).collect()
}

fn qsa_objs<'s>(s: &mut Scope<'s, '_>, root: Obj<'_>, sel: &str) -> Vec<Obj<'s>> {
    v8::tc_scope!(let tc, s);
    let sv = v8_str(tc, sel);
    let out = call_method(tc, root, "querySelectorAll", &[sv.into()])
        .and_then(as_obj)
        .map(|list| collect_objs(tc, list))
        .unwrap_or_default();
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    out
}

fn control_val(s: &mut Scope<'_, '_>, c: Obj<'_>) -> String {
    get_prop(s, c, "value")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(s))
        .unwrap_or_default()
}

fn compile_pattern<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, pat: &str) -> Option<Obj<'s>> {
    let re_ctor = prop_fn(s, g, "RegExp")?;
    let anchored = v8_str(s, &format!("^(?:{pat})$"));
    for flag in ["v", "u"] {
        v8::tc_scope!(let tc, s);
        let flg = v8_str(tc, flag);
        if let Some(re) = re_ctor.new_instance(tc, &[anchored.into(), flg.into()])
            && !tc.has_caught()
        {
            return Some(re);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    None
}

fn parse_num_attr(s: &mut Scope<'_, '_>, raw: Option<&str>) -> Option<f64> {
    let st = raw.filter(|x| !x.trim_matches(is_js_ws).is_empty())?;
    let n = v8_str(s, st).number_value(s)?;
    n.is_finite().then_some(n)
}

fn controls_of<'s>(s: &mut Scope<'s, '_>, form: Obj<'_>) -> Vec<Obj<'s>> {
    let mut els = {
        v8::tc_scope!(let tc, s);
        let list = prop_obj(tc, form, "elements")
            .map(|e| collect_objs(tc, e))
            .unwrap_or_default();
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        list
    };
    if els.is_empty() {
        els = qsa_objs(s, form, "input, select, textarea");
    }
    els.into_iter()
        .filter(|c| {
            matches!(
                local_name_of(s, *c).as_str(),
                "input" | "select" | "textarea"
            )
        })
        .collect()
}

fn label_nodes<'s>(s: &mut Scope<'s, '_>, c: Obj<'_>) -> Vec<Obj<'s>> {
    {
        v8::tc_scope!(let tc, s);
        if let Some(labels) = prop_obj(tc, c, "labels") {
            let res = collect_objs(tc, labels);
            if !tc.has_caught() {
                return res;
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let mut out = Vec::new();
    let cid = get_prop(s, c, "id")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(s))
        .unwrap_or_default();
    if !cid.is_empty()
        && let Some(doc) = prop_obj(s, c, "ownerDocument")
    {
        for l in qsa_objs(s, doc, "label") {
            if get_attr(s, l, "for").as_deref() == Some(cid.as_str()) {
                out.push(l);
            }
        }
    }
    let lbl = istr(s, b"label");
    if let Some(anc) = call_method(s, c, "closest", &[lbl.into()]).and_then(as_obj)
        && !out.iter().any(|x| x.strict_equals(anc.into()))
        && !has_attr(s, anc, "for")
    {
        out.push(anc);
    }
    out
}

fn text_of_label(s: &mut Scope<'_, '_>, n: Obj<'_>, depth: u8) -> String {
    if depth > 64 {
        return String::new();
    }
    let Some(cn) = prop_obj(s, n, "childNodes") else {
        return String::new();
    };
    let mut out = String::new();
    for k in collect_objs(s, cn) {
        let nt = prop_i32(s, k, "nodeType").unwrap_or(0);
        if nt == 3 {
            if let Some(nv) = get_prop(s, k, "nodeValue").filter(|v| !v.is_null_or_undefined()) {
                out.push_str(&nv.to_rust_string_lossy(s));
            }
        } else if nt == 1 && !CONTROL_TAGS.contains(&local_name_of(s, k).as_str()) {
            out.push(' ');
            out.push_str(&text_of_label(s, k, depth + 1));
            out.push(' ');
        }
    }
    out
}

fn label_text(s: &mut Scope<'_, '_>, c: Obj<'_>) -> String {
    label_nodes(s, c)
        .into_iter()
        .map(|l| norm_ws(&text_of_label(s, l, 0)))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

fn describe_of(s: &mut Scope<'_, '_>, c: Obj<'_>) -> Option<String> {
    if let Some(a) = get_attr(s, c, "toolparamdescription") {
        return Some(a);
    }
    let l = label_text(s, c);
    if !l.is_empty() {
        return Some(l);
    }
    get_attr(s, c, "aria-description")
}

fn eligible(s: &mut Scope<'_, '_>, doc: Obj<'_>) -> bool {
    v8::tc_scope!(let tc, s);
    let res = if let Some(w) = prop_obj(tc, doc, "defaultView") {
        if let Some(fe) = prop_obj(tc, w, "frameElement") {
            let sb = get_attr(tc, fe, "sandbox").or_else(|| {
                get_prop(tc, fe, "sandbox")
                    .filter(|v| !v.is_undefined())
                    .and_then(|v| v.to_string(tc))
                    .map(|st| st.to_rust_string_lossy(tc))
                    .filter(|st| !st.is_empty())
            });
            !sb.is_some_and(|st| !st.split(is_js_ws).any(|tok| tok == "allow-scripts"))
        } else {
            true
        }
    } else {
        false
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    res
}

fn type_of(s: &mut Scope<'_, '_>, c: Obj<'_>) -> String {
    let raw = get_attr(s, c, "type").unwrap_or_else(|| "text".to_string());
    let t = raw.trim().to_ascii_lowercase();
    if KNOWN_TYPES.contains(&t.as_str()) {
        t
    } else {
        "text".to_string()
    }
}

fn submitter_of<'s>(s: &mut Scope<'s, '_>, form: Obj<'_>) -> Option<Obj<'s>> {
    let els = prop_obj(s, form, "elements")
        .map(|e| collect_objs(s, e))
        .unwrap_or_default();
    for c in els {
        if has_attr(s, c, "disabled") {
            continue;
        }
        let ln = local_name_of(s, c);
        if ln == "button" {
            let t = get_attr(s, c, "type").unwrap_or_else(|| "submit".to_string());
            if t.eq_ignore_ascii_case("submit") {
                return Some(c);
            }
        } else if ln == "input" && matches!(type_of(s, c).as_str(), "submit" | "image") {
            return Some(c);
        }
    }
    None
}

fn coerce_str(s: &mut Scope<'_, '_>, g: Obj<'_>, v: Val<'_>, what: &str) -> Option<String> {
    if v.is_string() {
        return Some(v.to_rust_string_lossy(s));
    }
    if v.is_number() || v.is_boolean() || v.is_big_int() {
        return v.to_string(s).map(|st| st.to_rust_string_lossy(s));
    }
    if v.is_null_or_undefined() {
        return Some(String::new());
    }
    let msg = format!("{WHAT_EXECUTE}: '{what}' must be a primitive value.");
    fail_dex(s, g, &msg, "OperationError", None)
}

fn coerce_bool(s: &mut Scope<'_, '_>, g: Obj<'_>, v: Val<'_>, what: &str) -> Option<bool> {
    if v.is_boolean() {
        return Some(v.boolean_value(s));
    }
    if v.is_number() {
        return Some(v.number_value(s) != Some(0.0));
    }
    if v.is_string() {
        let low = v
            .to_rust_string_lossy(s)
            .trim_matches(is_js_ws)
            .to_ascii_lowercase();
        return Some(!matches!(low.as_str(), "" | "false" | "0" | "no" | "off"));
    }
    if v.is_null_or_undefined() {
        return Some(false);
    }
    let msg = format!("{WHAT_EXECUTE}: '{what}' must be a boolean.");
    fail_dex(s, g, &msg, "OperationError", None)
}

fn coerce_list(s: &mut Scope<'_, '_>, g: Obj<'_>, v: Val<'_>, what: &str) -> Option<Vec<String>> {
    const MAX_LIST_ITEMS: u32 = 10_000;
    if let Some(arr) = as_arr(v) {
        let len = arr.length().min(MAX_LIST_ITEMS);
        let mut out = Vec::with_capacity((len as usize).min(256));
        for i in 0..len {
            if s.is_execution_terminating() {
                return None;
            }
            let item = arr
                .get_index(s, i)
                .unwrap_or_else(|| v8::undefined(s).into());
            out.push(coerce_str(s, g, item, what)?);
        }
        return Some(out);
    }
    Some(vec![coerce_str(s, g, v, what)?])
}

// ============================================================================
// Document.modelContext, ModelContext on*, Tool getters, SubmitEvent, CDP
// ============================================================================

webidl_cb!(fn cb_doc_mc_get(scope, global, args, mut rv) {
    let this = args.this();
    if !is_branded_document(scope, this.into()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if get_prop(scope, global, "isSecureContext").is_some_and(|v| v.is_false()) {
        rv.set_undefined();
        return;
    }
    rv_opt(&mut rv, core_d2::for_doc(scope, global, this));
});

webidl_cb!(fn cb_win_tm_get(scope, global, args, mut rv) {
    let this = args.this();
    let win = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, this);
    let fe_opt = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win);
    let is_win = win.strict_equals(global.into()) || fe_opt.is_some();
    if !is_win {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let secure_target = if win.strict_equals(global.into()) {
        global
    } else {
        win
    };
    if get_prop(scope, secure_target, "isSecureContext")
        .or_else(|| get_prop(scope, global, "isSecureContext"))
        .is_some_and(|v| v.is_false())
    {
        rv.set_undefined();
        return;
    }
    let Some(doc) = prop_obj(scope, win, "document")
        .or_else(|| fe_opt.and_then(|fe| prop_obj(scope, fe, "_iframeDoc")))
    else {
        rv.set_undefined();
        return;
    };
    rv_opt(&mut rv, manager_d2::for_doc_tm(scope, global, doc));
});

fn handler_slot_for(tag: i32) -> Option<u32> {
    match tag {
        0 => Some(ST_ON_TOOLCHANGE),
        1 => Some(ST_ON_TOOLACTIVATED),
        2 => Some(ST_ON_TOOLCANCEL),
        _ => None,
    }
}

webidl_cb!(fn cb_mc_handler_get(scope, args, mut rv) -> Option<()> {
    let st = need_mc_state(scope, args.this().into())?;
    let val = handler_slot_for(args.data().int32_value(scope).unwrap_or(-1))
        .and_then(|slot| st.get_index(scope, slot))
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(fn cb_mc_handler_set(scope, args) -> Option<()> {
    let st = need_mc_state(scope, args.this().into())?;
    if let Some(slot) = handler_slot_for(args.data().int32_value(scope).unwrap_or(-1)) {
        let v = args.get(0);
        let stored: Val = if v.is_function() { v } else { v8::null(scope).into() };
        st.set_index(scope, slot, stored);
    }
});

webidl_cb!(fn cb_tool_getter(scope, global, args, mut rv) -> Option<()> {
    let td = need_tool_data(scope, args.this().into())?;
    let Some(rec) = idx_arr(scope, td, TD_REC) else {
        rv.set_null();
        return None;
    };
    let null_v: Val = v8::null(scope).into();
    let val = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => rec.get_index(scope, REC_NAME).unwrap_or(null_v),
        1 => rec.get_index(scope, REC_TITLE).unwrap_or(null_v),
        2 => rec.get_index(scope, REC_DESCRIPTION).unwrap_or(null_v),
        3 => rec
            .get_index(scope, REC_SCHEMA)
            .and_then(as_str)
            .and_then(|s| v8::json::parse(scope, s))
            .unwrap_or(null_v),
        4 => rec
            .get_index(scope, REC_OUTPUT_SCHEMA)
            .and_then(as_str)
            .and_then(|s| v8::json::parse(scope, s))
            .unwrap_or(null_v),
        5 => idx_arr(scope, td, TD_OWNER)
            .filter(|o| idx_obj(scope, *o, ST_DOC).is_some_and(|d| active(scope, d)))
            .map(|o| core_d2::win_face_of(scope, global, o))
            .unwrap_or(null_v),
        6 => td.get_index(scope, TD_ORIGIN).unwrap_or(null_v),
        7 => idx_obj(scope, rec, REC_ANNOTATIONS)
            .map(|ann| core_d2::clone_annotations(scope, ann).into())
            .unwrap_or(null_v),
        _ => v8::undefined(scope).into(),
    };
    rv.set(val);
});

fn is_submit_event(s: &mut Scope<'_, '_>, g: Obj<'_>, val: Val<'_>) -> bool {
    ctors_arr(s, g)
        .and_then(|a| idx_obj(s, a, CTOR_SUBMIT_EV))
        .is_some_and(|c| is_instance_of_ctor(s, val, c))
        || prop_obj(s, g, "SubmitEvent").is_some_and(|c| is_instance_of_ctor(s, val, c))
}

fn get_submit_ex<'s>(s: &mut Scope<'s, '_>, this: Obj<'_>) -> Option<Arr<'s>> {
    let obj = unwrap_platform_proxy(s, this)?;
    get_priv_val(s, obj, PRIV_SUBMIT_EX).and_then(as_arr)
}

webidl_cb!(fn cb_submit_event_agent_invoked(scope, global, args, mut rv) {
    let this = args.this();
    if !is_submit_event(scope, global, this.into()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set_bool(get_submit_ex(scope, this).is_some());
});

webidl_cb!(fn cb_submit_event_respond_with(scope, global, args) {
    const WHAT: &str = "Failed to execute 'respondWith' on 'SubmitEvent'";
    let this = args.this();
    if !is_submit_event(scope, global, this.into()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!("{WHAT}: 1 argument required, but only 0 present."),
        );
        return;
    }
    let Some(ex) = get_submit_ex(scope, this) else {
        if let Some(raw_ev) = unwrap_platform_proxy(scope, this)
            && let Some(used_v) = get_priv_val(scope, raw_ev, PRIV_SUBMIT_UNRELATED) {
                let bad_state = if prop_i32(scope, this, "eventPhase") == Some(0) {
                    Some("the event is no longer being dispatched.")
                } else if !prop_bool(scope, this, "defaultPrevented") {
                    Some("preventDefault() must be called first.")
                } else if used_v.is_true() {
                    Some("respondWith() was already called.")
                } else {
                    None
                };
                if let Some(reason) = bad_state {
                    fail_dex::<()>(scope, global, &format!("{WHAT}: {reason}"), "InvalidStateError", None);
                    return;
                }
                set_priv_bool(scope, raw_ev, PRIV_SUBMIT_UNRELATED, true);
                if let Some(prom) = promise_resolve_val(scope, args.get(0)) {
                    attach_noop_catch(scope, prom.into());
                }
                return;
            }
        let msg = format!("{WHAT}: the submission was not invoked by an agent.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", None);
        return;
    };
    let bad_state = if prop_i32(scope, this, "eventPhase") == Some(0)
        || flag_has(scope, ex, EX_FLAGS, EX_FLAG_CLOSED)
    {
        Some("the event is no longer being dispatched.")
    } else if !prop_bool(scope, this, "defaultPrevented") {
        Some("preventDefault() must be called first.")
    } else if ex
        .get_index(scope, EX_RESPOND)
        .is_some_and(|v| !v.is_null_or_undefined())
    {
        Some("respondWith() was already called.")
    } else {
        None
    };
    if let Some(reason) = bad_state {
        fail_dex::<()>(scope, global, &format!("{WHAT}: {reason}"), "InvalidStateError", None);
        return;
    }
    if let Some(prom) = promise_resolve_val(scope, args.get(0)) {
        attach_noop_catch(scope, prom.into());
        ex.set_index(scope, EX_RESPOND, prom.into());
        flag_set(scope, ex, EX_FLAGS, EX_FLAG_RESPONDED, true);
    }
});

const PRIV_WEBMCP_CDP: &[u8] = b"diting#g:webmcp_cdp";

webidl_cb!(fn cb_webmcp_ns_get(scope, global, _args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    if let Some(v) = crate::webidl::core::v8_util::priv_get(scope, global, PRIV_WEBMCP_CDP) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_cdp_tools(scope, global, _, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set(manager_d2::cdp_tools(scope, global, false).into());
});

webidl_cb!(fn cb_cdp_flush_unannounced(scope, global, _, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set(manager_d2::cdp_tools(scope, global, true).into());
});

webidl_cb!(fn cb_cdp_invoke(scope, global, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv_opt(&mut rv, manager_d2::cdp_invoke(scope, global, args.get(0), args.get(1), args.get(2)));
});

webidl_cb!(fn cb_cdp_cancel(scope, global, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    rv.set_bool(manager_d2::cdp_cancel(scope, global, args.get(0)));
});

webidl_cb!(fn cb_cdp_on_unload(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(doc) = as_obj(args.get(0)) {
        let is_detach = args.get(1).boolean_value(scope);
        core_d2::on_unload_doc(scope, global, doc, is_detach);
    }
});

// ============================================================================
// Snapshot-time installation (pure native callbacks, zero compiled JS)
// ============================================================================

/// Installs `ModelContext`, `Tool`, `document.modelContext`, and the frozen
/// `globalThis.__diting_webmcp` DevTools bridge.
pub fn install_webmcp(scope: &mut Scope<'_, '_>, global: Obj<'_>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((ctor_obj, proto)) = build_sub_iface(
        scope,
        global,
        "ModelContext",
        0,
        "EventTarget",
        crate::webidl::core::dispatch::cb_illegal_ctor,
        None,
    ) else {
        return;
    };
    for (name, len, cb) in [
        ("registerTool", 1, core_d2::cb_mc_register_tool as RawCb),
        ("waitForToolsUntil", 1, core_d2::cb_mc_wait_for_tools_until),
        ("getTools", 0, core_d2::cb_mc_get_tools),
        ("executeTool", 1, core_d2::cb_mc_execute_tool),
        ("resumeTool", 2, manager_d2::cb_mc_resume_tool),
    ] {
        define_method_on(scope, proto, name, len, cb, None);
    }
    for (tag, ty) in [(0, "toolchange"), (1, "toolactivated"), (2, "toolcancel")] {
        let tv: Val = v8::Integer::new(scope, tag).into();
        let gf = make_native_fn(
            scope,
            cb_mc_handler_get,
            &format!("get on{ty}"),
            0,
            Some(tv),
        );
        let sf = make_native_fn(
            scope,
            cb_mc_handler_set,
            &format!("set on{ty}"),
            1,
            Some(tv),
        );
        let key: Local<Name> = v8_str(scope, &format!("on{ty}")).into();
        define_accessor(scope, &h, proto, key, gf, sf, true, true);
    }
    seal_iface(scope, ctor_obj, proto);

    let tool_ctor_opt = build_iface(
        scope,
        global,
        "Tool",
        0,
        crate::webidl::core::dispatch::cb_illegal_ctor,
        None,
    )
    .map(|(tool_ctor, tool_proto)| {
        for (tag, attr) in [
            "name",
            "title",
            "description",
            "inputSchema",
            "outputSchema",
            "source",
            "origin",
            "annotations",
        ]
        .into_iter()
        .enumerate()
        {
            let tv: Val = v8::Integer::new(scope, tag as i32).into();
            let gf = make_native_fn(scope, cb_tool_getter, &format!("get {attr}"), 0, Some(tv));
            let key: Local<Name> = v8_str(scope, attr).into();
            define_accessor(scope, &h, tool_proto, key, gf, None, true, true);
        }
        define_method_on(
            scope,
            tool_proto,
            "execute",
            0,
            manager_d2::cb_tool_execute,
            None,
        );
        seal_iface(scope, tool_ctor, tool_proto);
        tool_ctor
    });

    let tm_ctor_opt = build_sub_iface(
        scope,
        global,
        "ToolManager",
        0,
        "EventTarget",
        crate::webidl::core::dispatch::cb_illegal_ctor,
        None,
    )
    .map(|(tm_ctor, tm_proto)| {
        define_method_on(
            scope,
            tm_proto,
            "registerTool",
            1,
            manager_d2::cb_tm_register_tool,
            None,
        );
        define_method_on(
            scope,
            tm_proto,
            "waitForToolsUntil",
            1,
            manager_d2::cb_tm_wait_for_tools_until,
            None,
        );
        for (tag, ty) in [(0, "toolactivated"), (1, "toolcancel")] {
            let tv: Val = v8::Integer::new(scope, tag).into();
            let gf = make_native_fn(
                scope,
                manager_d2::cb_tm_handler_get,
                &format!("get on{ty}"),
                0,
                Some(tv),
            );
            let sf = make_native_fn(
                scope,
                manager_d2::cb_tm_handler_set,
                &format!("set on{ty}"),
                1,
                Some(tv),
            );
            let key: Local<Name> = v8_str(scope, &format!("on{ty}")).into();
            define_accessor(scope, &h, tm_proto, key, gf, sf, true, true);
        }
        seal_iface(scope, tm_ctor, tm_proto);
        tm_ctor
    });

    let _ = build_sub_iface(
        scope,
        global,
        "ToolSource",
        1,
        "EventTarget",
        manager_d2::cb_ts_ctor,
        None,
    )
    .map(|(ts_ctor, ts_proto)| {
        let src_gf = make_native_fn(scope, manager_d2::cb_ts_source_get, "get source", 0, None);
        let src_k: Local<Name> = istr(scope, b"source").into();
        define_accessor(scope, &h, ts_proto, src_k, src_gf, None, true, true);

        let tools_gf = make_native_fn(scope, manager_d2::cb_ts_tools_get, "get tools", 0, None);
        let tools_k: Local<Name> = istr(scope, b"tools").into();
        define_accessor(scope, &h, ts_proto, tools_k, tools_gf, None, true, true);

        let ready_gf = make_native_fn(scope, manager_d2::cb_ts_ready_get, "get ready", 0, None);
        let ready_k: Local<Name> = istr(scope, b"ready").into();
        define_accessor(scope, &h, ts_proto, ready_k, ready_gf, None, true, true);

        let oc_gf = make_native_fn(
            scope,
            manager_d2::cb_ts_onchange_get,
            "get onchange",
            0,
            None,
        );
        let oc_sf = make_native_fn(
            scope,
            manager_d2::cb_ts_onchange_set,
            "set onchange",
            1,
            None,
        );
        let oc_k: Local<Name> = istr(scope, b"onchange").into();
        define_accessor(scope, &h, ts_proto, oc_k, oc_gf, oc_sf, true, true);

        seal_iface(scope, ts_ctor, ts_proto);
    });

    error_d2::install_tool_execution_error(scope, global, &h);

    let undef: Val = v8::undefined(scope).into();
    let et_dispatch = get_proto(scope, global, "EventTarget")
        .and_then(|(_, p)| get_prop(scope, p, "dispatchEvent"))
        .unwrap_or(undef);
    let nav_sym: Val = v8::Symbol::new(scope, None).into();
    let ctors_elems: [Val; 11] = [
        ctor_obj.into(),
        tool_ctor_opt.map_or(undef, Into::into),
        get_prop(scope, global, "EventTarget").unwrap_or(undef),
        et_dispatch,
        get_prop(scope, global, "AbortSignal").unwrap_or(undef),
        undef,
        get_prop(scope, global, "AbortController").unwrap_or(undef),
        get_prop(scope, global, "setTimeout").unwrap_or(undef),
        tm_ctor_opt.map_or(undef, Into::into),
        nav_sym,
        get_prop(scope, global, "clearTimeout").unwrap_or(undef),
    ];
    let ctors = v8::Array::new_with_elements(scope, &ctors_elems);
    set_priv_val(scope, global, PRIV_CTORS, ctors.into());

    let nl: Val = v8::null(scope).into();
    let cdp = v8::Object::with_prototype_and_properties(scope, nl, &[], &[]);
    for (name, len, cb) in [
        ("tools", 0, cb_cdp_tools as RawCb),
        ("flushUnannounced", 0, cb_cdp_flush_unannounced),
        ("invoke", 3, cb_cdp_invoke),
        ("cancel", 1, cb_cdp_cancel),
        ("onUnload", 2, cb_cdp_on_unload),
    ] {
        define_method_on(scope, cdp, name, len, cb, None);
    }
    let _ = cdp.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
    crate::webidl::core::v8_util::priv_set(scope, global, PRIV_WEBMCP_CDP, cdp.into());
    if let (Some(k), Some(gf)) = (
        v8::String::new(scope, "__diting_webmcp"),
        make_native_fn(scope, cb_webmcp_ns_get, "get __diting_webmcp", 0, None),
    ) {
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
        desc.set_enumerable(false);
        desc.set_configurable(false);
        let _ = global.define_property(scope, k.into(), &desc);
    }
    crate::webidl::core::value_families::push_hide_list(scope, global, "__diting_webmcp");

    if let Some((_, doc_proto)) = get_proto(scope, global, "Document") {
        let gf = make_native_fn(scope, cb_doc_mc_get, "get modelContext", 0, None);
        let key: Local<Name> = istr(scope, b"modelContext").into();
        define_accessor(scope, &h, doc_proto, key, gf, None, true, true);
    }

    let tm_gf = make_native_fn(scope, cb_win_tm_get, "get toolManager", 0, None);
    let tm_key: Local<Name> = istr(scope, b"toolManager").into();
    define_accessor(scope, &h, global, tm_key, tm_gf, None, true, true);
}

/// Adds `SubmitEvent.prototype.agentInvoked` and `respondWith()`; runs after
/// the install step that defines `SubmitEvent`.
pub fn install_webmcp_submit_event(scope: &mut Scope<'_, '_>, global: Obj<'_>) {
    let (Some(h), Some((se_ctor, se_proto))) = (
        obj_helpers(scope, global),
        get_proto(scope, global, "SubmitEvent"),
    ) else {
        return;
    };
    if let Some(ctors) = ctors_arr(scope, global) {
        ctors.set_index(scope, CTOR_SUBMIT_EV, se_ctor.into());
    }
    let gf = make_native_fn(
        scope,
        cb_submit_event_agent_invoked,
        "get agentInvoked",
        0,
        None,
    );
    let key: Local<Name> = istr(scope, b"agentInvoked").into();
    define_accessor(scope, &h, se_proto, key, gf, None, true, true);
    define_method_on(
        scope,
        se_proto,
        "respondWith",
        1,
        cb_submit_event_respond_with,
        None,
    );
}

/// Notifies the WebMCP registry that an iframe document is being unloaded
/// (navigated away or detached) so its tools are cleared and in-flight
/// invocations are canceled/rejected.
pub(crate) fn on_iframe_doc_unload(
    scope: &mut Scope<'_, '_>,
    global: Obj<'_>,
    doc: Obj<'_>,
    is_detach: bool,
) {
    v8::tc_scope!(let tc, scope);
    core_d2::on_unload_doc(tc, global, doc, is_detach);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Notifies WebMCP that a `javascript:` URL replaced `doc`'s content in place,
/// unloading the previous document's tools and resetting its cached `ModelContext`
/// so the replacement document starts with a clean registry.
pub(crate) fn on_iframe_doc_replaced(scope: &mut Scope<'_, '_>, global: Obj<'_>, doc: Obj<'_>) {
    v8::tc_scope!(let tc, scope);
    core_d2::on_unload_doc(tc, global, doc, false);
    if let Some(raw) = unwrap_platform_proxy(tc, doc) {
        let pk = crate::webidl::core::v8_util::priv_key(tc, PRIV_DOC_MC);
        let _ = raw.delete_private(tc, pk);
        let pk_tm = crate::webidl::core::v8_util::priv_key(tc, PRIV_DOC_TM);
        let _ = raw.delete_private(tc, pk_tm);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Attaches declarative WebMCP form observation to a newly loaded iframe
/// document BEFORE its `load` event fires on the frame element, preventing
/// microtask checkpoints between `iframe.onload` and observer setup from
/// missing dynamically appended `<form toolname>` elements.
pub(crate) fn on_iframe_doc_ready(scope: &mut Scope<'_, '_>, global: Obj<'_>, el: Obj<'_>) {
    v8::tc_scope!(let tc, scope);
    forms_d2::on_iframe_doc_ready(tc, global, el);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}
