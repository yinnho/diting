//! Pure native V8 implementation of WebMCP `ToolExecutionError : DOMException`,
//! rejection reason capture (`message` extraction + cross-realm structured
//! cloning with Error `.stack` stripping), and origin/site relation helpers.
//!
//! Loaded from `webmcp_api.rs` via `#[path = "webmcp_error.rs"]`.

use v8::{self, Local, Name};

use super::{
    Arr, Obj, REC_IS_DECL, ST_DOC, Scope, Val, WHAT_EXECUTE, dex, is_dom_exception_for_realm,
    manager_d2, origin_of, realm_of, same_origin_docs,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::dispatch::unwrap_platform_proxy;
use crate::webidl::core::v8_util::{
    as_obj, idx_bool, idx_obj, istr, priv_key, prop_fn, prop_obj, prop_str_lossy, set_priv_val,
    webidl_cb,
};
use crate::webidl::core::value_families::{build_sub_iface, seal_iface};
use crate::webidl::fetch::blob_form::get_prop;
use crate::webidl::finalize::finalize_core::ObjHelpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use crate::worker_wire::clone_between_realms;
use crate::worker_wire::stream_transfer::origins_same_site;

pub(crate) const PRIV_TEE_CAUSE: &str = "diting:webmcp_tee_cause";

pub(crate) fn set_tee_cause(s: &mut Scope<'_, '_>, obj: Obj<'_>, cause: Val<'_>) {
    if let Some(raw) = unwrap_platform_proxy(s, obj) {
        set_priv_val(s, raw, PRIV_TEE_CAUSE, cause);
    }
}

/// Reads the internal `[[Cause]]` slot of a `ToolExecutionError`. Returns
/// `Some(val)` (including `Some(undefined)`) for genuine `ToolExecutionError`
/// instances and `None` for any other object.
pub(crate) fn read_tee_cause<'s>(s: &mut Scope<'s, '_>, obj: Obj<'_>) -> Option<Val<'s>> {
    let raw = unwrap_platform_proxy(s, obj)?;
    let pk = priv_key(s, PRIV_TEE_CAUSE);
    if raw.has_private(s, pk) != Some(true) {
        return None;
    }
    raw.get_private(s, pk)
}

/// Constructs a `ToolExecutionError` instance in `realm_global` with the given
/// WTF-16 `msg_s` and internal `cause`. Returns `None` if `ToolExecutionError`
/// or `DOMException` is not exposed on `realm_global`.
pub(crate) fn make_tool_execution_error_v8_str<'s>(
    s: &mut Scope<'s, '_>,
    realm_global: Obj<'_>,
    msg_s: Local<'_, v8::String>,
    cause: Val<'_>,
) -> Option<Obj<'s>> {
    let tee_proto = prop_obj(s, realm_global, "ToolExecutionError")
        .and_then(|c| get_prop(s, c, "prototype"))
        .and_then(as_obj)?;
    let de_ctor = prop_fn(s, realm_global, "DOMException")?;
    let name_v = istr(s, b"ToolExecutionError");
    let msg_l = Local::new(s, msg_s);
    let obj = de_ctor.new_instance(s, &[msg_l.into(), name_v.into()])?;
    let _ = obj.set_prototype(s, tee_proto.into());
    set_tee_cause(s, obj, cause);
    Some(obj)
}

webidl_cb!(pub(super) fn cb_tee_cause_get(scope, args, mut rv) {
    let Some(cause) = read_tee_cause(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(cause);
});

pub(super) fn install_tool_execution_error(
    scope: &mut Scope<'_, '_>,
    global: Obj<'_>,
    h: &ObjHelpers<'_>,
) {
    let _ = build_sub_iface(
        scope,
        global,
        "ToolExecutionError",
        0,
        "DOMException",
        crate::webidl::core::dispatch::cb_illegal_ctor,
        None,
    )
    .map(|(tee_ctor, tee_proto)| {
        let cause_gf = make_native_fn(scope, cb_tee_cause_get, "get cause", 0, None);
        let cause_k: Local<Name> = istr(scope, b"cause").into();
        define_accessor(scope, h, tee_proto, cause_k, cause_gf, None, true, true);
        seal_iface(scope, tee_ctor, tee_proto);
    });
}

/// Returns `(same_origin, same_site)` between two WebMCP document states.
pub(super) fn doc_relation(
    s: &mut Scope<'_, '_>,
    g: Obj<'_>,
    st_a: Arr<'_>,
    st_b: Arr<'_>,
) -> (bool, bool) {
    if st_a.strict_equals(st_b.into()) {
        return (true, true);
    }
    let (Some(da), Some(db)) = (idx_obj(s, st_a, ST_DOC), idx_obj(s, st_b, ST_DOC)) else {
        return (false, false);
    };
    if same_origin_docs(s, g, da, db) {
        return (true, true);
    }
    let oa = origin_of(s, g, da);
    let ob = origin_of(s, g, db);
    (false, origins_same_site(&oa, &ob))
}

/// W3C WebMCP "capture a tool rejection" step 1: read `reason.message` (when
/// `reason` is an Object) BEFORE serializing `reason`, then `ToString` the
/// message source. Any abrupt completion yields the empty string.
fn read_rejection_message<'s>(s: &mut Scope<'s, '_>, reason: Val<'_>) -> Local<'s, v8::String> {
    v8::tc_scope!(let tc, s);
    let mut message_source = Local::new(tc, reason);
    let mut threw = false;
    if let Some(obj) = as_obj(reason) {
        let mk = istr(tc, b"message");
        let got = obj.get(tc, mk.into());
        if tc.has_caught() || tc.is_execution_terminating() {
            if !tc.is_execution_terminating() {
                tc.reset();
            }
            threw = true;
        } else if let Some(val) = got
            && !val.is_undefined()
        {
            message_source = val;
        }
    }
    if threw {
        return v8::String::empty(tc);
    }
    let out = match message_source.to_string(tc) {
        Some(st) if !tc.has_caught() && !tc.is_execution_terminating() => st,
        _ => v8::String::empty(tc),
    };
    if tc.has_caught() && !tc.is_execution_terminating() {
        tc.reset();
    }
    out
}

/// Captures an imperative tool's rejection/throw `reason` in spec order
/// (message extraction -> cross-realm structured clone with Error `.stack`
/// stripping -> `ToolExecutionError` construction in `caller_st`'s realm).
pub(super) fn capture_and_build_tool_execution_error<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    caller_st: Arr<'_>,
    tool_st: Arr<'_>,
    reason: Val<'_>,
) -> Val<'s> {
    // Capture origin/site relation BEFORE touching `reason`, in case a `message`
    // getter detaches the tool's iframe mid-capture.
    let (same_origin, same_site) = doc_relation(s, g, caller_st, tool_st);
    let msg_s = read_rejection_message(s, reason);
    let target_ctx = manager_d2::target_context_for_state(s, g, caller_st);
    let cause: Val<'s> = {
        v8::tc_scope!(let tc, s);
        let reason_l = Local::new(tc, reason);
        let cloned =
            clone_between_realms(tc, g, target_ctx, reason_l, same_origin, same_site, true);
        if tc.has_caught() {
            if !tc.is_execution_terminating() {
                tc.reset();
            }
            v8::undefined(tc).into()
        } else {
            match cloned {
                Ok(v) => v,
                Err(_) => v8::undefined(tc).into(),
            }
        }
    };
    let caller_realm = realm_of(s, g, Some(caller_st));
    if let Some(obj) = make_tool_execution_error_v8_str(s, caller_realm, msg_s, cause)
        .or_else(|| make_tool_execution_error_v8_str(s, g, msg_s, cause))
    {
        return obj.into();
    }
    let msg_rust = msg_s.to_rust_string_lossy(s);
    dex(s, g, &msg_rust, "ToolExecutionError", Some(caller_st))
}

/// Maps a tool execution throw/rejection to the caller-facing exception:
/// imperative tools always reject with `ToolExecutionError`; declarative
/// `<form toolname>` tools preserve platform `DOMException`s or `OperationError`.
pub(super) fn map_tool_error<'s>(
    s: &mut Scope<'s, '_>,
    g: Obj<'_>,
    st: Arr<'_>,
    tst: Arr<'_>,
    rec: Arr<'_>,
    err: Val<'_>,
    fallback: &str,
) -> Val<'s> {
    if !idx_bool(s, rec, REC_IS_DECL) {
        return capture_and_build_tool_execution_error(s, g, st, tst, err);
    }
    if is_dom_exception_for_realm(s, g, Some(st), err)
        && let Some(eo) = as_obj(err)
    {
        let ename = prop_str_lossy(s, eo, "name").unwrap_or_default();
        if matches!(
            ename.as_str(),
            "DataError" | "AbortError" | "InvalidStateError" | "OperationError"
        ) {
            let emsg = prop_str_lossy(s, eo, "message").unwrap_or_default();
            return dex(s, g, &emsg, &ename, Some(st));
        }
    }
    dex(
        s,
        g,
        &format!("{WHAT_EXECUTE}: {fallback}"),
        "OperationError",
        Some(st),
    )
}
