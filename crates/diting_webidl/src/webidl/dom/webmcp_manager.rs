//! Pure native V8 implementation of `ToolManager` (`window.toolManager`),
//! `ToolSource`, `Tool.prototype.execute()`, and cross-realm JSON/clone helpers.
//!
//! Loaded from `webmcp_api.rs` via `#[path = "webmcp_manager.rs"]`.

use std::collections::HashSet;

use v8::{self, Local};

use super::core_d2::{
    INV_ST, OriginFilter, check_policy, describe_tool, execute_tool_core, execute_tool_promise,
    finish_register_tool, for_doc, inv_cancel_now, make_tool_obj, map_values_arr, req_member,
    str_seq, stringify_checked, to_signal, validate_schema, visible,
};
use super::{
    Arr, CTOR_CLEAR_TIMEOUT, CTOR_ET, CTOR_SET_TIMEOUT, CTOR_TM, MAX_TOOL_META_BYTES, Obj,
    PRIV_DOC_TM, PRIV_TM_STATE, PRIV_TS_STATE, REALM_CDP_INV, REALM_CDP_LAST, REALM_LIVE,
    REALM_SOURCES, REC_CDP_SENT, REC_NAME, ST_DOC, ST_MC, ST_TM, ST_TM_ON_TOOLACTIVATED,
    ST_TM_ON_TOOLCANCEL, ST_TOOLS, ST_WAIT_COUNT, Scope, TD_CALLER, Val, active, add_ev_once,
    attach_noop_catch, ctors_arr, dex, error_d2, fail_dex, fail_range, fail_type,
    fire_event_on_target, forms_d2, frame_el_of, frame_id_of, get_or_init_realm, get_realm, later,
    mk_cb, need_mc_state, need_tm_state, need_ts_state, promise_resolve_val, realm_of,
    state_of_doc, tool_data_of,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, get_priv_val, idx_arr, idx_bool, idx_fn, idx_i32, idx_map,
    idx_obj, idx_set, idx_str_lossy, istr, prop_bool, prop_fn, prop_obj, rejected_promise,
    set_priv_val, set_prop_bool, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::reflect_construct;
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use crate::webidl::iframe::iframe_context::{
    ensure_child_context_for_win, existing_child_context_for_win, unwrap_iframe_win,
};
use crate::webidl::iframe::iframe_nav::{active_incumbent_window, frame_el_of_win};
use crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el;
use crate::webidl::iframe::iframe_win_native::current_realm_win;
use crate::webmcp::{compare_tool_names, normalize_secure_origin};
use crate::worker_wire::{CrossRealmCloneFail, clone_between_realms};

const WHAT_TM_REGISTER: &str = "Failed to execute 'registerTool' on 'ToolManager'";
const WHAT_TM_WAIT: &str = "Failed to execute 'waitForToolsUntil' on 'ToolManager'";
const WHAT_TS_CTOR: &str = "Failed to construct 'ToolSource'";
const WAIT_TIMEOUT_MS: i32 = 5_000;

// ToolSource state array (`ts[PRIV_TS_STATE]`, len 11)
const TS_OBJ: u32 = 0;
const TS_OBS_ST: u32 = 1;
const TS_SOURCE_PROXY: u32 = 2;
const TS_SOURCE_FE: u32 = 3; // Element for iframe/popup, or null for top window
const TS_FROM_ORIGINS: u32 = 4; // v8::Set of normalized origins, or null
const TS_TOOLS: u32 = 5; // FrozenArray<Tool>
const TS_LAST_RECS: u32 = 6; // Array of last visible rec arrays
const TS_ONCHANGE: u32 = 7; // Function | null
const TS_ABORTED: u32 = 8; // bool
const TS_PENDING: u32 = 9; // bool (coalesced refresh queued)
const TS_READY: u32 = 10; // bool (PR #440 ToolSource.ready)

const EFFECT_HINTS: &[&str] = &["unknown", "none", "modifies", "consequential"];
const OUTPUT_TRUST_HINTS: &[&str] = &["unknown", "trusted", "untrusted"];
const AUDIENCE_HINTS: &[&str] = &["unknown", "user", "developer"];
const LEGACY_ANNOTATION_KEYS: [&str; 4] = [
    "readOnlyHint",
    "untrustedContentHint",
    "consequentialHint",
    "debugging",
];

// ============================================================================
// Cross-realm JSON parse, structuredClone, and FrozenArray helpers
// ============================================================================

pub(super) fn target_context_for_state<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
) -> Option<Local<'s, v8::Context>> {
    let win = realm_of(s, g, Some(st));
    if win.strict_equals(g.into()) {
        return None;
    }
    let raw_win = unwrap_iframe_win(s, win);
    if raw_win.strict_equals(g.into()) {
        return None;
    }
    existing_child_context_for_win(s, raw_win)
        .or_else(|| ensure_child_context_for_win(s, g, raw_win))
}

pub(super) fn parse_json_in_realm<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    json_st: Local<'_, v8::String>,
) -> Option<Val<'s>> {
    if let Some(ctx) = target_context_for_state(s, g, st) {
        let parsed_g = {
            v8::scope!(let hs, s);
            let cscope = &mut v8::ContextScope::new(hs, ctx);
            let st_l = Local::new(cscope, json_st);
            v8::json::parse(cscope, st_l).map(|v| v8::Global::new(cscope, v))
        };
        return parsed_g.map(|pg| Local::new(s, &pg));
    }
    v8::json::parse(s, json_st)
}

pub(super) fn structured_clone_in_realm_checked<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    src_st: Arr<'_>,
    dst_st: Arr<'_>,
    val: Val<'_>,
) -> Result<Val<'s>, CrossRealmCloneFail> {
    let (same_origin, same_site) = error_d2::doc_relation(s, g, src_st, dst_st);
    let target_ctx = target_context_for_state(s, g, dst_st);
    let val_l = Local::new(s, val);
    clone_between_realms(s, g, target_ctx, val_l, same_origin, same_site, false)
}

pub(super) fn make_empty_obj_in_realm<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
) -> Obj<'s> {
    if let Some(ctx) = target_context_for_state(s, g, st) {
        let obj_g = {
            v8::scope!(let hs, s);
            let cscope = &mut v8::ContextScope::new(hs, ctx);
            let o = v8::Object::new(cscope);
            v8::Global::new(cscope, o)
        };
        return Local::new(s, &obj_g);
    }
    v8::Object::new(s)
}

fn make_frozen_array_in_realm<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    items: &[Val<'_>],
) -> Arr<'s> {
    if let Some(ctx) = target_context_for_state(s, g, st) {
        let arr_g = {
            v8::scope!(let hs, s);
            let cscope = &mut v8::ContextScope::new(hs, ctx);
            let locals: Vec<Val> = items.iter().map(|v| Local::new(cscope, *v)).collect();
            let a = v8::Array::new_with_elements(cscope, &locals);
            let _ = a.set_integrity_level(cscope, v8::IntegrityLevel::Frozen);
            v8::Global::new(cscope, a)
        };
        return Local::new(s, &arr_g);
    }
    let a = v8::Array::new_with_elements(s, items);
    let _ = a.set_integrity_level(s, v8::IntegrityLevel::Frozen);
    a
}

// ============================================================================
// ToolManager (`window.toolManager`)
// ============================================================================

pub(super) fn for_doc_tm<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    let doc_u = unwrap_platform_proxy(s, doc)?;
    if let Some(tm) = get_priv_val(s, doc_u, PRIV_DOC_TM).and_then(as_obj) {
        return Some(tm);
    }
    let _ = for_doc(s, g, doc)?;
    let st = state_of_doc(s, doc)?;
    let ctors = ctors_arr(s, g)?;
    let (tm_ctor, et_ctor) = (idx_obj(s, ctors, CTOR_TM)?, idx_fn(s, ctors, CTOR_ET)?);
    let reflect = prop_obj(s, g, "Reflect")?;
    let construct_fn = prop_fn(s, reflect, "construct")?;
    let empty = v8::Array::new(s, 0);
    let tm = as_obj(construct_fn.call(
        s,
        reflect.into(),
        &[et_ctor.into(), empty.into(), tm_ctor.into()],
    )?)?;
    let win = realm_of(s, g, Some(st));
    if !win.strict_equals(g.into())
        && let Some(child_proto) =
            prop_obj(s, win, "ToolManager").and_then(|c| prop_obj(s, c, "prototype"))
    {
        let _ = tm.set_prototype(s, child_proto.into());
    }
    set_priv_val(s, tm, PRIV_TM_STATE, st.into());
    set_priv_val(s, doc_u, PRIV_DOC_TM, tm.into());
    st.set_index(s, ST_TM, tm.into());
    Some(tm)
}

fn tm_handler_slot_for(tag: i32) -> Option<u32> {
    match tag {
        0 => Some(ST_TM_ON_TOOLACTIVATED),
        1 => Some(ST_TM_ON_TOOLCANCEL),
        _ => None,
    }
}

webidl_cb!(pub(super) fn cb_tm_handler_get(scope, args, mut rv) -> Option<()> {
    let st = need_tm_state(scope, args.this().into())?;
    let val = tm_handler_slot_for(args.data().int32_value(scope).unwrap_or(-1))
        .and_then(|slot| st.get_index(scope, slot))
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(pub(super) fn cb_tm_handler_set(scope, args) -> Option<()> {
    let st = need_tm_state(scope, args.this().into())?;
    if let Some(slot) = tm_handler_slot_for(args.data().int32_value(scope).unwrap_or(-1)) {
        let v = args.get(0);
        let stored: Val = if v.is_function() { v } else { v8::null(scope).into() };
        st.set_index(scope, slot, stored);
    }
});

pub(super) fn track_wait_for_tools_until(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    arg0: Val<'_>,
) {
    let Some(prom) = promise_resolve_val(s, arg0) else {
        return;
    };
    let cur = idx_i32(s, st, ST_WAIT_COUNT).unwrap_or(0);
    st.set_index(
        s,
        ST_WAIT_COUNT,
        v8::Integer::new(s, cur.saturating_add(1)).into(),
    );
    notify_tool_sources_for_state(s, g, st);

    let ctx_elems: [Val; 3] = [
        Local::new(s, st).into(),
        v8::Boolean::new(s, false).into(),
        v8::undefined(s).into(),
    ];
    let ctx = v8::Array::new_with_elements(s, &ctx_elems);
    let (Some(ok_cb), Some(err_cb)) = (
        mk_cb(s, cb_wait_settle, 0, Some(ctx.into())),
        mk_cb(s, cb_wait_settle, 0, Some(ctx.into())),
    ) else {
        let now = idx_i32(s, st, ST_WAIT_COUNT).unwrap_or(0);
        st.set_index(
            s,
            ST_WAIT_COUNT,
            v8::Integer::new(s, now.saturating_sub(1)).into(),
        );
        return;
    };
    let _ = prom.then2(s, ok_cb, err_cb);

    if let Some(to_cb) = mk_cb(s, cb_wait_settle, 0, Some(ctx.into())) {
        let st_fn = ctors_arr(s, g)
            .and_then(|c| idx_fn(s, c, CTOR_SET_TIMEOUT))
            .or_else(|| prop_fn(s, g, "setTimeout"));
        if let Some(tf) = st_fn {
            let (u, ms): (Val, Val) = (
                v8::undefined(s).into(),
                v8::Integer::new(s, WAIT_TIMEOUT_MS).into(),
            );
            v8::tc_scope!(let tc, s);
            if let Some(tid) = tf.call(tc, u, &[to_cb.into(), ms]) {
                ctx.set_index(tc, 2, tid);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
}

webidl_cb!(pub(super) fn cb_wait_settle(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    if idx_bool(scope, ctx, 1) {
        return None;
    }
    ctx.set_index(scope, 1, v8::Boolean::new(scope, true).into());
    if let Some(tid) = ctx.get_index(scope, 2).filter(|v| !v.is_undefined()) {
        let ct_fn = ctors_arr(scope, global)
            .and_then(|c| idx_fn(scope, c, CTOR_CLEAR_TIMEOUT))
            .or_else(|| prop_fn(scope, global, "clearTimeout"));
        if let Some(cf) = ct_fn {
            let u: Val = v8::undefined(scope).into();
            v8::tc_scope!(let tc, scope);
            let _ = cf.call(tc, u, &[tid]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    let st = idx_arr(scope, ctx, 0)?;
    let cur = idx_i32(scope, st, ST_WAIT_COUNT).unwrap_or(0);
    let next = cur.saturating_sub(1);
    st.set_index(scope, ST_WAIT_COUNT, v8::Integer::new(scope, next).into());
    if next == 0 {
        notify_tool_sources_for_state(scope, global, st);
    }
});

webidl_cb!(pub(super) fn cb_tm_wait_for_tools_until(scope, global, args) -> Option<()> {
    let st = need_tm_state(scope, args.this().into())?;
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!("{WHAT_TM_WAIT}: 1 argument required, but only 0 present."),
        );
        return None;
    }
    if !idx_obj(scope, st, ST_DOC).is_some_and(|d| active(scope, d)) {
        let msg = format!("{WHAT_TM_WAIT}: the document is not fully active.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", Some(st));
        return None;
    }
    if check_policy(scope, global, st, WHAT_TM_WAIT) {
        track_wait_for_tools_until(scope, global, st, args.get(0));
    }
});

fn conv_tm_annotations<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Option<Obj<'s>>> {
    if val.is_undefined() || val.is_null() {
        return Some(None);
    }
    let Some(a) = as_obj(val) else {
        return fail_type(
            s,
            &format!("{WHAT_TM_REGISTER}: annotations is not an object."),
        );
    };
    let out = v8::Object::new(s);
    let has_enum_hint = ["effectHint", "outputTrustHint", "audienceHint"]
        .into_iter()
        .any(|k| get_prop(s, a, k).is_some_and(|v| !v.is_undefined()));
    let has_legacy_hint = !has_enum_hint
        && LEGACY_ANNOTATION_KEYS
            .into_iter()
            .any(|k| get_prop(s, a, k).is_some_and(|v| !v.is_undefined()));
    if has_legacy_hint {
        for k in LEGACY_ANNOTATION_KEYS {
            let v = get_prop(s, a, k)?;
            set_prop_bool(s, out, k, v.boolean_value(s));
        }
        return Some(Some(out));
    }
    for (k, allowed) in [
        ("effectHint", EFFECT_HINTS),
        ("outputTrustHint", OUTPUT_TRUST_HINTS),
        ("audienceHint", AUDIENCE_HINTS),
    ] {
        let v = get_prop(s, a, k)?;
        let chosen = if v.is_undefined() {
            "unknown".to_string()
        } else {
            let sv = v.to_string(s)?.to_rust_string_lossy(s);
            if !allowed.contains(&sv.as_str()) {
                let msg =
                    format!("{WHAT_TM_REGISTER}: '{sv}' is not a valid enum value for '{k}'.");
                return fail_type(s, &msg);
            }
            sv
        };
        set_prop_str(s, out, k, &chosen);
    }
    Some(Some(out))
}

fn validate_tm_input_schema<'s>(
    s: &mut Scope<'s, '_>,
    val: Val<'_>,
) -> Option<Local<'s, v8::String>> {
    if as_obj(val).is_none() {
        return fail_type(
            s,
            &format!("{WHAT_TM_REGISTER}: inputSchema is not an object."),
        );
    }
    let serialized = stringify_checked(
        s,
        val,
        &format!("{WHAT_TM_REGISTER}: inputSchema is not serializable."),
    )?;
    let parsed = v8::json::parse(s, serialized)?;
    if !parsed.is_object() || parsed.is_null() || parsed.is_array() {
        return fail_type(
            s,
            &format!("{WHAT_TM_REGISTER}: inputSchema must serialize to a JSON object."),
        );
    }
    let parsed_obj = as_obj(parsed)?;
    let tk = istr(s, b"type");
    let has_own = parsed_obj.has_own_property(s, tk.into()) == Some(true);
    let is_object_type = has_own
        && parsed_obj
            .get(s, tk.into())
            .and_then(as_str)
            .is_some_and(|tv| tv.to_rust_string_lossy(s) == "object");
    if !is_object_type {
        return fail_type(
            s,
            &format!(
                "{WHAT_TM_REGISTER}: inputSchema root must have own property \"type\": \"object\"."
            ),
        );
    }
    Some(serialized)
}

fn validate_composed_ancestors(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    list: &[String],
) -> Option<()> {
    if list.is_empty() {
        return Some(());
    }
    if list.len() == 1 && list[0] == "*" {
        return Some(());
    }
    for entry in list {
        if normalize_secure_origin(entry).is_none() {
            let msg = format!(
                "{WHAT_TM_REGISTER}: '{entry}' is not a valid potentially trustworthy origin."
            );
            return fail_dex(s, g, &msg, "SecurityError", Some(st));
        }
    }
    Some(())
}

fn tm_register_tool_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    tool_val: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    let st = need_tm_state(s, this)?;
    if !check_policy(s, g, st, WHAT_TM_REGISTER) {
        return None;
    }
    let Some(tool) = as_obj(tool_val) else {
        let msg = format!("{WHAT_TM_REGISTER}: parameter 1 is not of type 'ToolManagerTool'.");
        return fail_type(s, &msg);
    };
    let name_s = req_member(s, tool, "name")?.to_string(s)?;
    let Some(exec_fn) = as_fn(req_member(s, tool, "execute")?) else {
        return fail_type(
            s,
            &format!("{WHAT_TM_REGISTER}: execute is not a function."),
        );
    };
    let nlp_raw = get_prop(s, tool, "naturalLanguageProperties")?;
    let has_nlp = !nlp_raw.is_undefined() && !nlp_raw.is_null();
    let (desc_s, title_s, schema, out_schema, annotations) = if has_nlp {
        let Some(nlp) = as_obj(nlp_raw) else {
            return fail_type(
                s,
                &format!("{WHAT_TM_REGISTER}: naturalLanguageProperties is not an object."),
            );
        };
        let desc = req_member(s, nlp, "description")?.to_string(s)?;
        let title_raw = get_prop(s, nlp, "title")?;
        let title = if title_raw.is_undefined() {
            istr(s, b"")
        } else {
            v8_str(s, &title_raw.to_string(s)?.to_rust_string_lossy(s))
        };
        let in_raw = req_member(s, nlp, "inputSchema")?;
        let in_schema = validate_tm_input_schema(s, in_raw)?;
        let out_raw = req_member(s, nlp, "outputSchema")?;
        let out_sch = validate_schema(s, out_raw, "outputSchema", WHAT_TM_REGISTER)?;
        let ann_raw = get_prop(s, nlp, "annotations")?;
        let ann = conv_tm_annotations(s, ann_raw)?;
        (desc, title, Some(in_schema), out_sch, ann)
    } else {
        (istr(s, b""), istr(s, b""), None, None, None)
    };
    let meta_bytes = name_s.length()
        + desc_s.length()
        + title_s.length()
        + schema.map_or(0, |x| x.length())
        + out_schema.map_or(0, |x| x.length());
    if meta_bytes > MAX_TOOL_META_BYTES {
        let msg = format!(
            "{WHAT_TM_REGISTER}: tool metadata and schema exceed {MAX_TOOL_META_BYTES} bytes."
        );
        return fail_range(s, &msg);
    }
    if !opts_val.is_undefined() && !opts_val.is_null() && as_obj(opts_val).is_none() {
        let msg = format!(
            "{WHAT_TM_REGISTER}: parameter 2 is not of type 'ToolManagerRegisterToolOptions'."
        );
        return fail_type(s, &msg);
    }
    // Support `signal` in either `options` (IDL) or `tool` (WPT tool-source / tentative tests).
    let sig_from_opts = to_signal(s, g, opts_val, WHAT_TM_REGISTER)?;
    let signal = match sig_from_opts {
        Some(sig) => Some(sig),
        None => to_signal(s, g, tool_val, WHAT_TM_REGISTER)?,
    };
    // Support `exposedToOrigins` / `exposedTo` in either `options` (`index.bs`) or `tool` (Chrome 162 / #392).
    let exposed_raw = if let Some(oo) = as_obj(opts_val)
        && let Some(ev) = get_prop(s, oo, "exposedToOrigins").filter(|v| !v.is_undefined())
    {
        str_seq(s, ev, "exposedToOrigins")?
    } else if let Some(oo) = as_obj(opts_val)
        && let Some(ev) = get_prop(s, oo, "exposedTo").filter(|v| !v.is_undefined())
    {
        str_seq(s, ev, "exposedTo")?
    } else if let Some(ev) = get_prop(s, tool, "exposedToOrigins").filter(|v| !v.is_undefined()) {
        str_seq(s, ev, "exposedToOrigins")?
    } else if let Some(ev) = get_prop(s, tool, "exposedTo").filter(|v| !v.is_undefined()) {
        str_seq(s, ev, "exposedTo")?
    } else {
        Vec::new()
    };
    if let Some(ca) = get_prop(s, tool, "composedUnderAncestorOrigins")
        && !ca.is_undefined()
    {
        let list = str_seq(s, ca, "composedUnderAncestorOrigins")?;
        validate_composed_ancestors(s, g, st, &list)?;
    }
    if let Some(sig) = signal.filter(|sig| prop_bool(s, *sig, "aborted")) {
        let reason = get_prop(s, sig, "reason").unwrap_or_else(|| v8::undefined(s).into());
        return rejected_promise(s, reason);
    }
    let mut exp_vals: Vec<Val> = Vec::with_capacity(exposed_raw.len());
    for o in &exposed_raw {
        let Some(norm) = normalize_secure_origin(o) else {
            let msg =
                format!("{WHAT_TM_REGISTER}: '{o}' is not a valid potentially trustworthy origin.");
            return fail_dex(s, g, &msg, "SecurityError", Some(st));
        };
        exp_vals.push(v8_str(s, &norm).into());
    }
    let exposed_arr = v8::Array::new_with_elements(s, &exp_vals);
    let undef: Val = v8::undefined(s).into();
    let f_bool: Val = v8::Boolean::new(s, false).into();
    let rec_elems: [Val; 14] = [
        st.into(),
        name_s.into(),
        desc_s.into(),
        title_s.into(),
        annotations.map_or(undef, Into::into),
        exec_fn.into(),
        schema.map_or(undef, Into::into),
        out_schema.map_or(undef, Into::into),
        exposed_arr.into(),
        undef,
        undef,
        f_bool,
        f_bool,
        v8::Boolean::new(s, has_nlp).into(),
    ];
    let rec = v8::Array::new_with_elements(s, &rec_elems);
    finish_register_tool(s, g, st, rec, signal, WHAT_TM_REGISTER)
}

webidl_cb!(pub(super) fn cb_tm_register_tool(scope, global, args, mut rv) {
    let (this, a0, a1) = (args.this().into(), args.get(0), args.get(1));
    v8::tc_scope!(let tc, scope);
    if let Some(p) = tm_register_tool_inner(tc, global, this, a0, a1)
        && !tc.has_caught()
    {
        rv.set(p);
        return;
    }
    if let Some(exc) = tc.exception() {
        diting_runtime::tc_reset_safe!(tc);
        if let Some(p) = rejected_promise(tc, exc) {
            rv.set(p);
        }
    }
});

// ============================================================================
// Tool.prototype.execute()
// ============================================================================

fn tool_execute_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    input_val: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    let Some(entry) = tool_data_of(s, this) else {
        return fail_type(s, "Illegal invocation");
    };
    let caller_st = idx_arr(s, entry, TD_CALLER)?;
    execute_tool_core(s, g, caller_st, entry, input_val, opts_val, true)
}

webidl_cb!(pub(super) fn cb_tool_execute(scope, global, args, mut rv) {
    let (this, a0, a1) = (args.this().into(), args.get(0), args.get(1));
    v8::tc_scope!(let tc, scope);
    if let Some(p) = tool_execute_inner(tc, global, this, a0, a1)
        && !tc.has_caught()
    {
        rv.set(p);
        return;
    }
    if let Some(exc) = tc.exception() {
        diting_runtime::tc_reset_safe!(tc);
        if let Some(p) = rejected_promise(tc, exc) {
            rv.set(p);
        }
    }
});

// ============================================================================
// ToolSource
// ============================================================================

/// Resolves a `WindowProxy` / `Window` argument to `(is_valid_window, frame_element_opt)`.
/// `frame_element_opt == None` represents the top-level window `g`.
fn resolve_source_bc<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    val: Val<'_>,
) -> Option<Option<Obj<'s>>> {
    let obj = Local::new(s, as_obj(val)?);
    if let Some(fe) = unwrap_window_proxy_el(s, g, obj) {
        return Some(Some(fe));
    }
    let unwrapped = unwrap_iframe_win(s, obj);
    if unwrapped.strict_equals(g.into()) {
        return Some(None);
    }
    if let Some(fe) = frame_el_of_win(s, unwrapped) {
        return Some(Some(fe));
    }
    None
}

fn is_source_bc_live(s: &mut Scope<'_, '_>, g: Obj<'_>, fe_opt: Option<Obj<'_>>) -> bool {
    v8::tc_scope!(let tc, s);
    let live = if let Some(fe) = fe_opt {
        if prop_bool(tc, fe, "_isAuxPopup") {
            !prop_obj(tc, fe, "_iframeWin").is_some_and(|w| prop_bool(tc, w, "closed"))
        } else {
            !get_prop(tc, fe, "isConnected").is_some_and(|v| v.is_false())
                && !prop_obj(tc, fe, "_iframeWin").is_some_and(|w| prop_bool(tc, w, "closed"))
        }
    } else {
        !prop_bool(tc, g, "closed")
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    live
}

fn current_source_doc<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    fe_opt: Option<Obj<'_>>,
) -> Option<Obj<'s>> {
    if !is_source_bc_live(s, g, fe_opt) {
        return None;
    }
    if let Some(fe) = fe_opt {
        prop_obj(s, fe, "_iframeDoc")
            .or_else(|| prop_obj(s, fe, "_iframeWin").and_then(|w| prop_obj(s, w, "document")))
    } else {
        prop_obj(s, g, "document")
    }
}

fn ts_matches_doc(s: &mut Scope<'_, '_>, ts_st: Arr<'_>, doc: Obj<'_>) -> bool {
    let doc_fe = frame_el_of(s, doc);
    match (idx_obj(s, ts_st, TS_SOURCE_FE), doc_fe) {
        (Some(sfe), Some(dfe)) => sfe.strict_equals(dfe.into()),
        (None, None) => true,
        _ => false,
    }
}

fn recs_equal(s: &mut Scope<'_, '_>, a: Arr<'_>, b: &[Arr<'_>]) -> bool {
    if a.length() as usize != b.len() {
        return false;
    }
    for (i, rec) in b.iter().enumerate() {
        if !a
            .get_index(s, i as u32)
            .is_some_and(|v| v.strict_equals((*rec).into()))
        {
            return false;
        }
    }
    true
}

fn refresh_tool_source(s: &mut Scope<'_, '_>, g: Obj<'_>, ts_st: Arr<'_>) {
    if idx_bool(s, ts_st, TS_ABORTED) {
        return;
    }
    let Some(obs_st) = idx_arr(s, ts_st, TS_OBS_ST) else {
        return;
    };
    if !idx_obj(s, obs_st, ST_DOC).is_some_and(|d| active(s, d)) {
        ts_st.set_index(s, TS_ABORTED, v8::Boolean::new(s, true).into());
        if let Some(sources) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_SOURCES)) {
            let _ = sources.delete(s, ts_st.into());
        }
        return;
    }
    let fe_opt = idx_obj(s, ts_st, TS_SOURCE_FE);
    let from_rust: Option<HashSet<String>> = idx_set(s, ts_st, TS_FROM_ORIGINS).map(|set| {
        let a = set.as_array(s);
        (0..a.length())
            .filter_map(|i| idx_str_lossy(s, a, i))
            .collect()
    });
    let mut matched: Vec<(String, Arr, Arr)> = Vec::new();
    let mut tdoc_active = false;
    let mut wait_count = 0i32;
    if let Some(tdoc) = current_source_doc(s, g, fe_opt)
        && active(s, tdoc)
    {
        tdoc_active = true;
        {
            v8::tc_scope!(let tc, s);
            let _ = for_doc(tc, g, tdoc);
            if let Some(tst) = state_of_doc(tc, tdoc) {
                forms_d2::reconcile(tc, g, tst, false);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        if let Some(tst) = state_of_doc(s, tdoc) {
            wait_count = idx_i32(s, tst, ST_WAIT_COUNT).unwrap_or(0);
            if let Some(tools) = idx_map(s, tst, ST_TOOLS) {
                for rec in map_values_arr(s, tools) {
                    if visible(s, g, rec, obs_st, OriginFilter::Set(from_rust.as_ref())) {
                        let name = idx_str_lossy(s, rec, REC_NAME).unwrap_or_default();
                        matched.push((name, rec, tst));
                    }
                }
            }
        }
    }
    matched.sort_by(|a, b| compare_tool_names(&a.0, &b.0));
    let new_recs: Vec<Arr> = matched.iter().map(|(_, r, _)| *r).collect();
    // PR #440 privacy invariant: `ready` is always `false` while `tools` is empty.
    let doc_ready = tdoc_active && wait_count == 0;
    let next_ready = !matched.is_empty() && doc_ready;
    let tools_changed =
        !idx_arr(s, ts_st, TS_LAST_RECS).is_some_and(|prev| recs_equal(s, prev, &new_recs));
    let ready_changed = idx_bool(s, ts_st, TS_READY) != next_ready;
    if !tools_changed && !ready_changed {
        return;
    }
    ts_st.set_index(s, TS_READY, v8::Boolean::new(s, next_ready).into());
    if !tools_changed {
        // Ready-only transition: fire `change` WITHOUT replacing `ts_st[TS_TOOLS]`.
        if let Some(ts_obj) = idx_obj(s, ts_st, TS_OBJ) {
            fire_event_on_target(s, g, ts_obj, Some(obs_st), "Event", "change", None);
        }
        return;
    }
    let rec_vals: Vec<Val> = new_recs.iter().map(|r| (*r).into()).collect();
    ts_st.set_index(
        s,
        TS_LAST_RECS,
        v8::Array::new_with_elements(s, &rec_vals).into(),
    );
    let tool_vals: Vec<Val> = matched
        .iter()
        .map(|(_, rec, tst)| make_tool_obj(s, g, *rec, *tst, obs_st).into())
        .collect();
    let frozen = make_frozen_array_in_realm(s, g, obs_st, &tool_vals);
    ts_st.set_index(s, TS_TOOLS, frozen.into());
    if let Some(ts_obj) = idx_obj(s, ts_st, TS_OBJ) {
        fire_event_on_target(s, g, ts_obj, Some(obs_st), "Event", "change", None);
    }
}

fn schedule_ts_refresh(s: &mut Scope<'_, '_>, g: Obj<'_>, ts_st: Arr<'_>) {
    if idx_bool(s, ts_st, TS_ABORTED) || idx_bool(s, ts_st, TS_PENDING) {
        return;
    }
    ts_st.set_index(s, TS_PENDING, v8::Boolean::new(s, true).into());
    later(s, g, cb_ts_refresh, Some(ts_st.into()));
}

pub(super) fn notify_tool_sources_for_state(s: &mut Scope<'_, '_>, g: Obj<'_>, owner_st: Arr<'_>) {
    let Some(doc) = idx_obj(s, owner_st, ST_DOC) else {
        return;
    };
    let Some(sources) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_SOURCES)) else {
        return;
    };
    if sources.size() == 0 {
        return;
    }
    let snap = sources.as_array(s);
    for i in 0..snap.length() {
        let Some(ts_st) = idx_arr(s, snap, i) else {
            continue;
        };
        if idx_bool(s, ts_st, TS_ABORTED) {
            let _ = sources.delete(s, ts_st.into());
            continue;
        }
        if ts_matches_doc(s, ts_st, doc) {
            schedule_ts_refresh(s, g, ts_st);
        }
    }
}

/// Synchronously stops all `ToolSource`s whose observer document (`TS_OBS_ST`)
/// is being unloaded/detached, clearing `tools` and `ready` without firing `change`.
pub(super) fn stop_tool_sources_for_observer(s: &mut Scope<'_, '_>, g: Obj<'_>, obs_st: Arr<'_>) {
    let Some(sources) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_SOURCES)) else {
        return;
    };
    if sources.size() == 0 {
        return;
    }
    let snap = sources.as_array(s);
    for i in 0..snap.length() {
        let Some(ts_st) = idx_arr(s, snap, i) else {
            continue;
        };
        if idx_arr(s, ts_st, TS_OBS_ST).is_some_and(|o| o.strict_equals(obs_st.into())) {
            ts_st.set_index(s, TS_ABORTED, v8::Boolean::new(s, true).into());
            ts_st.set_index(s, TS_READY, v8::Boolean::new(s, false).into());
            let empty = make_frozen_array_in_realm(s, g, obs_st, &[]);
            ts_st.set_index(s, TS_TOOLS, empty.into());
            ts_st.set_index(s, TS_LAST_RECS, v8::Array::new(s, 0).into());
            let _ = sources.delete(s, ts_st.into());
        }
    }
}

webidl_cb!(pub(super) fn cb_ts_refresh(scope, global, args) -> Option<()> {
    let ts_st = as_arr(args.data())?;
    ts_st.set_index(scope, TS_PENDING, v8::Boolean::new(scope, false).into());
    refresh_tool_source(scope, global, ts_st);
});

webidl_cb!(pub(super) fn cb_ts_fire_change(scope, global, args) -> Option<()> {
    let ts_st = as_arr(args.data())?;
    let obs_st = idx_arr(scope, ts_st, TS_OBS_ST)?;
    if !idx_obj(scope, obs_st, ST_DOC).is_some_and(|d| active(scope, d)) {
        return None;
    }
    if let Some(ts_obj) = idx_obj(scope, ts_st, TS_OBJ) {
        fire_event_on_target(scope, global, ts_obj, Some(obs_st), "Event", "change", None);
    }
});

webidl_cb!(pub(super) fn cb_ts_abort(scope, global, args) -> Option<()> {
    let ts_st = as_arr(args.data())?;
    if idx_bool(scope, ts_st, TS_ABORTED) {
        return None;
    }
    ts_st.set_index(scope, TS_ABORTED, v8::Boolean::new(scope, true).into());
    if let Some(sources) = get_realm(scope, global).and_then(|r| idx_set(scope, r, REALM_SOURCES)) {
        let _ = sources.delete(scope, ts_st.into());
    }
    let had_tools = idx_arr(scope, ts_st, TS_TOOLS).is_some_and(|a| a.length() > 0);
    let had_ready = idx_bool(scope, ts_st, TS_READY);
    ts_st.set_index(scope, TS_READY, v8::Boolean::new(scope, false).into());
    if let Some(obs_st) = idx_arr(scope, ts_st, TS_OBS_ST) {
        let empty = make_frozen_array_in_realm(scope, global, obs_st, &[]);
        ts_st.set_index(scope, TS_TOOLS, empty.into());
        ts_st.set_index(scope, TS_LAST_RECS, v8::Array::new(scope, 0).into());
        if (had_tools || had_ready)
            && idx_obj(scope, obs_st, ST_DOC).is_some_and(|d| active(scope, d))
        {
            later(scope, global, cb_ts_fire_change, Some(ts_st.into()));
        }
    }
});

webidl_cb!(pub(super) fn cb_ts_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            &format!("{WHAT_TS_CTOR}: Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            &format!("{WHAT_TS_CTOR}: 1 argument required, but only 0 present."),
        );
        return None;
    }
    let obs_win = current_realm_win(scope, global)
        .or_else(|| active_incumbent_window(scope, global))
        .unwrap_or_else(|| Local::new(scope, global));
    let obs_doc = prop_obj(scope, obs_win, "document").or_else(|| prop_obj(scope, global, "document"))?;
    let _ = for_doc(scope, global, obs_doc)?;
    let obs_st = state_of_doc(scope, obs_doc)?;
    if !active(scope, obs_doc) {
        let msg = format!("{WHAT_TS_CTOR}: the document is not fully active.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", Some(obs_st));
        return None;
    }
    let source_val = args.get(0);
    let Some(fe_opt) = resolve_source_bc(scope, global, source_val) else {
        throw_type_error(
            scope,
            &format!("{WHAT_TS_CTOR}: parameter 1 is not of type 'Window'."),
        );
        return None;
    };
    if !is_source_bc_live(scope, global, fe_opt) {
        let msg = format!("{WHAT_TS_CTOR}: the source window has no browsing context.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", Some(obs_st));
        return None;
    }
    let opts_val = args.get(1);
    let mut from_set: Option<Local<v8::Set>> = None;
    if !opts_val.is_undefined() && !opts_val.is_null() {
        let Some(oo) = as_obj(opts_val) else {
            throw_type_error(
                scope,
                &format!("{WHAT_TS_CTOR}: parameter 2 is not of type 'ToolSourceOptions'."),
            );
            return None;
        };
        let fo = get_prop(scope, oo, "fromOrigins")?;
        if !fo.is_undefined() {
            let set = v8::Set::new(scope);
            for o in str_seq(scope, fo, "fromOrigins")? {
                let Some(norm) = normalize_secure_origin(&o) else {
                    let msg = format!(
                        "{WHAT_TS_CTOR}: '{o}' is not a valid potentially trustworthy origin."
                    );
                    fail_dex::<()>(scope, global, &msg, "SecurityError", Some(obs_st));
                    return None;
                };
                let nv = v8_str(scope, &norm);
                let _ = set.add(scope, nv.into());
            }
            from_set = Some(set);
        }
    }
    let signal = to_signal(scope, global, opts_val, WHAT_TS_CTOR)?;
    let nt = args.new_target();
    let ts_val = reflect_construct(scope, global, "EventTarget", &[], nt)?;
    let ts_obj = as_obj(ts_val)?;
    let empty_tools = make_frozen_array_in_realm(scope, global, obs_st, &[]);
    let already_aborted = signal.is_some_and(|sig| prop_bool(scope, sig, "aborted"));
    let null_v: Val = v8::null(scope).into();
    let elems: [Val; 11] = [
        ts_obj.into(),
        obs_st.into(),
        source_val,
        fe_opt.map_or(null_v, Into::into),
        from_set.map_or(null_v, Into::into),
        empty_tools.into(),
        v8::Array::new(scope, 0).into(),
        null_v,
        v8::Boolean::new(scope, already_aborted).into(),
        v8::Boolean::new(scope, false).into(),
        v8::Boolean::new(scope, false).into(),
    ];
    let ts_st = v8::Array::new_with_elements(scope, &elems);
    set_priv_val(scope, ts_obj, PRIV_TS_STATE, ts_st.into());
    if !already_aborted {
        let realm = get_or_init_realm(scope, global);
        if let Some(sources) = idx_set(scope, realm, REALM_SOURCES) {
            let _ = sources.add(scope, ts_st.into());
        }
        if let Some(sig) = signal
            && let Some(cb) = mk_cb(scope, cb_ts_abort, 0, Some(ts_st.into()))
        {
            add_ev_once(scope, sig, "abort", cb);
        }
        schedule_ts_refresh(scope, global, ts_st);
    }
    rv.set(ts_obj.into());
});

webidl_cb!(pub(super) fn cb_ts_source_get(scope, args, mut rv) -> Option<()> {
    let ts_st = need_ts_state(scope, args.this().into())?;
    let val = ts_st
        .get_index(scope, TS_SOURCE_PROXY)
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(pub(super) fn cb_ts_tools_get(scope, args, mut rv) -> Option<()> {
    let ts_st = need_ts_state(scope, args.this().into())?;
    let val = ts_st
        .get_index(scope, TS_TOOLS)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    rv.set(val);
});

webidl_cb!(pub(super) fn cb_ts_ready_get(scope, args, mut rv) -> Option<()> {
    let ts_st = need_ts_state(scope, args.this().into())?;
    rv.set_bool(idx_bool(scope, ts_st, TS_READY));
});

webidl_cb!(pub(super) fn cb_ts_onchange_get(scope, args, mut rv) -> Option<()> {
    let ts_st = need_ts_state(scope, args.this().into())?;
    let val = ts_st
        .get_index(scope, TS_ONCHANGE)
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(pub(super) fn cb_ts_onchange_set(scope, args) -> Option<()> {
    let ts_st = need_ts_state(scope, args.this().into())?;
    let v = args.get(0);
    let stored: Val = if v.is_function() {
        v
    } else {
        v8::null(scope).into()
    };
    ts_st.set_index(scope, TS_ONCHANGE, stored);
});

// ============================================================================
// CDP bridge operations & ModelContext.prototype.resumeTool
// ============================================================================

fn seed_top_doc(s: &mut Scope<'_, '_>, g: Obj<'_>) {
    if get_prop(s, g, "isSecureContext").is_none_or(|v| !v.is_false())
        && let Some(doc) = prop_obj(s, g, "document")
    {
        v8::tc_scope!(let tc, s);
        let _ = for_doc(tc, g, doc);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let Some(live) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_LIVE)) else {
        return;
    };
    let snap = live.as_array(s);
    for i in 0..snap.length() {
        if let Some(o) = idx_arr(s, snap, i)
            && idx_obj(s, o, ST_DOC).is_some_and(|d| active(s, d))
        {
            forms_d2::discover(s, g, o);
        }
    }
}

pub(super) fn cdp_tools<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, unannounced_only: bool) -> Arr<'s> {
    seed_top_doc(s, g);
    let mut items: Vec<Val> = Vec::new();
    let Some(live) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_LIVE)) else {
        return v8::Array::new(s, 0);
    };
    let snap = live.as_array(s);
    for i in 0..snap.length() {
        let Some(o) = idx_arr(s, snap, i) else {
            continue;
        };
        if !idx_obj(s, o, ST_DOC).is_some_and(|d| active(s, d)) {
            continue;
        }
        let Some(tools) = idx_map(s, o, ST_TOOLS) else {
            continue;
        };
        for rec in map_values_arr(s, tools) {
            if !unannounced_only || !idx_bool(s, rec, REC_CDP_SENT) {
                rec.set_index(s, REC_CDP_SENT, v8::Boolean::new(s, true).into());
                items.push(describe_tool(s, g, rec).into());
            }
        }
    }
    v8::Array::new_with_elements(s, &items)
}

pub(super) fn cdp_invoke<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    frame_id_val: Val<'_>,
    tool_name_val: Val<'_>,
    input_val: Val<'_>,
) -> Option<Val<'s>> {
    seed_top_doc(s, g);
    let realm = get_or_init_realm(s, g);
    if let Some(live) = idx_set(s, realm, REALM_LIVE) {
        let snap = live.as_array(s);
        for i in 0..snap.length() {
            let Some(o) = idx_arr(s, snap, i) else {
                continue;
            };
            let Some(odoc) = idx_obj(s, o, ST_DOC).filter(|d| active(s, *d)) else {
                continue;
            };
            let fid_v: Val = match frame_id_of(s, g, odoc) {
                Some(f) => v8_str(s, &f).into(),
                None => v8::null(s).into(),
            };
            if !fid_v.strict_equals(frame_id_val) {
                continue;
            }
            let Some(rec) = idx_map(s, o, ST_TOOLS)
                .and_then(|m| m.get(s, tool_name_val))
                .and_then(as_arr)
            else {
                continue;
            };
            let Some(mc) = idx_obj(s, o, ST_MC) else {
                continue;
            };
            realm.set_index(s, REALM_CDP_LAST, v8::null(s).into());
            let tool_obj = make_tool_obj(s, g, rec, o, o);
            let u: Val = v8::undefined(s).into();
            if let Some(p) = execute_tool_promise(s, g, mc.into(), tool_obj.into(), input_val, u) {
                attach_noop_catch(s, p);
            }
            let last = realm
                .get_index(s, REALM_CDP_LAST)
                .unwrap_or_else(|| v8::null(s).into());
            if last.is_null() {
                let msg = v8_str(s, "The tool could not be invoked");
                let err = v8::Exception::error(s, msg);
                s.throw_exception(err);
                return None;
            }
            return Some(last);
        }
    }
    let tn = tool_name_val.to_rust_string_lossy(s);
    let msg = v8_str(s, &format!("No tool named {tn} in that frame"));
    let err = v8::Exception::error(s, msg);
    s.throw_exception(err);
    None
}

pub(super) fn cdp_cancel(s: &mut Scope<'_, '_>, g: Obj<'_>, inv_id: Val<'_>) -> bool {
    let Some(inv) = get_realm(s, g)
        .and_then(|r| idx_map(s, r, REALM_CDP_INV))
        .and_then(|m| m.get(s, inv_id))
        .and_then(as_arr)
    else {
        return false;
    };
    let st = idx_arr(s, inv, INV_ST);
    let reason = dex(s, g, "The tool invocation was canceled.", "AbortError", st);
    inv_cancel_now(s, g, inv, reason);
    true
}

fn resume_tool_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    argc: i32,
    token_val: Val<'_>,
    cb_val: Val<'_>,
) -> Option<Val<'s>> {
    const WHAT_RESUME: &str = "Failed to execute 'resumeTool' on 'ModelContext'";
    let st = need_mc_state(s, this)?;
    if !check_policy(s, g, st, WHAT_RESUME) {
        return None;
    }
    if !idx_obj(s, st, ST_DOC).is_some_and(|d| active(s, d)) {
        let msg = format!("{WHAT_RESUME}: the document is not fully active.");
        return fail_dex(s, g, &msg, "InvalidStateError", Some(st));
    }
    if argc < 2 {
        return fail_type(
            s,
            &format!("{WHAT_RESUME}: 2 arguments required, but only {argc} present."),
        );
    }
    let _token = token_val.to_string(s)?;
    if !cb_val.is_function() {
        return fail_type(
            s,
            &format!("{WHAT_RESUME}: parameter 2 is not of type 'Function'."),
        );
    }
    let msg = format!("{WHAT_RESUME}: no suspended tool invocation matches the given token.");
    fail_dex(s, g, &msg, "NotFoundError", Some(st))
}

webidl_cb!(pub(super) fn cb_mc_resume_tool(scope, global, args, mut rv) {
    let (this, argc, a0, a1) = (args.this().into(), args.length(), args.get(0), args.get(1));
    v8::tc_scope!(let tc, scope);
    if let Some(p) = resume_tool_inner(tc, global, this, argc, a0, a1)
        && !tc.has_caught()
    {
        rv.set(p);
        return;
    }
    if let Some(exc) = tc.exception() {
        diting_runtime::tc_reset_safe!(tc);
        if let Some(p) = rejected_promise(tc, exc) {
            rv.set(p);
        }
    }
});
