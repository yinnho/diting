//! Native Rust implementation of `tail_members.js` Part 3 (Phase D1b):
//! Chrome 157 faces — WebTransport datagrams, `MediaStreamTrackProcessor`,
//! `TrustedTypePolicy.createParserOptions`, `AnimationTrigger` /
//! `TimelineTrigger*`, `<camera>`/`<microphone>`/`<usermedia>`, XR/AI/Nav
//! unminted-brand faces, and `CanvasPaintEvent`/`ElementGeometryUpdateEvent`/`ElementImage`.

use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{
    alloc_patch_slot, check_obj, def_method_if_missing, def_ro_if_missing, def_rw_if_missing,
    define_accessor, new_wm, obj_create_proto, proto_of, read_patch_slot, require_args,
    seat_proto_order,
};
use super::value_families::is_instance_of_global;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn tail_chrome157_external_refs() -> [RawCb; 16] {
    [
        cb_wt_dg_get,
        cb_wt_dg_set,
        cb_wt_datagrams,
        cb_mstp_ctor,
        cb_mstp_get,
        cb_tt_create_policy,
        cb_tt_policy_name,
        cb_tt_create_parser_options,
        cb_at_add_anim,
        cb_at_remove_anim,
        cb_at_get_anims,
        cb_tt_ranges_get,
        cb_ttrl_len,
        cb_ttrl_item,
        cb_ttrl_for_each,
        cb_ttrl_iter,
    ]
}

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
    let b = match data {
        Some(d) => b.data(d),
        None => b,
    };
    let f = b.build(scope)?;
    let nk = v8::String::new(scope, "name").unwrap();
    let nv = v8::String::new(scope, name).unwrap();
    let _ = f.define_own_property(
        scope,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    Some(f)
}

// ---------------------------------------------------------------------------
// 1. WebTransportDatagramDuplexStream
// ---------------------------------------------------------------------------

fn wt_dg_open<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(v) = wm_get(scope, wm, this.into()) {
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            return Some(o);
        }
    }
    let rec = v8::Object::new(scope);
    let rk = v8::String::new(scope, "ReadableStream").unwrap();
    let wk = v8::String::new(scope, "WritableStream").unwrap();
    let rs = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))?;
    let ws = global
        .get(scope, wk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))?;
    let k0 = v8::String::new(scope, "readable").unwrap();
    let k1 = v8::String::new(scope, "writable").unwrap();
    let k2 = v8::String::new(scope, "inBuf").unwrap();
    let k3 = v8::String::new(scope, "outBuf").unwrap();
    let one = v8::Integer::new(scope, 1);
    rec.set(scope, k0.into(), rs.into());
    rec.set(scope, k1.into(), ws.into());
    rec.set(scope, k2.into(), one.into());
    rec.set(scope, k3.into(), one.into());
    wm_set(scope, wm, this.into(), rec.into());
    Some(rec)
}

const WT_DG_KEYS: [&str; 4] = ["readable", "writable", "inBuf", "outBuf"];

unsafe extern "C" fn cb_wt_dg_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(
        scope,
        global,
        this.into(),
        "WebTransportDatagramDuplexStream",
    ) {
        illegal(scope);
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let key_idx = (packed & 0x7) as usize;
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rec) = wt_dg_open(scope, global, wm, this) else {
        return;
    };
    let Some(&key) = WT_DG_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_wt_dg_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(
        scope,
        global,
        this.into(),
        "WebTransportDatagramDuplexStream",
    ) {
        illegal(scope);
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let is_out = (packed & 0x7) == 3;
    let prop_name = if is_out {
        "outgoingMaxBufferedDatagrams"
    } else {
        "incomingMaxBufferedDatagrams"
    };
    let key = if is_out { "outBuf" } else { "inBuf" };
    let parsed: Result<f64, String> = {
        v8::tc_scope!(let tc, scope);
        match args.get(0).number_value(tc) {
            Some(n) => Ok(n),
            None => {
                let msg = tc
                    .exception()
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                    .and_then(|o| {
                        let mk = v8::String::new(tc, "message").unwrap();
                        o.get(tc, mk.into()).map(|m| m.to_rust_string_lossy(tc))
                    })
                    .unwrap_or_default();
                tc.reset();
                Err(msg)
            }
        }
    };
    let n_val = match parsed {
        Ok(n) => n,
        Err(msg) => {
            fail(
                scope,
                &format!(
                    "Failed to set the '{prop_name}' property on 'WebTransportDatagramDuplexStream': {msg}"
                ),
            );
            return;
        }
    };
    let count: u32 = if !n_val.is_finite() || n_val == 0.0 {
        1
    } else {
        let t = n_val.trunc();
        let m = 4_294_967_296.0_f64;
        let mut r = t % m;
        if r < 0.0 {
            r += m;
        }
        let u = r as u32;
        if u == 0 {
            1
        } else {
            u
        }
    };
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(rec) = wt_dg_open(scope, global, wm, this) {
        let kk = v8::String::new(scope, key).unwrap();
        let nv = v8::Integer::new_from_unsigned(scope, count);
        rec.set(scope, kk.into(), nv.into());
    }
}

unsafe extern "C" fn cb_wt_datagrams(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let dk = v8::String::new(scope, "_datagrams").unwrap();
    if let Some(v) = this.get(scope, dk.into()) {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(p) = proto_of(scope, global, "WebTransportDatagramDuplexStream") else {
        return;
    };
    let Some(d) = obj_create_proto(scope, p) else {
        return;
    };
    let _ = wt_dg_open(scope, global, wm, d);
    this.set(scope, dk.into(), d.into());
    ReturnValue::from_function_callback_info(info).set(d.into());
}

// ---------------------------------------------------------------------------
// 2. MediaStreamTrackProcessor
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_mstp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        fail(
            scope,
            "Failed to construct 'MediaStreamTrackProcessor': 1 argument required, but only 0 present.",
        );
        return;
    }
    let init = args.get(0);
    let missing_msg = "Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'track' property from 'MediaStreamTrackProcessorInit': Required member is undefined.";
    if init.is_null() || !init.is_object() {
        fail(scope, missing_msg);
        return;
    }
    let init_obj = Local::<v8::Object>::try_from(init).unwrap();
    let tk = v8::String::new(scope, "track").unwrap();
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
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, track_val, "MediaStreamTrack") {
        fail(
            scope,
            "Failed to construct 'MediaStreamTrackProcessor': Failed to read the 'track' property from 'MediaStreamTrackProcessorInit': Failed to convert value to 'MediaStreamTrack'.",
        );
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(p) = proto_of(scope, global, "MediaStreamTrackProcessor") else {
        return;
    };
    let Some(o) = obj_create_proto(scope, p) else {
        return;
    };
    let rk = v8::String::new(scope, "ReadableStream").unwrap();
    let Some(rs) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
    else {
        return;
    };
    let rec = v8::Object::new(scope);
    let k0 = v8::String::new(scope, "readable").unwrap();
    let k1 = v8::String::new(scope, "total").unwrap();
    let k2 = v8::String::new(scope, "discarded").unwrap();
    let z = v8::Integer::new(scope, 0);
    rec.set(scope, k0.into(), rs.into());
    rec.set(scope, k1.into(), z.into());
    rec.set(scope, k2.into(), z.into());
    wm_set(scope, wm, o.into(), rec.into());
    ReturnValue::from_function_callback_info(info).set(o.into());
}

const MSTP_KEYS: [&str; 3] = ["readable", "total", "discarded"];

unsafe extern "C" fn cb_mstp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "MediaStreamTrackProcessor") {
        illegal(scope);
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 2;
    let key_idx = (packed & 0x3) as usize;
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(&key) = MSTP_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

// ---------------------------------------------------------------------------
// 3. TrustedTypePolicy.createParserOptions
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_tt_create_policy(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "TrustedTypePolicyFactory",
    ) {
        illegal(scope);
        return;
    }
    if args.length() < 1 {
        fail(
            scope,
            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': 1 argument required, but only 0 present.",
        );
        return;
    }
    let options = args.get(1);
    if !options.is_undefined() && !options.is_null() && !options.is_object() {
        fail(
            scope,
            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': The provided value is not of type 'TrustedTypePolicyOptions'.",
        );
        return;
    }
    let opts = Local::<v8::Object>::try_from(options).ok();
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let name_rust = name_s.to_rust_string_lossy(scope);
    let this = args.this();

    // Per W3C Trusted Types §4.1.1: duplicate "default" policy is ALWAYS forbidden,
    // even when CSP has `'allow-duplicates'` or no `trusted-types` directive.
    let def_name = v8::String::new(scope, "diting.tt.defaultPolicy").unwrap();
    let def_priv = v8::Private::for_api(scope, Some(def_name));
    if name_rust == "default"
        && this
            .get_private(scope, def_priv)
            .is_some_and(|v| v.is_object())
    {
        fail(
            scope,
            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy with name \"default\" already exists.",
        );
        return;
    }

    // Track created policy names per factory instance for accurate duplicate detection.
    let names_key = v8::String::new(scope, "diting.tt.createdNames").unwrap();
    let names_priv = v8::Private::for_api(scope, Some(names_key));
    let names_set = this
        .get_private(scope, names_priv)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Set::new(scope);
            let _ = this.set_private(scope, names_priv, s.into());
            s
        });
    let is_dup = names_set.has(scope, name_s.into()).unwrap_or(false);

    // Check CSP `trusted-types` directive (enforced + report-only) & flush violations.
    let ok_key = v8::String::new(scope, "_OPS").unwrap();
    if let Some(ops) = global
        .get(scope, ok_key.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let chk_k = v8::String::new(scope, "op_csp_tt_policy_check").unwrap();
        if let Some(chk_fn) = ops
            .get(scope, chk_k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let framed = super::csp_report_d2::format_callsite_sample(scope, &name_rust);
            let fv = v8::String::new(scope, &framed).unwrap();
            let dv = v8::Boolean::new(scope, is_dup);
            let allowed = chk_fn
                .call(scope, ops.into(), &[fv.into(), dv.into()])
                .is_none_or(|v| v.boolean_value(scope));
            super::csp_report_d2::flush_csp_violations(scope, global);
            if !allowed {
                fail(
                    scope,
                    &format!(
                        "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
                    ),
                );
                return;
            }
        }
    }

    let Some(pp) = proto_of(scope, global, "TrustedTypePolicy") else {
        return;
    };
    let Some(o) = obj_create_proto(scope, pp) else {
        return;
    };
    let rec = v8::Object::new(scope);
    let nk = v8::String::new(scope, "name").unwrap();
    rec.set(scope, nk.into(), name_s.into());
    for (rec_k, opt_k) in [
        ("parse", "createParserOptions"),
        ("html", "createHTML"),
        ("script", "createScript"),
        ("url", "createScriptURL"),
    ] {
        let mut val: Local<v8::Value> = v8::null(scope).into();
        if let Some(op) = opts {
            let k = v8::String::new(scope, opt_k).unwrap();
            let Some(raw_v) = op.get(scope, k.into()) else {
                return;
            };
            if !raw_v.is_undefined() && !raw_v.is_null() {
                if !raw_v.is_function() {
                    fail(
                        scope,
                        &format!(
                            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Failed to read the '{opt_k}' property from 'TrustedTypePolicyOptions': The provided value is not of type 'Function'."
                        ),
                    );
                    return;
                }
                val = raw_v;
            }
        }
        let rk = v8::String::new(scope, rec_k).unwrap();
        rec.set(scope, rk.into(), val);
    }
    let _ = names_set.add(scope, name_s.into());
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, o.into(), rec.into());
    }
    let sym_name = v8::String::new(scope, "diting.tt.policy").unwrap();
    let sym = v8::Symbol::for_key(scope, sym_name);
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
    ReturnValue::from_function_callback_info(info).set(o.into());
}

unsafe extern "C" fn cb_tt_policy_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "TrustedTypePolicy") {
        illegal(scope);
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let name = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, this.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|rec| {
            let nk = v8::String::new(scope, "name").unwrap();
            rec.get(scope, nk.into())
        })
        .unwrap_or_else(|| v8::String::empty(scope).into());
    ReturnValue::from_function_callback_info(info).set(name);
}

unsafe extern "C" fn cb_tt_create_parser_options(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "TrustedTypePolicy") {
        illegal(scope);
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
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let rec = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, this.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let parse_fn = rec.and_then(|r| {
        let pk = v8::String::new(scope, "parse").unwrap();
        Local::<v8::Function>::try_from(r.get(scope, pk.into())?).ok()
    });
    let Some(pf) = parse_fn else {
        let who = rec
            .and_then(|r| {
                let nk = v8::String::new(scope, "name").unwrap();
                r.get(scope, nk.into())
            })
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
    let run_scripts = Local::<v8::Object>::try_from(options)
        .ok()
        .and_then(|o| {
            let rk = v8::String::new(scope, "runScripts").unwrap();
            o.get(scope, rk.into()).map(|v| v.boolean_value(scope))
        })
        .unwrap_or(false);
    let arg_obj = v8::Object::new(scope);
    let rk = v8::String::new(scope, "runScripts").unwrap();
    let rv_b = v8::Boolean::new(scope, run_scripts);
    arg_obj.set(scope, rk.into(), rv_b.into());
    let undef = v8::undefined(scope);
    if pf.call(scope, undef.into(), &[arg_obj.into()]).is_none() {
        return;
    }
    if let Some(op) = proto_of(scope, global, "TrustedHTMLParserOptions") {
        if let Some(inst) = obj_create_proto(scope, op) {
            ReturnValue::from_function_callback_info(info).set(inst.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 4. AnimationTrigger / TimelineTrigger / TimelineTriggerRangeList
// ---------------------------------------------------------------------------

fn at_anims<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if let Some(v) = wm_get(scope, wm, this.into()) {
        if let Ok(a) = Local::<v8::Array>::try_from(v) {
            return Some(a);
        }
    }
    let arr = v8::Array::new(scope, 0);
    wm_set(scope, wm, this.into(), arr.into());
    Some(arr)
}

unsafe extern "C" fn cb_at_add_anim(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "AnimationTrigger") {
        illegal(scope);
        return;
    }
    if !require_args(scope, &args, 2, "addAnimation", "AnimationTrigger") {
        return;
    }
    let anim = args.get(0);
    if !is_instance_of_global(scope, global, anim, "Animation") {
        fail(
            scope,
            "Failed to execute 'addAnimation' on 'AnimationTrigger': parameter 1 is not of type 'Animation'.",
        );
        return;
    }
    let Some(bs) = args.get(1).to_string(scope) else {
        return;
    };
    let b = bs.to_rust_string_lossy(scope);
    if !matches!(b.as_str(), "none" | "pause" | "play" | "reset") {
        fail(
            scope,
            &format!(
                "Failed to execute 'addAnimation' on 'AnimationTrigger': The provided value '{b}' is not a valid enum value of type AnimationTriggerBehavior."
            ),
        );
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(arr) = at_anims(scope, wm, this) else {
        return;
    };
    for i in 0..arr.length() {
        if arr
            .get_index(scope, i)
            .map(|v| v.strict_equals(anim))
            .unwrap_or(false)
        {
            return;
        }
    }
    let len = arr.length();
    arr.set_index(scope, len, anim);
}

unsafe extern "C" fn cb_at_remove_anim(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "AnimationTrigger") {
        illegal(scope);
        return;
    }
    if !require_args(scope, &args, 1, "removeAnimation", "AnimationTrigger") {
        return;
    }
    let anim = args.get(0);
    if !is_instance_of_global(scope, global, anim, "Animation") {
        fail(
            scope,
            "Failed to execute 'removeAnimation' on 'AnimationTrigger': parameter 1 is not of type 'Animation'.",
        );
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(arr) = at_anims(scope, wm, this) else {
        return;
    };
    for i in 0..arr.length() {
        if arr
            .get_index(scope, i)
            .map(|v| v.strict_equals(anim))
            .unwrap_or(false)
        {
            let sk = v8::String::new(scope, "splice").unwrap();
            if let Some(sf) = arr
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let idx = v8::Integer::new_from_unsigned(scope, i);
                let one = v8::Integer::new(scope, 1);
                let _ = sf.call(scope, arr.into(), &[idx.into(), one.into()]);
            }
            return;
        }
    }
}

unsafe extern "C" fn cb_at_get_anims(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "AnimationTrigger") {
        illegal(scope);
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(arr) = at_anims(scope, wm, this) else {
        return;
    };
    let out = v8::Array::new(scope, arr.length() as i32);
    for i in 0..arr.length() {
        if let Some(v) = arr.get_index(scope, i) {
            out.set_index(scope, i, v);
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_tt_ranges_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "TimelineTrigger") {
        illegal(scope);
        return;
    }
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(v) = wm_get(scope, wm, this.into()) {
        if !v.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    if let Some(lp) = proto_of(scope, global, "TimelineTriggerRangeList") {
        if let Some(list) = obj_create_proto(scope, lp) {
            wm_set(scope, wm, this.into(), list.into());
            ReturnValue::from_function_callback_info(info).set(list.into());
        }
    }
}

unsafe extern "C" fn cb_ttrl_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "TimelineTriggerRangeList",
    ) {
        illegal(scope);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Integer::new(scope, 0).into());
}

unsafe extern "C" fn cb_ttrl_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "TimelineTriggerRangeList",
    ) {
        illegal(scope);
        return;
    }
    if !require_args(scope, &args, 1, "item", "TimelineTriggerRangeList") {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_ttrl_for_each(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "TimelineTriggerRangeList",
    ) {
        illegal(scope);
        return;
    }
    let _ = require_args(scope, &args, 1, "forEach", "TimelineTriggerRangeList");
}

unsafe extern "C" fn cb_ttrl_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "TimelineTriggerRangeList",
    ) {
        illegal(scope);
        return;
    }
    let arr = v8::Array::new(scope, 0);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(f) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = f.call(scope, arr.into(), &[]) {
            ReturnValue::from_function_callback_info(info).set(it);
        }
    }
}

// ---------------------------------------------------------------------------
pub(super) fn install_tail_chrome157(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. WebTransportDatagramDuplexStream
    if let (Some(dgp), Some(wtp)) = (
        proto_of(scope, global, "WebTransportDatagramDuplexStream"),
        proto_of(scope, global, "WebTransport"),
    ) {
        if let Some(dg_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, dg_wm.into());
            let d0 = v8::Integer::new(scope, wm_slot << 3);
            let d1 = v8::Integer::new(scope, (wm_slot << 3) | 1);
            let d2 = v8::Integer::new(scope, (wm_slot << 3) | 2);
            let d3 = v8::Integer::new(scope, (wm_slot << 3) | 3);
            def_ro_if_missing(scope, dgp, "readable", cb_wt_dg_get, Some(d0.into()));
            def_ro_if_missing(scope, dgp, "writable", cb_wt_dg_get, Some(d1.into()));
            def_rw_if_missing(
                scope,
                dgp,
                "incomingMaxBufferedDatagrams",
                cb_wt_dg_get,
                cb_wt_dg_set,
                Some(d2.into()),
            );
            def_rw_if_missing(
                scope,
                dgp,
                "outgoingMaxBufferedDatagrams",
                cb_wt_dg_get,
                cb_wt_dg_set,
                Some(d3.into()),
            );
            let wsmi = v8::Integer::new(scope, wm_slot);
            if let Some(g) = make_native_fn(
                scope,
                cb_wt_datagrams,
                "get datagrams",
                0,
                Some(wsmi.into()),
            ) {
                let dk: Local<Name> = v8::String::new(scope, "datagrams").unwrap().into();
                define_accessor(scope, wtp, dk, Some(g), None);
            }
        }
    }

    // 2. MediaStreamTrackProcessor
    if let (Some(p), Some(_)) = (
        proto_of(scope, global, "MediaStreamTrackProcessor"),
        proto_of(scope, global, "MediaStreamTrack"),
    ) {
        if let Some(ms_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, ms_wm.into());
            let wsmi = v8::Integer::new(scope, wm_slot);
            if let Some(ctor) = make_ctor(
                scope,
                cb_mstp_ctor,
                "MediaStreamTrackProcessor",
                1,
                Some(wsmi.into()),
            ) {
                let pk = v8::String::new(scope, "prototype").unwrap();
                let ck = v8::String::new(scope, "constructor").unwrap();
                let gk = v8::String::new(scope, "MediaStreamTrackProcessor").unwrap();
                ctor.set(scope, pk.into(), p.into());
                let _ = p.define_own_property(
                    scope,
                    ck.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let _ = global.define_own_property(
                    scope,
                    gk.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                for (i, name) in ["readable", "totalFrames", "discardedFrames"]
                    .iter()
                    .enumerate()
                {
                    let d = v8::Integer::new(scope, (wm_slot << 2) | i as i32);
                    def_ro_if_missing(scope, p, name, cb_mstp_get, Some(d.into()));
                }
            }
        }
    }

    // 3. TrustedTypePolicy.createParserOptions
    if let (Some(pp), Some(fp), Some(op)) = (
        proto_of(scope, global, "TrustedTypePolicy"),
        proto_of(scope, global, "TrustedTypePolicyFactory"),
        proto_of(scope, global, "TrustedHTMLParserOptions"),
    ) {
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        if op.has_own_property(scope, tag_sym.into()) != Some(true) {
            let tv = v8::String::new(scope, "TrustedHTMLParserOptions").unwrap();
            let _ = op.define_own_property(
                scope,
                tag_sym.into(),
                tv.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
        }
        if let Some(tt_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, tt_wm.into());
            let wsmi = v8::Integer::new(scope, wm_slot);
            def_method_if_missing(
                scope,
                fp,
                "createPolicy",
                1,
                cb_tt_create_policy,
                Some(wsmi.into()),
            );
            def_ro_if_missing(scope, pp, "name", cb_tt_policy_name, Some(wsmi.into()));
            def_method_if_missing(
                scope,
                pp,
                "createParserOptions",
                0,
                cb_tt_create_parser_options,
                Some(wsmi.into()),
            );
        }
    }

    // 4. AnimationTrigger / TimelineTrigger / TimelineTriggerRangeList
    if let (Some(atp), Some(ttp), Some(lp), Some(_)) = (
        proto_of(scope, global, "AnimationTrigger"),
        proto_of(scope, global, "TimelineTrigger"),
        proto_of(scope, global, "TimelineTriggerRangeList"),
        proto_of(scope, global, "Animation"),
    ) {
        if let (Some(at_wm), Some(list_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            let at_slot = alloc_patch_slot(scope, global, at_wm.into());
            let at_smi = v8::Integer::new(scope, at_slot);
            def_method_if_missing(
                scope,
                atp,
                "addAnimation",
                2,
                cb_at_add_anim,
                Some(at_smi.into()),
            );
            def_method_if_missing(
                scope,
                atp,
                "removeAnimation",
                1,
                cb_at_remove_anim,
                Some(at_smi.into()),
            );
            def_method_if_missing(
                scope,
                atp,
                "getAnimations",
                0,
                cb_at_get_anims,
                Some(at_smi.into()),
            );
            let list_slot = alloc_patch_slot(scope, global, list_wm.into());
            let list_smi = v8::Integer::new(scope, list_slot);
            def_ro_if_missing(
                scope,
                ttp,
                "ranges",
                cb_tt_ranges_get,
                Some(list_smi.into()),
            );
            def_ro_if_missing(scope, lp, "length", cb_ttrl_len, None);
            def_method_if_missing(scope, lp, "item", 1, cb_ttrl_item, None);
            def_method_if_missing(scope, lp, "forEach", 1, cb_ttrl_for_each, None);
            for n in ["entries", "keys", "values"] {
                def_method_if_missing(scope, lp, n, 0, cb_ttrl_iter, None);
            }
            seat_proto_order(
                scope,
                atp,
                &[
                    "addAnimation",
                    "getAnimations",
                    "removeAnimation",
                    "constructor",
                ],
            );
            seat_proto_order(scope, ttp, &["ranges", "constructor"]);
            seat_proto_order(
                scope,
                lp,
                &[
                    "entries",
                    "keys",
                    "values",
                    "forEach",
                    "length",
                    "item",
                    "constructor",
                ],
            );
        }
    }
}
