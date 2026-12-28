//! Pure native V8 implementation of the WebMCP imperative API core:
//! per-document registry construction, visibility/peers, `ModelContext` methods
//! (`waitForToolsUntil`, `registerTool`, `getTools`, `executeTool`), invocation
//! lifecycle, and CDP registry operations (`tools`, `flushUnannounced`,
//! `invoke`, `cancel`, `onUnload`).
//!
//! Loaded from `webmcp_api.rs` via `#[path = "webmcp_core.rs"]`.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, get_priv_val, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32,
    idx_map, idx_obj, idx_set, idx_str_lossy, istr, priv_get_fn, prop_bool, prop_fn, prop_obj,
    rejected_promise, set_priv_val, set_prop_bool, set_prop_str, webidl_cb,
};
use std::collections::HashSet;

use v8::{self, GetPropertyNamesArgs, IndexFilter, KeyCollectionMode, Local, PropertyFilter};

use super::{
    Arr, CTOR_ABORT_CTRL, CTOR_ABORT_SIG, CTOR_ET, CTOR_MC, CTOR_TOOL, FLAG_DETACHED,
    FLAG_UNLOADED, MAX_TOOL_META_BYTES, MAX_TOOLS_PER_DOC, Obj, PRIV_DOC_MC, PRIV_MC_STATE,
    PRIV_TOOL_DATA, REALM_CDP_INV, REALM_CDP_LAST, REALM_CDP_SEQ, REALM_LIVE, REC_ANNOTATIONS,
    REC_CDP_SENT, REC_DESCRIPTION, REC_EXECUTE, REC_EXPOSED, REC_HAS_NLP, REC_IS_DECL, REC_NAME,
    REC_OUTPUT_SCHEMA, REC_SCHEMA, REC_STATE, REC_TITLE, ST_DOC, ST_FLAGS, ST_INCOMING,
    ST_OUTGOING, ST_TOOLS, ST_WAIT_COUNT, Scope, TD_ORIGIN, TD_OWNER, TD_REC, Val, WHAT_EXECUTE,
    active, add_ev_once, ctors_arr, dex, emit_cdp_event, error_d2, fail_dex, fail_range, fail_type,
    fire_event, flag_has, flag_set, forms_d2, frame_el_of, frame_id_of, get_or_init_realm,
    get_realm, later, manager_d2, mk_cb, nav_sentinel, need_mc_state, origin_of, policy_ok,
    promise_resolve_val, realm_of, rm_ev_tc, same_origin_docs, same_tree, schedule_microtask,
    settle_promise_in_realm, state_of_doc, tool_data_of, win_of_doc,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::crypto::crypto_keys::as_resolver;
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webmcp::{compare_tool_names, normalize_secure_origin, validate_tool_name};
use crate::worker_wire::CrossRealmCloneFail;

const MAX_EXPOSED_ORIGINS: usize = 64;
const MAX_CONCURRENT_INVOCATIONS: usize = 64;
const MAX_IO_BYTES: usize = 1024 * 1024;

// Active invocation context array (len 12)
const INV_SETTLED: u32 = 0;
pub(super) const INV_ST: u32 = 1;
const INV_TST: u32 = 2;
const INV_REC: u32 = 3;
const INV_ID: u32 = 4;
const INV_FRAME_ID: u32 = 5;
const INV_SIGNAL: u32 = 6;
const INV_ON_ABORT: u32 = 7;
const INV_CTRL: u32 = 8;
const INV_RESOLVER: u32 = 9;
const INV_NAME: u32 = 10;
const INV_MODE: u32 = 11; // 0=executeTool string, 1=Tool.execute JSON, 2=Tool.execute structured

// Pending registerTool microtask context array (len 7)
const REG_ST: u32 = 0;
const REG_REC: u32 = 1;
const REG_SIGNAL: u32 = 2;
const REG_RESOLVER: u32 = 3;
const REG_PENDING: u32 = 4;
const REG_EARLY_FN: u32 = 5;
const REG_WHAT: u32 = 6;

const WHAT_REGISTER: &str = "Failed to execute 'registerTool' on 'ModelContext'";
const WHAT_GET_TOOLS: &str = "Failed to execute 'getTools' on 'ModelContext'";
const WHAT_WAIT: &str = "Failed to execute 'waitForToolsUntil' on 'ModelContext'";
const WHAT_TOOL_EXECUTE: &str = "Failed to execute 'execute' on 'Tool'";
const ANNOTATION_KEYS: [&str; 4] = [
    "readOnlyHint",
    "untrustedContentHint",
    "consequentialHint",
    "debugging",
];

pub(super) enum OriginFilter<'a> {
    All,
    Set(Option<&'a HashSet<String>>),
}

macro_rules! promise_cb {
    ($scope:expr, $rv:expr, $tc:ident => $body:expr) => {{
        v8::tc_scope!(let $tc, $scope);
        if let Some(p) = $body {
            if !$tc.has_caught() {
                $rv.set(p);
                return;
            }
        }
        if $tc.has_terminated() || $tc.is_execution_terminating() {
            let _ = $tc.rethrow();
            return;
        }
        if let Some(exc) = $tc.exception() {
            diting_runtime::tc_reset_safe!($tc);
            if let Some(p) = rejected_promise($tc, exc) {
                $rv.set(p);
            }
        }
    }};
}

pub(super) fn map_values_arr<'s>(s: &mut Scope<'s, '_>, map: Local<'_, v8::Map>) -> Vec<Arr<'s>> {
    let flat = map.as_array(s);
    let mut out = Vec::with_capacity((flat.length() / 2) as usize);
    let mut i = 0;
    while i + 1 < flat.length() {
        if let Some(v) = idx_arr(s, flat, i + 1) {
            out.push(v);
        }
        i += 2;
    }
    out
}

// ============================================================================
// Document registry, visibility, peers, Tool objects, and notifications
// ============================================================================

pub(super) fn for_doc<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, doc: Obj<'_>) -> Option<Obj<'s>> {
    let doc_u = unwrap_platform_proxy(s, doc)?;
    if let Some(mc) = get_priv_val(s, doc_u, PRIV_DOC_MC).and_then(as_obj) {
        return Some(mc);
    }
    let ctors = ctors_arr(s, g)?;
    let (mc_ctor, et_ctor) = (idx_obj(s, ctors, CTOR_MC)?, idx_fn(s, ctors, CTOR_ET)?);
    let reflect = prop_obj(s, g, "Reflect")?;
    let construct_fn = prop_fn(s, reflect, "construct")?;
    let empty = v8::Array::new(s, 0);
    let mc = as_obj(construct_fn.call(
        s,
        reflect.into(),
        &[et_ctor.into(), empty.into(), mc_ctor.into()],
    )?)?;
    let fe = frame_el_of(s, doc);
    let g_loc = Local::new(s, g);
    let doc_l = Local::new(s, doc);
    let win = win_of_doc(s, doc)
        .or_else(|| fe.and_then(|f| prop_obj(s, f, "_iframeWin")))
        .unwrap_or(g_loc);
    let (null_v, undef): (Val, Val) = (v8::null(s).into(), v8::undefined(s).into());
    let elems: [Val; 16] = [
        mc.into(),
        doc_l.into(),
        win.into(),
        v8::Map::new(s).into(),
        null_v,
        null_v,
        null_v,
        v8::Set::new(s).into(),
        v8::Set::new(s).into(),
        v8::Integer::new(s, 0).into(),
        undef,
        undef,
        null_v,
        null_v,
        null_v,
        v8::Integer::new(s, 0).into(),
    ];
    let st = v8::Array::new_with_elements(s, &elems);
    set_priv_val(s, mc, PRIV_MC_STATE, st.into());
    set_priv_val(s, doc_u, PRIV_DOC_MC, mc.into());
    let realm = get_or_init_realm(s, g);
    if let Some(live) = idx_set(s, realm, REALM_LIVE) {
        let _ = live.add(s, st.into());
    }
    forms_d2::attach(s, g, st);
    Some(mc)
}

pub(super) fn visible(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    rec: Arr<'_>,
    caller: Arr<'_>,
    from: OriginFilter<'_>,
) -> bool {
    let Some(owner) = idx_arr(s, rec, REC_STATE) else {
        return false;
    };
    if owner.strict_equals(caller.into()) {
        return true;
    }
    let (Some(odoc), Some(cdoc)) = (idx_obj(s, owner, ST_DOC), idx_obj(s, caller, ST_DOC)) else {
        return false;
    };
    if same_origin_docs(s, g, odoc, cdoc) {
        return true;
    }
    let (to, caller_orig) = (origin_of(s, g, odoc), origin_of(s, g, cdoc));
    if to == "null" || caller_orig == "null" {
        return false;
    }
    match from {
        OriginFilter::All => {}
        OriginFilter::Set(Some(set)) if set.contains(&to) => {}
        _ => return false,
    }
    let Some(exposed) = idx_arr(s, rec, REC_EXPOSED) else {
        return false;
    };
    (0..exposed.length())
        .any(|i| idx_str_lossy(s, exposed, i).as_deref() == Some(caller_orig.as_str()))
}

pub(super) fn peers<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, st: Arr<'_>) -> Vec<Arr<'s>> {
    let mut out = Vec::new();
    let Some(st_doc) = idx_obj(s, st, ST_DOC) else {
        return out;
    };
    let st_loc = Local::new(s, st);
    let Some(live) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_LIVE)) else {
        out.push(st_loc);
        return out;
    };
    let arr = live.as_array(s);
    for i in 0..arr.length() {
        let Some(o) = idx_arr(s, arr, i) else {
            continue;
        };
        if o.strict_equals(st.into()) {
            out.push(o);
            continue;
        }
        let Some(odoc) = idx_obj(s, o, ST_DOC) else {
            continue;
        };
        let is_act = active(s, odoc);
        if is_act && same_tree(s, g, odoc, st_doc) {
            out.push(o);
        } else if !is_act && idx_map(s, o, ST_TOOLS).is_none_or(|m| m.size() == 0) {
            let _ = live.delete(s, o.into());
        }
    }
    out
}

pub(super) fn clone_annotations<'s>(s: &mut Scope<'s, '_>, ann: Obj<'_>) -> Obj<'s> {
    let out = v8::Object::new(s);
    if let Some(names) = ann.get_own_property_names(
        s,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ONLY_ENUMERABLE | PropertyFilter::SKIP_SYMBOLS,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    ) {
        for i in 0..names.length() {
            if let Some(k) = names.get_index(s, i)
                && let Some(v) = ann.get(s, k)
            {
                let _ = out.set(s, k, v);
            }
        }
    }
    out
}

pub(super) fn describe_tool<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, rec: Arr<'_>) -> Obj<'s> {
    let d = v8::Object::new(s);
    if let Some(n) = rec.get_index(s, REC_NAME) {
        set_prop(s, d, "name", n);
    }
    if let Some(desc) = rec.get_index(s, REC_DESCRIPTION) {
        set_prop(s, d, "description", desc);
    }
    if let Some(doc) = idx_arr(s, rec, REC_STATE).and_then(|o| idx_obj(s, o, ST_DOC)) {
        let fid: Val = match frame_id_of(s, g, doc) {
            Some(f) => v8_str(s, &f).into(),
            None => v8::null(s).into(),
        };
        set_prop(s, d, "frameId", fid);
        let orig = origin_of(s, g, doc);
        set_prop_str(s, d, "origin", &orig);
    }
    if let Some(t) = rec
        .get_index(s, REC_TITLE)
        .and_then(as_str)
        .filter(|t| t.length() > 0)
    {
        set_prop(s, d, "title", t.into());
    }
    for (slot, prop) in [
        (REC_SCHEMA, "inputSchema"),
        (REC_OUTPUT_SCHEMA, "outputSchema"),
    ] {
        if let Some(p) = rec
            .get_index(s, slot)
            .and_then(as_str)
            .and_then(|sc| v8::json::parse(s, sc))
        {
            set_prop(s, d, prop, p);
        }
    }
    if let Some(ann) = idx_obj(s, rec, REC_ANNOTATIONS) {
        let cloned = clone_annotations(s, ann);
        set_prop(s, d, "annotations", cloned.into());
    }
    d
}

pub(super) fn emit_single_tool(s: &mut Scope<'_, '_>, g: Obj<'_>, method: &str, rec: Arr<'_>) {
    let params = v8::Object::new(s);
    let d: Val = describe_tool(s, g, rec).into();
    let arr = v8::Array::new_with_elements(s, &[d]);
    set_prop(s, params, "tools", arr.into());
    emit_cdp_event(s, g, method, params);
}

pub(super) fn win_face_of<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, o: Arr<'_>) -> Val<'s> {
    let g_loc = Local::new(s, g);
    let Some(doc) = idx_obj(s, o, ST_DOC) else {
        return g_loc.into();
    };
    let fe = frame_el_of(s, doc);
    if let Some(fe_obj) = fe
        && prop_bool(s, fe_obj, "_isAuxPopup")
        && let Some(ret) =
            prop_obj(s, fe_obj, "_auxPopupReturn").or_else(|| prop_obj(s, fe_obj, "_iframeWin"))
    {
        return ret.into();
    }
    let mut w: Val = prop_obj(s, doc, "defaultView").unwrap_or(g_loc).into();
    if let (Some(fe_obj), Some(face_fn)) = (fe, priv_get_fn(s, g, b"diting#g:frameWindowFace")) {
        v8::tc_scope!(let tc, s);
        if let Some(res) = face_fn.call(tc, g.into(), &[fe_obj.into()])
            && res.boolean_value(tc)
        {
            w = res;
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    w
}

pub(super) fn make_tool_obj<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    rec: Arr<'_>,
    owner: Arr<'_>,
    caller: Arr<'_>,
) -> Obj<'s> {
    let caller_win = realm_of(s, g, Some(caller));
    let child_proto = (!caller_win.strict_equals(g.into()))
        .then(|| prop_obj(s, caller_win, "Tool").and_then(|tc| prop_obj(s, tc, "prototype")))
        .flatten();
    let proto = child_proto
        .or_else(|| {
            ctors_arr(s, g)
                .and_then(|c| idx_obj(s, c, CTOR_TOOL))
                .and_then(|tc| prop_obj(s, tc, "prototype"))
        })
        .or_else(|| prop_obj(s, g, "Object").and_then(|oc| prop_obj(s, oc, "prototype")));
    let obj = proto.map_or_else(
        || v8::Object::new(s),
        |p| v8::Object::with_prototype_and_properties(s, p.into(), &[], &[]),
    );
    let orig = idx_obj(s, owner, ST_DOC)
        .map(|d| origin_of(s, g, d))
        .unwrap_or_else(|| "null".to_string());
    let elems: [Val; 4] = [
        Local::new(s, rec).into(),
        Local::new(s, owner).into(),
        v8_str(s, &orig).into(),
        Local::new(s, caller).into(),
    ];
    let td = v8::Array::new_with_elements(s, &elems);
    set_priv_val(s, obj, PRIV_TOOL_DATA, td.into());
    obj
}

fn notify(s: &mut Scope<'_, '_>, g: Obj<'_>, owner: Arr<'_>, rec: Arr<'_>, removed: bool) {
    if !removed {
        rec.set_index(s, REC_CDP_SENT, v8::Boolean::new(s, true).into());
    }
    let ev = if removed {
        "WebMCP.toolsRemoved"
    } else {
        "WebMCP.toolsAdded"
    };
    emit_single_tool(s, g, ev, rec);
    for o in peers(s, g, owner) {
        let ok = o.strict_equals(owner.into())
            || (idx_obj(s, o, ST_DOC).is_some_and(|d| policy_ok(s, g, d))
                && visible(s, g, rec, o, OriginFilter::All));
        if ok {
            fire_event(s, g, o, "Event", "toolchange", None);
        }
    }
    manager_d2::notify_tool_sources_for_state(s, g, owner);
}

// ============================================================================
// WebIDL validation & conversion helpers
// ============================================================================

pub(super) fn check_policy(s: &mut Scope<'_, '_>, g: Obj<'_>, st: Arr<'_>, what: &str) -> bool {
    if idx_obj(s, st, ST_DOC).is_some_and(|d| policy_ok(s, g, d)) {
        return true;
    }
    let msg = format!("{what}: the 'tools' permissions policy is disabled in this frame.");
    fail_dex::<()>(s, g, &msg, "NotAllowedError", Some(st));
    false
}

fn conv_annotations<'s>(s: &mut Scope<'s, '_>, val: Val<'_>) -> Option<Option<Obj<'s>>> {
    if val.is_undefined() || val.is_null() {
        return Some(None);
    }
    let Some(a) = as_obj(val) else {
        return fail_type(
            s,
            &format!("{WHAT_REGISTER}: annotations is not an object."),
        );
    };
    let out = v8::Object::new(s);
    for k in ANNOTATION_KEYS {
        let v = get_prop(s, a, k)?;
        set_prop_bool(s, out, k, v.boolean_value(s));
    }
    Some(Some(out))
}

pub(super) fn req_member<'s>(s: &mut Scope<'s, '_>, obj: Obj<'_>, key: &str) -> Option<Val<'s>> {
    let v = get_prop(s, obj, key)?;
    if v.is_undefined() {
        return fail_type(
            s,
            &format!("Failed to read the '{key}' property: required member is undefined."),
        );
    }
    Some(v)
}

pub(super) fn str_seq(s: &mut Scope<'_, '_>, val: Val<'_>, what: &str) -> Option<Vec<String>> {
    let not_iter = format!("{what} is not iterable.");
    let Some(obj) = as_obj(val) else {
        return fail_type(s, &not_iter);
    };
    let sym = v8::Symbol::get_iterator(s);
    let Some(iter_fn) = as_fn(obj.get(s, sym.into())?) else {
        return fail_type(s, &not_iter);
    };
    let Some(iter_obj) = as_obj(iter_fn.call(s, obj.into(), &[])?) else {
        return fail_type(s, &not_iter);
    };
    let Some(next_fn) = as_fn(get_prop(s, iter_obj, "next")?) else {
        return fail_type(s, &not_iter);
    };
    let mut out = Vec::new();
    loop {
        let Some(step) = as_obj(next_fn.call(s, iter_obj.into(), &[])?) else {
            return fail_type(s, "Iterator result is not an object.");
        };
        if get_prop(s, step, "done")?.boolean_value(s) {
            break;
        }
        let item = get_prop(s, step, "value")?.to_string(s)?;
        out.push(item.to_rust_string_lossy(s));
        if out.len() > MAX_EXPOSED_ORIGINS {
            let msg = format!("{what} exceeds maximum length ({MAX_EXPOSED_ORIGINS}).");
            return fail_range(s, &msg);
        }
    }
    Some(out)
}

pub(super) fn to_signal<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    opts: Val<'_>,
    what: &str,
) -> Option<Option<Obj<'s>>> {
    if opts.is_undefined() || opts.is_null() {
        return Some(None);
    }
    let Some(o) = as_obj(opts) else {
        return fail_type(s, &format!("{what}: options is not an object."));
    };
    let sig = get_prop(s, o, "signal")?;
    if sig.is_undefined() {
        return Some(None);
    }
    let ctor = ctors_arr(s, g)
        .and_then(|c| idx_obj(s, c, CTOR_ABORT_SIG))
        .or_else(|| prop_obj(s, g, "AbortSignal"));
    if !ctor.is_some_and(|c| is_instance_of_ctor(s, sig, c)) {
        return fail_type(s, &format!("{what}: signal is not an AbortSignal."));
    }
    Some(as_obj(sig))
}

pub(super) fn stringify_checked<'s>(
    s: &mut Scope<'s, '_>,
    val: Val<'_>,
    unserializable_msg: &str,
) -> Option<Local<'s, v8::String>> {
    let out = {
        v8::tc_scope!(let tc, s);
        let res = v8::json::stringify(tc, val);
        if tc.has_caught() {
            tc.rethrow();
            return None;
        }
        res
    };
    let out = out.filter(|st| !(st.length() == 9 && st.to_rust_string_lossy(s) == "undefined"));
    out.or_else(|| fail_type(s, unserializable_msg))
}

pub(super) fn validate_schema<'s>(
    s: &mut Scope<'s, '_>,
    val: Val<'_>,
    field: &str,
    what: &str,
) -> Option<Option<Local<'s, v8::String>>> {
    if val.is_undefined() {
        return Some(None);
    }
    if as_obj(val).is_none() {
        return fail_type(s, &format!("{what}: {field} is not an object."));
    }
    let serialized = stringify_checked(s, val, &format!("{what}: {field} is not serializable."))?;
    let parsed = v8::json::parse(s, serialized)?;
    if !parsed.is_object() || parsed.is_null() || parsed.is_array() {
        return fail_type(
            s,
            &format!("{what}: {field} must serialize to a JSON object."),
        );
    }
    Some(Some(serialized))
}

fn serialize_result_json<'s>(s: &mut Scope<'s, '_>, v: Val<'_>) -> Option<Local<'s, v8::String>> {
    if v.is_undefined() {
        return Some(istr(s, b"null"));
    }
    if v.is_symbol() || v.is_function() {
        return fail_type(s, "Tool output is not serializable.");
    }
    let st = stringify_checked(s, v, "Tool output is not serializable.")?;
    if st.length() > MAX_IO_BYTES {
        return fail_range(s, "Tool output exceeds maximum size.");
    }
    Some(st)
}

fn to_execute_tool_string<'s>(s: &mut Scope<'s, '_>, g: Obj<'_>, v: Val<'_>) -> Option<Val<'s>> {
    if v.strict_equals(nav_sentinel(s, g)) {
        return Some(v8::null(s).into());
    }
    if v.is_undefined() {
        return Some(istr(s, b"null").into());
    }
    if let Some(st) = as_str(v) {
        if st.length() > MAX_IO_BYTES {
            return fail_range(s, "Tool output exceeds maximum size.");
        }
        return Some(Local::new(s, v));
    }
    let json_st = serialize_result_json(s, v)?;
    if json_st.length() >= 2 {
        let mut head = [0u16; 1];
        json_st.write_v2(s, 0, &mut head, v8::WriteFlags::empty());
        if head[0] == b'"' as u16
            && let Some(parsed) = v8::json::parse(s, json_st)
            && parsed.is_string()
        {
            return Some(parsed);
        }
    }
    Some(json_st.into())
}

fn fail_exec<T>(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    what: &str,
    name: &str,
    msg: &str,
    st: Arr<'_>,
) -> Option<T> {
    fail_dex(s, g, &format!("{what}: {msg}"), name, Some(st))
}

// ============================================================================
// ModelContext.prototype.{waitForToolsUntil, registerTool, getTools}
// ============================================================================

webidl_cb!(pub(super) fn cb_mc_wait_for_tools_until(scope, global, args) -> Option<()> {
    let st = need_mc_state(scope, args.this().into())?;
    if args.length() < 1 {
        throw_type_error(scope, &format!("{WHAT_WAIT}: 1 argument required, but only 0 present."));
        return None;
    }
    if !idx_obj(scope, st, ST_DOC).is_some_and(|d| active(scope, d)) {
        let msg = format!("{WHAT_WAIT}: the document is not fully active.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", Some(st));
        return None;
    }
    if check_policy(scope, global, st, WHAT_WAIT) {
        manager_d2::track_wait_for_tools_until(scope, global, st, args.get(0));
    }
});

fn register_tool_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    tool_val: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    let st = need_mc_state(s, this)?;
    if !check_policy(s, g, st, WHAT_REGISTER) {
        return None;
    }
    let Some(tool) = as_obj(tool_val) else {
        let msg = format!("{WHAT_REGISTER}: parameter 1 is not of type 'ModelContextTool'.");
        return fail_type(s, &msg);
    };
    let desc_s = req_member(s, tool, "description")?.to_string(s)?;
    let name_s = req_member(s, tool, "name")?.to_string(s)?;
    let title_raw = get_prop(s, tool, "title")?;
    // `to_rust_string_lossy` matches WebIDL USVString (`toWellFormed()`).
    let title_s = if title_raw.is_undefined() {
        istr(s, b"")
    } else {
        v8_str(s, &title_raw.to_string(s)?.to_rust_string_lossy(s))
    };
    let ann_raw = get_prop(s, tool, "annotations")?;
    let annotations = conv_annotations(s, ann_raw)?;
    let Some(exec_fn) = as_fn(req_member(s, tool, "execute")?) else {
        return fail_type(s, &format!("{WHAT_REGISTER}: execute is not a function."));
    };
    let in_raw = get_prop(s, tool, "inputSchema")?;
    let schema = validate_schema(s, in_raw, "inputSchema", WHAT_REGISTER)?;
    let out_raw = get_prop(s, tool, "outputSchema")?;
    let out_schema = validate_schema(s, out_raw, "outputSchema", WHAT_REGISTER)?;
    let meta_bytes = name_s.length()
        + desc_s.length()
        + title_s.length()
        + schema.map_or(0, |x| x.length())
        + out_schema.map_or(0, |x| x.length());
    if meta_bytes > MAX_TOOL_META_BYTES {
        let msg = format!(
            "{WHAT_REGISTER}: tool metadata and schema exceed {MAX_TOOL_META_BYTES} bytes."
        );
        return fail_range(s, &msg);
    }
    if !opts_val.is_undefined() && !opts_val.is_null() && as_obj(opts_val).is_none() {
        let msg = format!(
            "{WHAT_REGISTER}: parameter 2 is not of type 'ModelContextRegisterToolOptions'."
        );
        return fail_type(s, &msg);
    }
    let signal = to_signal(s, g, opts_val, WHAT_REGISTER)?;
    let exposed_raw = if let Some(oo) = as_obj(opts_val) {
        let ev = get_prop(s, oo, "exposedTo")?;
        if !ev.is_undefined() {
            str_seq(s, ev, "exposedTo")?
        } else {
            let evo = get_prop(s, oo, "exposedToOrigins")?;
            if !evo.is_undefined() {
                str_seq(s, evo, "exposedToOrigins")?
            } else {
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    if let Some(sig) = signal.filter(|sig| prop_bool(s, *sig, "aborted")) {
        let reason = get_prop(s, sig, "reason").unwrap_or_else(|| v8::undefined(s).into());
        return rejected_promise(s, reason);
    }
    let mut exp_vals: Vec<Val> = Vec::with_capacity(exposed_raw.len());
    for o in &exposed_raw {
        let Some(norm) = normalize_secure_origin(o) else {
            let msg =
                format!("{WHAT_REGISTER}: '{o}' is not a valid potentially trustworthy origin.");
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
        v8::Boolean::new(s, true).into(),
    ];
    let rec = v8::Array::new_with_elements(s, &rec_elems);
    finish_register_tool(s, g, st, rec, signal, WHAT_REGISTER)
}

pub(super) fn finish_register_tool<'s>(
    s: &mut Scope<'s, '_>,
    _g: Obj<'_>,
    st: Arr<'_>,
    rec: Arr<'_>,
    signal: Option<Obj<'_>>,
    what: &str,
) -> Option<Val<'s>> {
    let resolver = v8::PromiseResolver::new(s)?;
    let prom = resolver.get_promise(s);
    let null_v: Val = v8::null(s).into();
    let ctx_elems: [Val; 7] = [
        st.into(),
        rec.into(),
        signal.map_or(null_v, Into::into),
        resolver.into(),
        v8::Boolean::new(s, true).into(),
        null_v,
        v8_str(s, what).into(),
    ];
    let ctx = v8::Array::new_with_elements(s, &ctx_elems);
    if let Some(sig) = signal
        && let Some(early) = mk_cb(s, cb_reg_early_abort, 0, Some(ctx.into()))
    {
        ctx.set_index(s, REG_EARLY_FN, early.into());
        add_ev_once(s, sig, "abort", early);
    }
    let _ = schedule_microtask(s, cb_reg_microtask, Some(ctx.into()));
    Some(prom.into())
}

webidl_cb!(pub(super) fn cb_mc_register_tool(scope, global, args, mut rv) {
    let (this, a0, a1) = (args.this().into(), args.get(0), args.get(1));
    promise_cb!(scope, rv, tc => register_tool_inner(tc, global, this, a0, a1));
});

webidl_cb!(pub(super) fn cb_reg_early_abort(scope, args) -> Option<()> {
    let ctx = as_arr(args.data()).filter(|c| idx_bool(scope, *c, REG_PENDING))?;
    ctx.set_index(scope, REG_PENDING, v8::Boolean::new(scope, false).into());
    let reason = idx_obj(scope, ctx, REG_SIGNAL)
        .and_then(|s| get_prop(scope, s, "reason"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(res) =
        crate::webidl::core::v8_util::own_index(scope, ctx, REG_RESOLVER).and_then(as_resolver)
    {
        let _ = res.reject(scope, reason);
    }
});

webidl_cb!(pub(super) fn cb_reg_microtask(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data()).filter(|c| idx_bool(scope, *c, REG_PENDING))?;
    ctx.set_index(scope, REG_PENDING, v8::Boolean::new(scope, false).into());
    let sig_opt = idx_obj(scope, ctx, REG_SIGNAL);
    if let (Some(sig), Some(early)) = (sig_opt, idx_fn(scope, ctx, REG_EARLY_FN)) {
        rm_ev_tc(scope, sig, "abort", early, false);
    }
    let (Some(st), Some(rec), Some(resolver)) = (
        idx_arr(scope, ctx, REG_ST),
        idx_arr(scope, ctx, REG_REC),
        crate::webidl::core::v8_util::own_index(scope, ctx, REG_RESOLVER).and_then(as_resolver),
    ) else {
        return None;
    };
    let (Some(name_v), Some(tools)) =
        (rec.get_index(scope, REC_NAME), idx_map(scope, st, ST_TOOLS))
    else {
        return None;
    };
    let name_str = name_v.to_rust_string_lossy(scope);
    let desc_str = idx_str_lossy(scope, rec, REC_DESCRIPTION).unwrap_or_default();
    let has_nlp = idx_bool(scope, rec, REC_HAS_NLP);
    let what = idx_str_lossy(scope, ctx, REG_WHAT).unwrap_or_else(|| WHAT_REGISTER.to_string());
    let doc_active = idx_obj(scope, st, ST_DOC).is_some_and(|d| active(scope, d));
    let ws_only = has_nlp
        && desc_str
            .bytes()
            .all(|b| matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' '));
    let err_opt: Option<(&str, String)> = if !doc_active {
        Some(("InvalidStateError", "the document is not fully active.".to_string()))
    } else if validate_tool_name(&name_str).is_err() {
        Some(("InvalidStateError", format!("invalid tool name '{name_str}'.")))
    } else if ws_only {
        Some((
            "InvalidStateError",
            "tool description cannot be empty or ASCII whitespace.".to_string(),
        ))
    } else if tools.has(scope, name_v).unwrap_or(false) {
        Some(("InvalidStateError", format!("a tool named '{name_str}' is already registered.")))
    } else if tools.size() >= MAX_TOOLS_PER_DOC {
        Some((
            "QuotaExceededError",
            format!("maximum registered tools per document ({MAX_TOOLS_PER_DOC}) exceeded."),
        ))
    } else {
        None
    };
    if let Some((ename, tail)) = err_opt {
        let exc = dex(scope, global, &format!("{what}: {tail}"), ename, Some(st));
        settle_promise_in_realm(scope, global, st, resolver, false, exc);
        return None;
    }
    let _ = tools.set(scope, name_v, rec.into());
    if let Some(sig) = sig_opt {
        let pair = v8::Array::new_with_elements(scope, &[st.into(), rec.into()]);
        if let Some(cb) = mk_cb(scope, cb_reg_abort_unregister, 0, Some(pair.into())) {
            add_ev_once(scope, sig, "abort", cb);
        }
    }
    notify(scope, global, st, rec, false);
    let u: Val = v8::undefined(scope).into();
    settle_promise_in_realm(scope, global, st, resolver, true, u);
});

webidl_cb!(pub(super) fn cb_reg_abort_unregister(scope, global, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let (Some(st), Some(rec)) = (idx_arr(scope, pair, 0), idx_arr(scope, pair, 1)) else {
        return None;
    };
    let (Some(tools), Some(name_v)) =
        (idx_map(scope, st, ST_TOOLS), rec.get_index(scope, REC_NAME))
    else {
        return None;
    };
    if tools.get(scope, name_v).is_some_and(|cur| cur.strict_equals(rec.into())) {
        let _ = tools.delete(scope, name_v);
        notify(scope, global, st, rec, true);
    }
});

fn get_tools_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    let st = need_mc_state(s, this)?;
    if !check_policy(s, g, st, WHAT_GET_TOOLS) {
        return None;
    }
    let mut from_set: Option<Local<v8::Set>> = None;
    if !opts_val.is_undefined() && !opts_val.is_null() {
        let Some(oo) = as_obj(opts_val) else {
            let msg = format!("{WHAT_GET_TOOLS}: parameter 1 is not of type 'GetToolsOptions'.");
            return fail_type(s, &msg);
        };
        let fo = get_prop(s, oo, "fromOrigins")?;
        if !fo.is_undefined() {
            let set = v8::Set::new(s);
            for o in str_seq(s, fo, "fromOrigins")? {
                let Some(norm) = normalize_secure_origin(&o) else {
                    let msg = format!(
                        "{WHAT_GET_TOOLS}: '{o}' is not a valid potentially trustworthy origin."
                    );
                    return fail_dex(s, g, &msg, "SecurityError", Some(st));
                };
                let nv = v8_str(s, &norm);
                let _ = set.add(s, nv.into());
            }
            from_set = Some(set);
        }
    }
    if !idx_obj(s, st, ST_DOC).is_some_and(|d| active(s, d)) {
        let msg = format!("{WHAT_GET_TOOLS}: the document is not fully active.");
        return fail_dex(s, g, &msg, "InvalidStateError", Some(st));
    }
    let fv = from_set.map_or_else(|| v8::null(s).into(), Into::into);
    let ctx = v8::Array::new_with_elements(s, &[st.into(), fv]);
    schedule_microtask(s, cb_get_tools_microtask, Some(ctx.into())).map(Into::into)
}

webidl_cb!(pub(super) fn cb_mc_get_tools(scope, global, args, mut rv) {
    let (this, a0) = (args.this().into(), args.get(0));
    promise_cb!(scope, rv, tc => get_tools_inner(tc, global, this, a0));
});

webidl_cb!(pub(super) fn cb_get_tools_microtask(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let st = idx_arr(scope, ctx, 0)?;
    if !idx_obj(scope, st, ST_DOC).is_some_and(|d| active(scope, d)) {
        let msg = format!("{WHAT_GET_TOOLS}: the document is not fully active.");
        fail_dex::<()>(scope, global, &msg, "InvalidStateError", Some(st));
        return None;
    }
    forms_d2::discover(scope, global, st);
    let from_rust: Option<HashSet<String>> = idx_set(scope, ctx, 1).map(|set| {
        let a = set.as_array(scope);
        (0..a.length()).filter_map(|i| idx_str_lossy(scope, a, i)).collect()
    });
    let mut items: Vec<(String, Val)> = Vec::new();
    for o in peers(scope, global, st) {
        let Some(tools) = idx_map(scope, o, ST_TOOLS) else {
            continue;
        };
        for rec in map_values_arr(scope, tools) {
            if visible(scope, global, rec, st, OriginFilter::Set(from_rust.as_ref())) {
                let _ = win_face_of(scope, global, o);
                let name = idx_str_lossy(scope, rec, REC_NAME).unwrap_or_default();
                items.push((name, make_tool_obj(scope, global, rec, o, st).into()));
            }
        }
    }
    items.sort_by(|a, b| compare_tool_names(&a.0, &b.0));
    let vals: Vec<Val> = items.into_iter().map(|(_, v)| v).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
});

// ============================================================================
// ModelContext.prototype.executeTool + invocation lifecycle
// ============================================================================

fn inv_finish_common(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    inv: Arr<'_>,
    status: &str,
    extra: Option<(&str, Val<'_>)>,
) -> bool {
    if idx_bool(s, inv, INV_SETTLED) {
        return false;
    }
    inv.set_index(s, INV_SETTLED, v8::Boolean::new(s, true).into());
    if let Some(out) = idx_arr(s, inv, INV_ST).and_then(|st| idx_set(s, st, ST_OUTGOING)) {
        let _ = out.delete(s, inv.into());
    }
    if let Some(inc) = idx_arr(s, inv, INV_TST).and_then(|t| idx_set(s, t, ST_INCOMING)) {
        let _ = inc.delete(s, inv.into());
    }
    if let (Some(sig), Some(ab)) = (idx_obj(s, inv, INV_SIGNAL), idx_fn(s, inv, INV_ON_ABORT)) {
        rm_ev_tc(s, sig, "abort", ab, false);
    }
    let inv_id = inv
        .get_index(s, INV_ID)
        .unwrap_or_else(|| v8::null(s).into());
    if let Some(map) = get_realm(s, g).and_then(|r| idx_map(s, r, REALM_CDP_INV)) {
        let _ = map.delete(s, inv_id);
    }
    let params = v8::Object::new(s);
    set_prop(s, params, "invocationId", inv_id);
    if let Some(fid) = inv.get_index(s, INV_FRAME_ID) {
        set_prop(s, params, "frameId", fid);
    }
    set_prop_str(s, params, "status", status);
    if let Some((k, v)) = extra {
        set_prop(s, params, k, v);
    }
    emit_cdp_event(s, g, "WebMCP.toolResponded", params);
    true
}

fn inv_done(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    inv: Arr<'_>,
    resolve: bool,
    val: Val<'_>,
    status: &str,
    extra: Option<(&str, Val<'_>)>,
) {
    if !inv_finish_common(s, g, inv, status, extra) {
        return;
    }
    if let Some(res) =
        crate::webidl::core::v8_util::own_index(s, inv, INV_RESOLVER).and_then(as_resolver)
    {
        if let Some(st) = idx_arr(s, inv, INV_ST) {
            settle_promise_in_realm(s, g, st, res, resolve, val);
        } else {
            let _ = if resolve {
                res.resolve(s, val)
            } else {
                res.reject(s, val)
            };
        }
    }
}

fn inv_fail_detached(s: &mut Scope<'_, '_>, g: Obj<'_>, inv: Arr<'_>, st: Arr<'_>) {
    let msg = format!("{WHAT_EXECUTE}: the tool document was detached.");
    let exc = dex(s, g, &msg, "AbortError", Some(st));
    inv_done(s, g, inv, false, exc, "Canceled", None);
}

fn inv_fail_error(s: &mut Scope<'_, '_>, g: Obj<'_>, inv: Arr<'_>, err: Val<'_>, text: &str) {
    let et: Val = v8_str(s, text).into();
    inv_done(s, g, inv, false, err, "Error", Some(("errorText", et)));
}

pub(super) fn inv_cancel_now(s: &mut Scope<'_, '_>, g: Obj<'_>, inv: Arr<'_>, reason: Val<'_>) {
    if !inv_finish_common(s, g, inv, "Canceled", None) {
        return;
    }
    if let Some(res) =
        crate::webidl::core::v8_util::own_index(s, inv, INV_RESOLVER).and_then(as_resolver)
    {
        if let Some(st) = idx_arr(s, inv, INV_ST) {
            settle_promise_in_realm(s, g, st, res, false, reason);
        } else {
            let _ = res.reject(s, reason);
        }
    }
    later(s, g, cb_inv_cancel_later, Some(inv.into()));
}

pub(super) fn execute_tool_core<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    entry: Arr<'_>,
    input_val: Val<'_>,
    opts_val: Val<'_>,
    is_tool_execute: bool,
) -> Option<Val<'s>> {
    let what = if is_tool_execute {
        WHAT_TOOL_EXECUTE
    } else {
        WHAT_EXECUTE
    };
    if !check_policy(s, g, st, what) {
        return None;
    }
    let (rec, tst) = (idx_arr(s, entry, TD_REC)?, idx_arr(s, entry, TD_OWNER)?);
    if !is_tool_execute && !idx_bool(s, rec, REC_HAS_NLP) {
        return fail_exec(
            s,
            g,
            what,
            "InvalidStateError",
            "the tool does not have natural language properties.",
            st,
        );
    }
    let name_v = rec.get_index(s, REC_NAME)?;
    let origin_str = idx_str_lossy(s, entry, TD_ORIGIN).unwrap_or_default();
    let structured = is_tool_execute && !idx_bool(s, rec, REC_HAS_NLP);
    let args_obj = if structured {
        if input_val.is_undefined() {
            manager_d2::make_empty_obj_in_realm(s, g, tst)
        } else {
            if as_obj(input_val).is_none() {
                return fail_type(s, &format!("{what}: input is not an object."));
            }
            match manager_d2::structured_clone_in_realm_checked(s, g, st, tst, input_val) {
                Ok(v) => as_obj(v)?,
                Err(CrossRealmCloneFail::Serialize) => return None,
                Err(CrossRealmCloneFail::Deserialize) => {
                    return fail_exec(
                        s,
                        g,
                        what,
                        "DataCloneError",
                        "input could not be deserialized in the tool's realm.",
                        st,
                    );
                }
            }
        }
    } else {
        let arg_text = if input_val.is_undefined() {
            istr(s, b"{}")
        } else {
            if as_obj(input_val).is_none() {
                let msg = if is_tool_execute {
                    format!("{what}: parameter 1 is not an object.")
                } else {
                    format!("{what}: parameter 2 is not an object.")
                };
                return fail_type(s, &msg);
            }
            let msg = format!("{what}: input is not JSON serializable.");
            let st_json = stringify_checked(s, input_val, &msg)?;
            if st_json.length() > MAX_IO_BYTES {
                return fail_range(s, &format!("{what}: input exceeds maximum size."));
            }
            st_json
        };
        let Some(parsed) = manager_d2::parse_json_in_realm(s, g, tst, arg_text).and_then(as_obj)
        else {
            return fail_type(s, &format!("{what}: input is not a JSON object."));
        };
        parsed
    };
    let signal = to_signal(s, g, opts_val, what)?;
    if let Some(sig) = signal.filter(|sig| prop_bool(s, *sig, "aborted")) {
        let reason = get_prop(s, sig, "reason").unwrap_or_else(|| v8::undefined(s).into());
        return rejected_promise(s, reason);
    }
    let st_doc = idx_obj(s, st, ST_DOC)?;
    if !active(s, st_doc) {
        return fail_exec(
            s,
            g,
            what,
            "InvalidStateError",
            "the document is not fully active.",
            st,
        );
    }
    let realm = get_or_init_realm(s, g);
    let cdp_inv = idx_map(s, realm, REALM_CDP_INV)?;
    if cdp_inv.size() >= MAX_CONCURRENT_INVOCATIONS {
        let msg =
            format!("maximum concurrent tool invocations ({MAX_CONCURRENT_INVOCATIONS}) exceeded.");
        return fail_exec(s, g, what, "QuotaExceededError", &msg, st);
    }
    let tst_doc = idx_obj(s, tst, ST_DOC)?;
    let frame_detached = flag_has(s, tst, ST_FLAGS, FLAG_DETACHED)
        || frame_el_of(s, tst_doc).is_some_and(|fe| {
            if prop_bool(s, fe, "_isAuxPopup") {
                prop_obj(s, fe, "_iframeWin").is_some_and(|w| prop_bool(s, w, "closed"))
            } else {
                get_prop(s, fe, "isConnected").is_some_and(|v| v.is_false())
            }
        });
    if frame_detached {
        return fail_exec(
            s,
            g,
            what,
            "InvalidStateError",
            "the tool's frame is detached.",
            st,
        );
    }
    if (!is_tool_execute && !same_tree(s, g, st_doc, tst_doc)) || !active(s, tst_doc) {
        return fail_exec(
            s,
            g,
            what,
            "InvalidStateError",
            "the tool is not available.",
            st,
        );
    }
    let tst_tools = idx_map(s, tst, ST_TOOLS)?;
    if !tst_tools
        .get(s, name_v)
        .is_some_and(|cur| cur.strict_equals(rec.into()))
    {
        return fail_exec(s, g, what, "NotFoundError", "no such tool.", st);
    }
    if !tst.strict_equals(st.into()) {
        let tuple_origin = url::Url::parse(&origin_str)
            .ok()
            .is_some_and(|u| u.origin().ascii_serialization() != "null");
        let same_orig = same_origin_docs(s, g, st_doc, tst_doc);
        let ok = (same_orig || (tuple_origin && origin_of(s, g, tst_doc) == origin_str))
            && visible(s, g, rec, st, OriginFilter::All);
        if !ok {
            return fail_exec(s, g, what, "OperationError", "no such tool.", st);
        }
    }
    let ac_ctor = ctors_arr(s, g)
        .and_then(|c| idx_fn(s, c, CTOR_ABORT_CTRL))
        .or_else(|| prop_fn(s, g, "AbortController"))?;
    let ctrl = ac_ctor.new_instance(s, &[])?;
    let ctrl_sig = get_prop(s, ctrl, "signal")?;
    let seq = idx_f64(s, realm, REALM_CDP_SEQ).unwrap_or(0.0) as u64 + 1;
    realm.set_index(s, REALM_CDP_SEQ, v8::Number::new(s, seq as f64).into());
    let inv_id_s = v8_str(s, &format!("inv-{seq}"));
    let fid_val: Val = match frame_id_of(s, g, tst_doc) {
        Some(f) => v8_str(s, &f).into(),
        None => v8::null(s).into(),
    };
    let resolver = v8::PromiseResolver::new(s)?;
    let prom = resolver.get_promise(s);
    let null_v: Val = v8::null(s).into();
    let inv_mode = if !is_tool_execute {
        0
    } else if structured {
        2
    } else {
        1
    };
    let inv_elems: [Val; 12] = [
        v8::Boolean::new(s, false).into(),
        st.into(),
        tst.into(),
        rec.into(),
        inv_id_s.into(),
        fid_val,
        signal.map_or(null_v, Into::into),
        null_v,
        ctrl.into(),
        resolver.into(),
        name_v,
        v8::Integer::new(s, inv_mode).into(),
    ];
    let inv = v8::Array::new_with_elements(s, &inv_elems);
    if let Some(sig) = signal
        && let Some(on_ab) = mk_cb(s, cb_inv_on_abort, 0, Some(inv.into()))
    {
        inv.set_index(s, INV_ON_ABORT, on_ab.into());
        add_ev_once(s, sig, "abort", on_ab);
    }
    if let Some(out_s) = idx_set(s, st, ST_OUTGOING) {
        let _ = out_s.add(s, inv.into());
    }
    if let Some(inc_s) = idx_set(s, tst, ST_INCOMING) {
        let _ = inc_s.add(s, inv.into());
    }
    let _ = cdp_inv.set(s, inv_id_s.into(), inv.into());
    realm.set_index(s, REALM_CDP_LAST, inv_id_s.into());
    let invoked_params = v8::Object::new(s);
    set_prop(s, invoked_params, "invocationId", inv_id_s.into());
    set_prop(s, invoked_params, "toolName", name_v);
    set_prop(s, invoked_params, "frameId", fid_val);
    set_prop(s, invoked_params, "input", args_obj.into());
    emit_cdp_event(s, g, "WebMCP.toolInvoked", invoked_params);

    let (ret_opt, caught_exc) = {
        v8::tc_scope!(let tc, s);
        let r = if idx_bool(tc, rec, REC_IS_DECL) {
            forms_d2::execute_declarative(tc, g, tst, rec, args_obj, as_obj(ctrl_sig))
        } else if let Some(exec_fn) = idx_fn(tc, rec, REC_EXECUTE) {
            let exec_opts = v8::Object::new(tc);
            set_prop(tc, exec_opts, "signal", ctrl_sig);
            let u: Val = v8::undefined(tc).into();
            exec_fn.call(tc, u, &[args_obj.into(), exec_opts.into()])
        } else {
            None
        };
        if tc.has_caught() {
            let ex = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            (None, ex)
        } else {
            (r, None)
        }
    };
    if let Some(err) = caught_exc {
        if !active(s, tst_doc) {
            inv_fail_detached(s, g, inv, st);
        } else {
            let out =
                error_d2::map_tool_error(s, g, st, tst, rec, err, "the tool threw an exception.");
            inv_fail_error(s, g, inv, out, "the tool threw an exception");
        }
        return Some(prom.into());
    }
    if !active(s, tst_doc) {
        inv_fail_detached(s, g, inv, st);
        return Some(prom.into());
    }
    fire_event(
        s,
        g,
        tst,
        "ToolActivatedEvent",
        "toolactivated",
        Some(name_v),
    );
    let ret_val = ret_opt.unwrap_or_else(|| v8::undefined(s).into());
    if let Some(wrap_p) = promise_resolve_val(s, ret_val)
        && let (Some(ok), Some(err)) = (
            mk_cb(s, cb_inv_fulfilled, 1, Some(inv.into())),
            mk_cb(s, cb_inv_rejected, 1, Some(inv.into())),
        )
    {
        let _ = wrap_p.then2(s, ok, err);
    }
    Some(prom.into())
}

fn execute_tool_inner<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    tool_val: Val<'_>,
    input_val: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    let st = need_mc_state(s, this)?;
    if !check_policy(s, g, st, WHAT_EXECUTE) {
        return None;
    }
    let Some(entry) = tool_data_of(s, tool_val) else {
        return fail_type(
            s,
            &format!("{WHAT_EXECUTE}: parameter 1 is not of type 'Tool'."),
        );
    };
    execute_tool_core(s, g, st, entry, input_val, opts_val, false)
}

pub(super) fn execute_tool_promise<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    this: Val<'_>,
    tool_val: Val<'_>,
    input_val: Val<'_>,
    opts_val: Val<'_>,
) -> Option<Val<'s>> {
    v8::tc_scope!(let tc, s);
    if let Some(prom) = execute_tool_inner(tc, g, this, tool_val, input_val, opts_val)
        && !tc.has_caught()
    {
        return Some(prom);
    }
    let exc = tc.exception()?;
    diting_runtime::tc_reset_safe!(tc);
    rejected_promise(tc, exc)
}

webidl_cb!(pub(super) fn cb_mc_execute_tool(scope, global, args, mut rv) {
    let (this, a0, a1, a2) = (args.this().into(), args.get(0), args.get(1), args.get(2));
    promise_cb!(scope, rv, tc => execute_tool_inner(tc, global, this, a0, a1, a2));
});

webidl_cb!(pub(super) fn cb_inv_on_abort(scope, global, args) -> Option<()> {
    let inv = as_arr(args.data())?;
    let reason = idx_obj(scope, inv, INV_SIGNAL)
        .and_then(|s| get_prop(scope, s, "reason"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    inv_cancel_now(scope, global, inv, reason);
});

webidl_cb!(pub(super) fn cb_inv_cancel_later(scope, global, args) -> Option<()> {
    let inv = as_arr(args.data())?;
    if let Some(ctrl) = idx_obj(scope, inv, INV_CTRL) {
        let _ = call_method(scope, ctrl, "abort", &[]);
    }
    if let Some(tst) = idx_arr(scope, inv, INV_TST)
        && idx_obj(scope, tst, ST_DOC).is_some_and(|d| active(scope, d)) {
            let tn = inv.get_index(scope, INV_NAME);
            fire_event(scope, global, tst, "ToolCancelEvent", "toolcancel", tn);
        }
});

webidl_cb!(pub(super) fn cb_inv_fulfilled(scope, global, args) -> Option<()> {
    let inv = as_arr(args.data())?;
    if idx_bool(scope, inv, INV_SETTLED) {
        return None;
    }
    let st = idx_arr(scope, inv, INV_ST)?;
    let tst = idx_arr(scope, inv, INV_TST)?;
    let tst_doc = idx_obj(scope, tst, ST_DOC);
    if tst_doc.is_some_and(|d| !active(scope, d)) {
        inv_fail_detached(scope, global, inv, st);
        return None;
    }
    let raw = args.get(0);
    let mode = idx_i32(scope, inv, INV_MODE).unwrap_or(0);
    if raw.strict_equals(nav_sentinel(scope, global)) {
        let n: Val = v8::null(scope).into();
        inv_done(scope, global, inv, true, n, "Completed", Some(("output", n)));
        return None;
    }
    let res: Result<(Val, Val), CrossRealmCloneFail> = {
        v8::tc_scope!(let tc, scope);
        let out = match mode {
            1 => {
                if raw.is_undefined() {
                    let n: Val = v8::null(tc).into();
                    Ok((n, istr(tc, b"null").into()))
                } else {
                    serialize_result_json(tc, raw)
                        .and_then(|jst| {
                            manager_d2::parse_json_in_realm(tc, global, st, jst)
                                .map(|v| (v, jst.into()))
                        })
                        .ok_or(CrossRealmCloneFail::Serialize)
                }
            }
            2 => manager_d2::structured_clone_in_realm_checked(tc, global, tst, st, raw)
                .map(|v| (v, v8::null(tc).into())),
            _ => to_execute_tool_string(tc, global, raw)
                .map(|v| (v, v))
                .ok_or(CrossRealmCloneFail::Serialize),
        };
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            Err(CrossRealmCloneFail::Serialize)
        } else {
            out
        }
    };
    if tst_doc.is_some_and(|d| !active(scope, d)) {
        inv_fail_detached(scope, global, inv, st);
        return None;
    }
    match res {
        Ok((val, cdp_out)) => {
            inv_done(scope, global, inv, true, val, "Completed", Some(("output", cdp_out)));
        }
        Err(CrossRealmCloneFail::Deserialize) => {
            let msg = format!("{WHAT_TOOL_EXECUTE}: the tool result could not be deserialized.");
            let exc = dex(scope, global, &msg, "DataCloneError", Some(st));
            inv_fail_error(scope, global, inv, exc, "the tool result could not be deserialized");
        }
        Err(CrossRealmCloneFail::Serialize) => {
            let what = if mode == 0 {
                WHAT_EXECUTE
            } else {
                WHAT_TOOL_EXECUTE
            };
            let msg = format!("{what}: the tool result is not serializable.");
            let exc = dex(scope, global, &msg, "OperationError", Some(st));
            inv_fail_error(scope, global, inv, exc, "the tool result is not serializable");
        }
    }
});

webidl_cb!(pub(super) fn cb_inv_rejected(scope, global, args) -> Option<()> {
    let inv = as_arr(args.data())?;
    if idx_bool(scope, inv, INV_SETTLED) {
        return None;
    }
    let (Some(st), Some(tst), Some(rec)) = (
        idx_arr(scope, inv, INV_ST),
        idx_arr(scope, inv, INV_TST),
        idx_arr(scope, inv, INV_REC),
    ) else {
        return None;
    };
    if !idx_obj(scope, tst, ST_DOC).is_some_and(|d| active(scope, d)) {
        inv_fail_detached(scope, global, inv, st);
        return None;
    }
    let out = error_d2::map_tool_error(scope, global, st, tst, rec, args.get(0), "the tool rejected.");
    inv_fail_error(scope, global, inv, out, "the tool rejected");
});

// ============================================================================
// Iframe unload cleanup
// ============================================================================

pub(super) fn on_unload_doc(s: &mut Scope<'_, '_>, g: Obj<'_>, doc: Obj<'_>, is_detach: bool) {
    let Some(st) = state_of_doc(s, doc) else {
        return;
    };
    flag_set(s, st, ST_FLAGS, FLAG_UNLOADED, true);
    if is_detach {
        flag_set(s, st, ST_FLAGS, FLAG_DETACHED, true);
    }
    if let Some(live) = get_realm(s, g).and_then(|r| idx_set(s, r, REALM_LIVE)) {
        let _ = live.delete(s, st.into());
    }
    if let Some(tools) = idx_map(s, st, ST_TOOLS) {
        tools.clear();
    }
    st.set_index(s, ST_WAIT_COUNT, v8::Integer::new(s, 0).into());
    for (slot, is_outgoing) in [(ST_OUTGOING, true), (ST_INCOMING, false)] {
        let Some(set) = idx_set(s, st, slot) else {
            continue;
        };
        let arr = set.as_array(s);
        for i in 0..arr.length() {
            let Some(inv) = idx_arr(s, arr, i) else {
                continue;
            };
            v8::tc_scope!(let tc, s);
            if is_outgoing {
                let msg = "The caller document was unloaded.";
                let reason = dex(tc, g, msg, "AbortError", Some(st));
                inv_cancel_now(tc, g, inv, reason);
            } else {
                let caller_st = idx_arr(tc, inv, INV_ST);
                let msg = format!("{WHAT_EXECUTE}: the tool document was unloaded.");
                let reason = dex(tc, g, &msg, "AbortError", caller_st);
                inv_done(tc, g, inv, false, reason, "Canceled", None);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    manager_d2::stop_tool_sources_for_observer(s, g, st);
    manager_d2::notify_tool_sources_for_state(s, g, st);
}
