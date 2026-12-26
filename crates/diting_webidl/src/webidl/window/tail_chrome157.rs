//! Native Rust implementation of `tail_members.js` Part 3:
//! Chrome 157 faces — WebTransport datagrams, `MediaStreamTrackProcessor`,
//! `TrustedTypePolicy.createParserOptions`, and `AnimationTrigger` /
//! `TimelineTrigger` / `TimelineTriggerRangeList`.

use super::tail_dom_canvas::{
    as_obj, check_brand, check_obj, def_m_i32, def_ro_i32, def_rw_if_missing, define_accessor,
    ensure_to_string_tag, get_fn, new_global, obj_create_proto, proto_of, require_args,
    seat_proto_str, to_number_or_fail,
};
use super::tail_transports::{def_brand_ro_const, def_priv_ro};
use crate::webidl::core::convert::{
    illegal_invocation, new_dom_exception, throw_dom_exception,
    throw_type_error_in_caller_realm as fail,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    priv_get, priv_get_obj, priv_key, priv_set, rejected_promise, set_prop_bool, set_prop_str,
    webidl_cb,
};
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

const PRIV_WT_DG: &[u8] = b"diting#wt_dg";
const PRIV_WT_STATE: &[u8] = b"diting#wt_state";
const PRIV_WT_ERR_CODE: &[u8] = b"diting#wt_err_code";
const PRIV_WT_ERR_SOURCE: &[u8] = b"diting#wt_err_source";
const PRIV_MSTP_STR: &str = "diting#mstp";
const PRIV_TT_POLICY: &[u8] = b"diting#tt_policy";
const PRIV_AT_ANIMS: &[u8] = b"diting#at_anims";
const PRIV_TTRL_LIST: &[u8] = b"diting#ttrl_list";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_wt_dg_get, cb_wt_dg_set, cb_wt_err_ctor, cb_wt_err_get, cb_wt_ctor, cb_wt_state_get,
    cb_wt_close, cb_mstp_ctor, cb_tt_create_policy, cb_tt_policy_op,
    cb_at_method, cb_ttrl_method,
);

pub(crate) fn make_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let b = v8::Function::builder_raw(cb)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Allow);
    let f = match data {
        Some(d) => b.data(d),
        None => b,
    }
    .build(scope)?;
    let (nk, nv) = (v8_str(scope, "name"), v8_str(scope, name));
    let _ = f.define_own_property(
        scope,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    Some(f)
}

// ---------------------------------------------------------------------------
// 1. WebTransportDatagramDuplexStream & WebTransport.datagrams
// ---------------------------------------------------------------------------

fn wt_dg_open<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(o) = priv_get_obj(scope, this, PRIV_WT_DG) {
        return Some(o);
    }
    let rec = v8::Object::new(scope);
    let rs = new_global(scope, global, "ReadableStream", &[])?;
    let ws = new_global(scope, global, "WritableStream", &[])?;
    let one = v8::Integer::new(scope, 1);
    set_prop(scope, rec, "readable", rs.into());
    set_prop(scope, rec, "writable", ws.into());
    set_prop(scope, rec, "inBuf", one.into());
    set_prop(scope, rec, "outBuf", one.into());
    priv_set(scope, this, PRIV_WT_DG, rec.into());
    Some(rec)
}

const WT_DG_KEYS: [&str; 4] = ["readable", "writable", "inBuf", "outBuf"];

// Data = kind: 0..=3 WebTransportDatagramDuplexStream getters, 4 WebTransport.datagrams
webidl_cb!(fn cb_wt_dg_get(scope, global, args, mut rv) {
    let this = args.this();
    let kind = args.data().int32_value(scope).unwrap_or(-1) as usize;
    if kind == 4 {
        if !check_obj(scope, this.into()) {
            return;
        }
        if let Some(v) = get_prop(scope, this, "_datagrams").filter(|v| v.boolean_value(scope)) {
            rv.set(v);
            return;
        }
        if let Some(d) = proto_of(scope, global, "WebTransportDatagramDuplexStream")
            .and_then(|p| obj_create_proto(scope, p))
        {
            let _ = wt_dg_open(scope, global, d);
            set_prop(scope, this, "_datagrams", d.into());
            rv.set(d.into());
        }
        return;
    }
    if !check_brand(
        scope,
        global,
        this.into(),
        "WebTransportDatagramDuplexStream",
    ) {
        return;
    }
    if let Some(v) = WT_DG_KEYS.get(kind).and_then(|&key| {
        wt_dg_open(scope, global, this).and_then(|rec| get_prop(scope, rec, key))
    }) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_wt_dg_set(scope, args) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_brand(
        scope,
        global,
        this.into(),
        "WebTransportDatagramDuplexStream",
    ) {
        return None;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let (prop_name, key) = if kind == 3 {
        ("outgoingMaxBufferedDatagrams", "outBuf")
    } else {
        ("incomingMaxBufferedDatagrams", "inBuf")
    };
    let prefix =
        format!("Failed to set the '{prop_name}' property on 'WebTransportDatagramDuplexStream'");
    let n_val = to_number_or_fail(scope, args.get(0), &prefix)?;
    let count: u32 = if !n_val.is_finite() || n_val == 0.0 {
        1
    } else {
        let mut r = n_val.trunc() % 4_294_967_296.0_f64;
        if r < 0.0 {
            r += 4_294_967_296.0_f64;
        }
        (r as u32).max(1)
    };
    if let Some(rec) = wt_dg_open(scope, global, this) {
        let nv = v8::Integer::new_from_unsigned(scope, count);
        set_prop(scope, rec, key, nv.into());
    }
});

// ---------------------------------------------------------------------------
// 1b. WebTransportError & WebTransport (CSP connect-src + fail-fast)
// ---------------------------------------------------------------------------

pub(crate) fn make_wt_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    message: &str,
    source: &str,
    stream_error_code: Option<u32>,
) -> Local<'s, v8::Value> {
    let base = new_dom_exception(scope, message, "WebTransportError");
    let Some(obj) = as_obj(base) else {
        return base;
    };
    if let Some(proto) = proto_of(scope, global, "WebTransportError") {
        let _ = obj.set_prototype(scope, proto.into());
    }
    let code_v: Local<v8::Value> = match stream_error_code {
        Some(c) => v8::Integer::new_from_unsigned(scope, c).into(),
        None => v8::null(scope).into(),
    };
    let src_v: Local<v8::Value> = v8_str(scope, source).into();
    priv_set(scope, obj, PRIV_WT_ERR_CODE, code_v);
    priv_set(scope, obj, PRIV_WT_ERR_SOURCE, src_v);
    obj.into()
}

webidl_cb!(fn cb_wt_err_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        fail(
            scope,
            "Failed to construct 'WebTransportError': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let msg = if args.length() >= 1 && !args.get(0).is_undefined() {
        args.get(0).to_string(scope)?.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let mut source = "stream".to_string();
    let mut code: Option<u32> = None;
    if args.length() >= 2 && !args.get(1).is_null_or_undefined() {
        let Some(opts) = as_obj(args.get(1)) else {
            fail(
                scope,
                "Failed to construct 'WebTransportError': The provided value is not of type 'WebTransportErrorOptions'.",
            );
            return None;
        };
        if let Some(sv) = get_prop(scope, opts, "source").filter(|v| !v.is_undefined()) {
            let s = sv.to_string(scope)?.to_rust_string_lossy(scope);
            if s != "stream" && s != "session" {
                fail(
                    scope,
                    &format!(
                        "Failed to construct 'WebTransportError': Failed to read the 'source' property from 'WebTransportErrorOptions': The provided value '{s}' is not a valid enum value of type WebTransportErrorSource."
                    ),
                );
                return None;
            }
            source = s;
        }
        if let Some(cv) =
            get_prop(scope, opts, "streamErrorCode").filter(|v| !v.is_null_or_undefined())
        {
            let n = to_number_or_fail(
                scope,
                cv,
                "Failed to construct 'WebTransportError': Failed to read the 'streamErrorCode' property from 'WebTransportErrorOptions'",
            )?;
            if !n.is_finite() || n < 0.0 || n > f64::from(u32::MAX) {
                fail(
                    scope,
                    "Failed to construct 'WebTransportError': Failed to read the 'streamErrorCode' property from 'WebTransportErrorOptions': Value is outside the 'unsigned long' value range.",
                );
                return None;
            }
            code = Some(n.trunc() as u32);
        }
    }
    let inst = make_wt_error(scope, global, &msg, &source, code);
    rv.set(inst);
});

webidl_cb!(fn cb_wt_err_get(scope, args, mut rv) {
    let key = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        PRIV_WT_ERR_CODE
    } else {
        PRIV_WT_ERR_SOURCE
    };
    let Some(val) = priv_get(scope, args.this(), key) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(val);
});

fn wt_options_has_cert_hashes(
    scope: &mut v8::PinScope<'_, '_>,
    opts_val: Local<'_, v8::Value>,
) -> Option<bool> {
    if opts_val.is_null_or_undefined() {
        return Some(false);
    }
    let Some(opts_obj) = as_obj(opts_val) else {
        fail(
            scope,
            "Failed to construct 'WebTransport': The provided value is not of type 'WebTransportOptions'.",
        );
        return None;
    };
    let Some(sch) = get_prop(scope, opts_obj, "serverCertificateHashes") else {
        return Some(false);
    };
    if sch.is_undefined() {
        return Some(false);
    }
    let Some(arr) = as_obj(sch) else {
        fail(
            scope,
            "Failed to construct 'WebTransport': Failed to read the 'serverCertificateHashes' property from 'WebTransportOptions': The provided value cannot be converted to a sequence.",
        );
        return None;
    };
    if get_prop(scope, arr, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        > 0
    {
        return Some(true);
    }
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        && let Some(iter) = it_fn.call(scope, arr.into(), &[]).and_then(as_obj)
        && let Some(step) = call_method(scope, iter, "next", &[]).and_then(as_obj)
        && !get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope))
    {
        return Some(true);
    }
    Some(false)
}

webidl_cb!(fn cb_wt_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        fail(
            scope,
            "Failed to construct 'WebTransport': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        fail(
            scope,
            "Failed to construct 'WebTransport': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let raw_url = args.get(0).to_string(scope)?.to_rust_string_lossy(scope);
    let parsed_url = match url::Url::parse(&raw_url) {
        Ok(u) if u.scheme() == "https" && u.fragment().is_none() => u,
        _ => {
            throw_dom_exception(
                scope,
                &format!("Failed to construct 'WebTransport': The URL '{raw_url}' is invalid."),
                "SyntaxError",
            );
            return None;
        }
    };
    let has_cert_hashes = if args.length() >= 2 {
        wt_options_has_cert_hashes(scope, args.get(1))?
    } else {
        false
    };
    let href = parsed_url.to_string();

    let wt_proto = as_obj(args.new_target())
        .and_then(|nt| get_prop(scope, nt, "prototype"))
        .and_then(as_obj)
        .or_else(|| proto_of(scope, global, "WebTransport"))?;
    let inst = obj_create_proto(scope, wt_proto)?;

    let csp_kind = if has_cert_hashes {
        "connect-webtransport-hashes"
    } else {
        "connect"
    };
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let caller_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        .filter(|w| !w.strict_equals(global.into()));
    let csp_allowed = if let Some(cw) = caller_win
        && let Some(cdoc) = get_prop(scope, cw, "document")
            .or_else(|| get_prop(scope, cw, "_iframeDoc"))
            .and_then(as_obj)
    {
        crate::webidl::security::csp_report::check_iframe_subresource_csp(
            scope, global, cdoc, None, csp_kind, &href,
        )
    } else if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) {
        let kv = v8_str(scope, csp_kind);
        let uv = v8_str(scope, &href);
        let nv = v8_str(scope, "");
        let ok = call_method(
            scope,
            ops,
            "op_csp_allows_url",
            &[kv.into(), uv.into(), nv.into()],
        )
        .is_none_or(|v| v.boolean_value(scope));
        crate::webidl::security::csp_report::flush_csp_violations(scope, global);
        ok
    } else {
        true
    };

    let fail_msg = if !csp_allowed {
        format!(
            "Refused to connect to '{href}' because it violates the document's Content Security Policy."
        )
    } else {
        format!("WebTransport connection to '{href}' failed.")
    };
    let st = v8::Object::new(scope);
    set_prop_str(scope, st, "url", &href);
    set_prop_str(scope, st, "failMsg", &fail_msg);
    set_prop_bool(scope, st, "closed", false);
    priv_set(scope, inst, PRIV_WT_STATE, st.into());
    rv.set(inst.into());
});

// Data = 0: ready, 1: closed
webidl_cb!(fn cb_wt_state_get(scope, global, args, mut rv) -> Option<()> {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_WT_STATE) else {
        illegal_invocation(scope);
        return None;
    };
    let key = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "ready"
    } else {
        "closed"
    };
    if let Some(existing) = get_prop(scope, st, key).filter(|v| v.is_object() && !v.is_null()) {
        rv.set(existing);
        return None;
    }
    let msg = get_prop(scope, st, "failMsg")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "WebTransport connection failed.".to_string());
    let err = make_wt_error(scope, global, &msg, "session", None);
    if let Some(p) = rejected_promise(scope, err) {
        set_prop(scope, st, key, p);
        rv.set(p);
    }
});

webidl_cb!(fn cb_wt_close(scope, args) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_WT_STATE) else {
        illegal_invocation(scope);
        return;
    };
    set_prop_bool(scope, st, "closed", true);
});

// ---------------------------------------------------------------------------
// 2. MediaStreamTrackProcessor
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_mstp_ctor(scope, global, args, mut rv) {
    if args.length() < 1 {
        fail(
            scope,
            "Failed to construct 'MediaStreamTrackProcessor': 1 argument required, but only 0 present.",
        );
        return;
    }
    let missing_msg = "Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'track' property from 'MediaStreamTrackProcessorInit': Required member is undefined.";
    let Some(init_obj) = as_obj(args.get(0)) else {
        fail(scope, missing_msg);
        return;
    };
    let tk = v8_str(scope, "track");
    if init_obj.has(scope, tk.into()) != Some(true) {
        fail(scope, missing_msg);
        return;
    }
    let Some(track_val) = init_obj.get(scope, tk.into()) else {
        return;
    };
    if track_val.is_undefined() {
        fail(scope, missing_msg);
        return;
    }
    if !is_instance_of_global(scope, global, track_val, "MediaStreamTrack") {
        fail(
            scope,
            "Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'track' property from 'MediaStreamTrackProcessorInit': Failed to convert value to 'MediaStreamTrack'.",
        );
        return;
    }
    let (Some(o), Some(rs)) = (
        proto_of(scope, global, "MediaStreamTrackProcessor")
            .and_then(|p| obj_create_proto(scope, p)),
        new_global(scope, global, "ReadableStream", &[]),
    ) else {
        return;
    };
    let rec = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, rec, "readable", rs.into());
    set_prop(scope, rec, "total", z.into());
    set_prop(scope, rec, "discarded", z.into());
    priv_set(scope, o, PRIV_MSTP_STR.as_bytes(), rec.into());
    rv.set(o.into());
});

// ---------------------------------------------------------------------------
// 3. TrustedTypePolicy.createParserOptions
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_tt_create_policy(scope, global, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "TrustedTypePolicyFactory",
        "createPolicy",
    ) {
        return None;
    }
    let this = args.this();
    if !check_brand(scope, global, this.into(), "TrustedTypePolicyFactory") {
        return None;
    }
    let options = args.get(1);
    if !options.is_undefined() && !options.is_null() && !options.is_object() {
        fail(
            scope,
            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The provided value is not of type 'TrustedTypePolicyOptions'.",
        );
        return None;
    }
    let opts = as_obj(options);
    let name_s = args.get(0).to_string(scope)?;
    let name_rust = name_s.to_rust_string_lossy(scope);

    // Per W3C Trusted Types §4.1.1: duplicate "default" policy is ALWAYS forbidden.
    let def_priv = priv_key(scope, "diting.tt.defaultPolicy");
    if name_rust == "default"
        && this
            .get_private(scope, def_priv)
            .is_some_and(|v| v.is_object())
    {
        fail(
            scope,
            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy with name \"default\" already exists.",
        );
        return None;
    }

    let names_priv = priv_key(scope, "diting.tt.createdNames");
    let names_set = this
        .get_private(scope, names_priv)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Set::new(scope);
            let _ = this.set_private(scope, names_priv, s.into());
            s
        });
    let is_dup = names_set.has(scope, name_s.into()).unwrap_or(false);

    if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global)
        && let Some(chk_fn) = get_fn(scope, ops, "op_csp_tt_policy_check") {
            let framed = crate::webidl::security::csp_report::format_callsite_sample(scope, &name_rust);
            let fv = v8_str(scope, &framed);
            let dv = v8::Boolean::new(scope, is_dup);
            let allowed = chk_fn
                .call(scope, ops.into(), &[fv.into(), dv.into()])
                .is_none_or(|v| v.boolean_value(scope));
            crate::webidl::security::csp_report::flush_csp_violations(scope, global);
            if !allowed {
                fail(
                    scope,
                    &format!(
                        "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
                    ),
                );
                return None;
            }
        }

    let o = proto_of(scope, global, "TrustedTypePolicy").and_then(|pp| obj_create_proto(scope, pp))?;
    let rec = v8::Object::new(scope);
    set_prop(scope, rec, "name", name_s.into());
    for (rec_k, opt_k) in [
        ("parse", "createParserOptions"),
        ("html", "createHTML"),
        ("script", "createScript"),
        ("url", "createScriptURL"),
    ] {
        let mut val: Local<v8::Value> = v8::null(scope).into();
        if let Some(op) = opts {
            let raw_v = get_prop(scope, op, opt_k)?;
            if !raw_v.is_undefined() && !raw_v.is_null() {
                if !raw_v.is_function() {
                    fail(
                        scope,
                        &format!(
                            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Failed to read the '{opt_k}' property from 'TrustedTypePolicyOptions': The provided value is not of type 'Function'."
                        ),
                    );
                    return None;
                }
                val = raw_v;
            }
        }
        set_prop(scope, rec, rec_k, val);
    }
    let _ = names_set.add(scope, name_s.into());
    priv_set(scope, o, PRIV_TT_POLICY, rec.into());
    let sym_k = v8_str(scope, "diting.tt.policy");
    let sym = v8::Symbol::for_key(scope, sym_k);
    let _ = o.define_own_property(
        scope,
        sym.into(),
        rec.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    if name_rust == "default" {
        let _ = this.set_private(scope, def_priv, o.into());
    }
    rv.set(o.into());
});

// Data = op: 0=TrustedTypePolicy.name, 1=TrustedTypePolicy.createParserOptions
webidl_cb!(fn cb_tt_policy_op(scope, global, args, mut rv) {
    let this = args.this();
    if !check_brand(scope, global, this.into(), "TrustedTypePolicy") {
        return;
    }
    let op = args.data().int32_value(scope).unwrap_or(0);
    let rec = priv_get_obj(scope, this, PRIV_TT_POLICY);
    if op == 0 {
        let name = rec
            .and_then(|r| get_prop(scope, r, "name"))
            .unwrap_or_else(|| v8::String::empty(scope).into());
        rv.set(name);
        return;
    }
    let options = args.get(0);
    if args.length() > 0 && !options.is_undefined() && !options.is_null() && !options.is_object() {
        fail(
            scope,
            "Failed to execute 'createParserOptions' on 'TrustedTypePolicy': The provided value is not of type 'SetHTMLUnsafeOptions'.",
        );
        return;
    }
    let Some(pf) = rec.and_then(|r| get_fn(scope, r, "parse")) else {
        let who = rec
            .and_then(|r| get_prop(scope, r, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        fail(
            scope,
            &format!(
                "Failed to execute 'createParserOptions' on 'TrustedTypePolicy': Policy {who}'s TrustedTypePolicyOptions did not specify a 'createParserOptions' member."
            ),
        );
        return;
    };
    let arg_obj = v8::Object::new(scope);
    if let Some(o) = as_obj(options) {
        if let Some(rs) = get_prop(scope, o, "runScripts").filter(|v| !v.is_undefined()) {
            let rs_b = rs.boolean_value(scope);
            set_prop_bool(scope, arg_obj, "runScripts", rs_b);
        } else {
            set_prop_bool(scope, arg_obj, "runScripts", false);
        }
        if let Some(san) = get_prop(scope, o, "sanitizer").filter(|v| !v.is_undefined()) {
            set_prop(scope, arg_obj, "sanitizer", san);
        }
    } else {
        set_prop_bool(scope, arg_obj, "runScripts", false);
    }
    let undef = v8::undefined(scope);
    let Some(out) = pf.call(scope, undef.into(), &[arg_obj.into()]) else {
        return;
    };
    if let Some(res) = proto_of(scope, global, "TrustedHTMLParserOptions")
        .and_then(|op| obj_create_proto(scope, op))
    {
        priv_set(scope, res, b"diting#ttParserOpts", out);
        rv.set(res.into());
    }
});

pub(crate) fn resolve_stream_parser_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opt: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(o) = as_obj(opt)
        && let Some(inner) =
            crate::webidl::core::v8_util::priv_get(scope, o, b"diting#ttParserOpts")
    {
        return Some(inner);
    }
    if let Some(dp) = get_prop(scope, global, "trustedTypes")
        .and_then(as_obj)
        .and_then(|tt| get_prop(scope, tt, "defaultPolicy"))
        .and_then(as_obj)
        && priv_get_obj(scope, dp, PRIV_TT_POLICY)
            .and_then(|r| get_fn(scope, r, "parse"))
            .is_some()
    {
        let res = crate::webidl::core::value_families::call_method(
            scope,
            dp,
            "createParserOptions",
            &[opt],
        )?;
        if let Some(ro) = as_obj(res)
            && let Some(inner) =
                crate::webidl::core::v8_util::priv_get(scope, ro, b"diting#ttParserOpts")
        {
            return Some(inner);
        }
    }
    Some(opt)
}

// ---------------------------------------------------------------------------
// 4. AnimationTrigger / TimelineTrigger / TimelineTriggerRangeList
// ---------------------------------------------------------------------------

fn at_anims<'s>(scope: &mut v8::PinScope<'s, '_>, this: Local<v8::Object>) -> Local<'s, v8::Array> {
    if let Some(a) =
        priv_get(scope, this, PRIV_AT_ANIMS).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return a;
    }
    let arr = v8::Array::new(scope, 0);
    priv_set(scope, this, PRIV_AT_ANIMS, arr.into());
    arr
}

// Data = op: 0=addAnimation, 1=removeAnimation, 2=getAnimations
webidl_cb!(fn cb_at_method(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !check_brand(scope, global, this.into(), "AnimationTrigger") {
        return None;
    }
    let op = args.data().int32_value(scope).unwrap_or(-1);
    if op == 0 || op == 1 {
        let (method, need) = if op == 0 {
            ("addAnimation", 2)
        } else {
            ("removeAnimation", 1)
        };
        if !require_args(scope, &args, need, method, "AnimationTrigger") {
            return None;
        }
        let anim = args.get(0);
        if !is_instance_of_global(scope, global, anim, "Animation") {
            fail(
                scope,
                &format!("Failed to execute '{method}' on 'AnimationTrigger': parameter 1 is not of type 'Animation'."),
            );
            return None;
        }
        if op == 0 {
            let bs = args.get(1).to_string(scope)?;
            let b = bs.to_rust_string_lossy(scope);
            if !matches!(b.as_str(), "none" | "pause" | "play" | "reset") {
                fail(
                    scope,
                    &format!("Failed to execute 'addAnimation' on 'AnimationTrigger': The provided value '{b}' is not a valid enum value of type AnimationTriggerBehavior."),
                );
                return None;
            }
        }
        let arr = at_anims(scope, this);
        let found = (0..arr.length()).find(|&i| {
            arr.get_index(scope, i)
                .is_some_and(|v| v.strict_equals(anim))
        });
        if op == 0 && found.is_none() {
            let len = arr.length();
            arr.set_index(scope, len, anim);
        } else if let (1, Some(i)) = (op, found) {
            let idx = v8::Integer::new_from_unsigned(scope, i);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, arr.into(), "splice", &[idx.into(), one.into()]);
        }
    } else if op == 2 {
        let arr = at_anims(scope, this);
        let out = v8::Array::new(scope, arr.length() as i32);
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                out.set_index(scope, i, v);
            }
        }
        rv.set(out.into());
    }
});

// Data = op: 0=TTRL.item, 1=TTRL.forEach, 2=TTRL iter, 3=TimelineTrigger.ranges
webidl_cb!(fn cb_ttrl_method(scope, global, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if op == 3 {
        if !check_brand(scope, global, this.into(), "TimelineTrigger") {
            return;
        }
        if let Some(v) = priv_get(scope, this, PRIV_TTRL_LIST) {
            rv.set(v);
            return;
        }
        if let Some(list) = proto_of(scope, global, "TimelineTriggerRangeList")
            .and_then(|lp| obj_create_proto(scope, lp))
        {
            priv_set(scope, this, PRIV_TTRL_LIST, list.into());
            rv.set(list.into());
        }
        return;
    }
    if !check_brand(scope, global, this.into(), "TimelineTriggerRangeList") {
        return;
    }
    match op {
        0 => {
            if require_args(scope, &args, 1, "item", "TimelineTriggerRangeList") {
                rv.set_null();
            }
        }
        1 => {
            let _ = require_args(scope, &args, 1, "forEach", "TimelineTriggerRangeList");
        }
        2 => {
            let arr = v8::Array::new(scope, 0);
            let sym = v8::Symbol::get_iterator(scope);
            rv_opt(&mut rv, arr
                .get(scope, sym.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|f| f.call(scope, arr.into(), &[])));
        }
        _ => {}
    }
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(crate) fn install_tail_chrome157(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let (Some(dgp), Some(wtp)) = (
        proto_of(scope, global, "WebTransportDatagramDuplexStream"),
        proto_of(scope, global, "WebTransport"),
    ) {
        for (i, name, rw) in [
            (0, "readable", false),
            (1, "writable", false),
            (2, "incomingMaxBufferedDatagrams", true),
            (3, "outgoingMaxBufferedDatagrams", true),
        ] {
            if rw {
                let d = v8::Integer::new(scope, i);
                def_rw_if_missing(scope, dgp, name, cb_wt_dg_get, cb_wt_dg_set, Some(d.into()));
            } else {
                def_ro_i32(scope, dgp, name, cb_wt_dg_get, i);
            }
        }
        let d4 = v8::Integer::new(scope, 4);
        if let Some(g) = make_native_fn(scope, cb_wt_dg_get, "get datagrams", 0, Some(d4.into())) {
            let dk: Local<Name> = v8_str(scope, "datagrams").into();
            define_accessor(scope, wtp, dk, Some(g), None);
        }
        for (i, name, gname) in [(0, "ready", "get ready"), (1, "closed", "get closed")] {
            let d = v8::Integer::new(scope, i);
            if let Some(g) = make_native_fn(scope, cb_wt_state_get, gname, 0, Some(d.into())) {
                let k: Local<Name> = v8_str(scope, name).into();
                define_accessor(scope, wtp, k, Some(g), None);
            }
        }
        if let Some(cf) = make_native_fn(scope, cb_wt_close, "close", 0, None) {
            let k = v8_str(scope, "close");
            let _ = wtp.define_own_property(scope, k.into(), cf.into(), PropertyAttribute::NONE);
        }
        if let Some(wt_ctor) = make_ctor(scope, cb_wt_ctor, "WebTransport", 1, None) {
            if let Some(old_ctor) = get_fn(scope, global, "WebTransport")
                && let Some(oc) = get_prop(scope, global, "Object").and_then(as_obj)
            {
                let sk = v8_str(scope, "supportsReliableOnly");
                if let Some(desc) = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[old_ctor.into(), sk.into()],
                )
                .filter(|v| v.is_object() && !v.is_null())
                {
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[wt_ctor.into(), sk.into(), desc],
                    );
                }
            }
            let pk = v8_str(scope, "prototype");
            let _ = wt_ctor.define_own_property(
                scope,
                pk.into(),
                wtp.into(),
                PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::DONT_DELETE,
            );
            let ck = v8_str(scope, "constructor");
            let _ = wtp.define_own_property(
                scope,
                ck.into(),
                wt_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            let gk = v8_str(scope, "WebTransport");
            let _ = global.define_own_property(
                scope,
                gk.into(),
                wt_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    if let Some(wte_p) = proto_of(scope, global, "WebTransportError")
        && let Some(wte_ctor) = make_ctor(scope, cb_wt_err_ctor, "WebTransportError", 0, None)
    {
        if let Some(dom_exc) = get_prop(scope, global, "DOMException").and_then(as_obj) {
            let _ = wte_ctor.set_prototype(scope, dom_exc.into());
            if let Some(dp) = get_prop(scope, dom_exc, "prototype") {
                let _ = wte_p.set_prototype(scope, dp);
            }
        }
        let pk = v8_str(scope, "prototype");
        let _ = wte_ctor.define_own_property(
            scope,
            pk.into(),
            wte_p.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let ck = v8_str(scope, "constructor");
        let _ = wte_p.define_own_property(
            scope,
            ck.into(),
            wte_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
        for (i, name, gname) in [
            (0, "streamErrorCode", "get streamErrorCode"),
            (1, "source", "get source"),
        ] {
            let d = v8::Integer::new(scope, i);
            if let Some(g) = make_native_fn(scope, cb_wt_err_get, gname, 0, Some(d.into())) {
                let k: Local<Name> = v8_str(scope, name).into();
                define_accessor(scope, wte_p, k, Some(g), None);
            }
        }
        seat_proto_str(scope, wte_p, "streamErrorCode source constructor");
        ensure_to_string_tag(scope, wte_p, "WebTransportError");
        let gk = v8_str(scope, "WebTransportError");
        let _ = global.define_own_property(
            scope,
            gk.into(),
            wte_ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }

    if let (Some(p), Some(_)) = (
        proto_of(scope, global, "MediaStreamTrackProcessor"),
        proto_of(scope, global, "MediaStreamTrack"),
    ) && let Some(ctor) = make_ctor(scope, cb_mstp_ctor, "MediaStreamTrackProcessor", 1, None)
    {
        set_prop(scope, ctor.into(), "prototype", p.into());
        let (ck, gk) = (
            v8_str(scope, "constructor"),
            v8_str(scope, "MediaStreamTrackProcessor"),
        );
        let _ = p.define_own_property(scope, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
        let _ =
            global.define_own_property(scope, gk.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
        for (prop, key) in [
            ("readable", "readable"),
            ("totalFrames", "total"),
            ("discardedFrames", "discarded"),
        ] {
            def_priv_ro(
                scope,
                p,
                prop,
                PRIV_MSTP_STR,
                key,
                Some("MediaStreamTrackProcessor"),
            );
        }
    }

    if let (Some(pp), Some(fp), Some(op)) = (
        proto_of(scope, global, "TrustedTypePolicy"),
        proto_of(scope, global, "TrustedTypePolicyFactory"),
        proto_of(scope, global, "TrustedHTMLParserOptions"),
    ) {
        ensure_to_string_tag(scope, op, "TrustedHTMLParserOptions");
        def_m_i32(scope, fp, "createPolicy", 1, cb_tt_create_policy, 0);
        def_ro_i32(scope, pp, "name", cb_tt_policy_op, 0);
        def_m_i32(scope, pp, "createParserOptions", 0, cb_tt_policy_op, 1);
    }

    if let (Some(atp), Some(ttp), Some(lp), Some(_)) = (
        proto_of(scope, global, "AnimationTrigger"),
        proto_of(scope, global, "TimelineTrigger"),
        proto_of(scope, global, "TimelineTriggerRangeList"),
        proto_of(scope, global, "Animation"),
    ) {
        for (op, name, len) in [
            (0, "addAnimation", 2),
            (1, "removeAnimation", 1),
            (2, "getAnimations", 0),
        ] {
            def_m_i32(scope, atp, name, len, cb_at_method, op);
        }
        def_ro_i32(scope, ttp, "ranges", cb_ttrl_method, 3);
        let z = v8::Integer::new(scope, 0);
        def_brand_ro_const(
            scope,
            global,
            "TimelineTriggerRangeList",
            "length",
            z.into(),
        );
        for (name, len, op) in [
            ("item", 1, 0),
            ("forEach", 1, 1),
            ("entries", 0, 2),
            ("keys", 0, 2),
            ("values", 0, 2),
        ] {
            def_m_i32(scope, lp, name, len, cb_ttrl_method, op);
        }
        seat_proto_str(
            scope,
            atp,
            "addAnimation getAnimations removeAnimation constructor",
        );
        seat_proto_str(scope, ttp, "ranges constructor");
        seat_proto_str(
            scope,
            lp,
            "entries keys values forEach length item constructor",
        );
    }
}
