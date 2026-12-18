//! Native Rust implementation of `tail_members.js` Part 3 (Phase D1b):
//! Chrome 157 faces — WebTransport datagrams, `MediaStreamTrackProcessor`,
//! `TrustedTypePolicy.createParserOptions`, and `AnimationTrigger` /
//! `TimelineTrigger` / `TimelineTriggerRangeList`.

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error as fail;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{
    alloc_patch_slot, as_obj, cb_enter, check_brand, check_obj, def_m_i32, def_ro_i32,
    def_rw_if_missing, define_accessor, ensure_to_string_tag, get_fn, get_obj, new_global, new_wm,
    obj_create_proto, proto_of, require_args, seat_proto_str, to_number_or_fail, wm_get_obj,
};
use super::tail_transports::{def_brand_ro_const, def_wm_ro};
use super::v8_util::{priv_key, read_slot_obj};
use super::value_families::is_instance_of_global;
use v8::{FunctionCallbackInfo, Local, Name, PropertyAttribute};

pub(crate) fn tail_chrome157_external_refs() -> [RawCb; 7] {
    [
        cb_wt_dg_get,
        cb_wt_dg_set,
        cb_mstp_ctor,
        cb_tt_create_policy,
        cb_tt_policy_op,
        cb_at_method,
        cb_ttrl_method,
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
    wm: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(o) = wm_get_obj(scope, wm, this.into()) {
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
    wm_set(scope, wm, this.into(), rec.into());
    Some(rec)
}

const WT_DG_KEYS: [&str; 4] = ["readable", "writable", "inBuf", "outBuf"];

// Data = (wm_slot << 3) | kind: 0..=3 WebTransportDatagramDuplexStream getters, 4 WebTransport.datagrams
unsafe extern "C" fn cb_wt_dg_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 3;
    let kind = (packed & 0x7) as usize;
    if kind == 4 {
        if !check_obj(scope, this.into()) {
            return;
        }
        if let Some(v) = get_prop(scope, this, "_datagrams").filter(|v| v.boolean_value(scope)) {
            rv.set(v);
            return;
        }
        if let (Some(wm), Some(d)) = (
            read_slot_obj(scope, global, wm_slot),
            proto_of(scope, global, "WebTransportDatagramDuplexStream")
                .and_then(|p| obj_create_proto(scope, p)),
        ) {
            let _ = wt_dg_open(scope, global, wm, d);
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
        read_slot_obj(scope, global, wm_slot)
            .and_then(|wm| wt_dg_open(scope, global, wm, this))
            .and_then(|rec| get_prop(scope, rec, key))
    }) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_wt_dg_set(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_brand(
        scope,
        global,
        this.into(),
        "WebTransportDatagramDuplexStream",
    ) {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (prop_name, key) = if (packed & 0x7) == 3 {
        ("outgoingMaxBufferedDatagrams", "outBuf")
    } else {
        ("incomingMaxBufferedDatagrams", "inBuf")
    };
    let prefix =
        format!("Failed to set the '{prop_name}' property on 'WebTransportDatagramDuplexStream'");
    let Some(n_val) = to_number_or_fail(scope, args.get(0), &prefix) else {
        return;
    };
    let count: u32 = if !n_val.is_finite() || n_val == 0.0 {
        1
    } else {
        let mut r = n_val.trunc() % 4_294_967_296.0_f64;
        if r < 0.0 {
            r += 4_294_967_296.0_f64;
        }
        (r as u32).max(1)
    };
    if let Some(rec) =
        read_slot_obj(scope, global, packed >> 3).and_then(|wm| wt_dg_open(scope, global, wm, this))
    {
        let nv = v8::Integer::new_from_unsigned(scope, count);
        set_prop(scope, rec, key, nv.into());
    }
}

// ---------------------------------------------------------------------------
// 2. MediaStreamTrackProcessor
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_mstp_ctor(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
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
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let (Some(wm), Some(o), Some(rs)) = (
        read_slot_obj(scope, global, wm_slot),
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
    wm_set(scope, wm, o.into(), rec.into());
    rv.set(o.into());
}

// ---------------------------------------------------------------------------
// 3. TrustedTypePolicy.createParserOptions
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_tt_create_policy(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "TrustedTypePolicyFactory",
        "createPolicy",
    ) {
        return;
    }
    let this = args.this();
    if !check_brand(scope, global, this.into(), "TrustedTypePolicyFactory") {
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
    let opts = as_obj(options);
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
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
        return;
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

    if let Some(ops) = get_obj(scope, global, "_OPS") {
        if let Some(chk_fn) = get_fn(scope, ops, "op_csp_tt_policy_check") {
            let framed = super::csp_report_d2::format_callsite_sample(scope, &name_rust);
            let fv = v8_str(scope, &framed);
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

    let Some(o) =
        proto_of(scope, global, "TrustedTypePolicy").and_then(|pp| obj_create_proto(scope, pp))
    else {
        return;
    };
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
            let Some(raw_v) = get_prop(scope, op, opt_k) else {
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
        set_prop(scope, rec, rec_k, val);
    }
    let _ = names_set.add(scope, name_s.into());
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(wm) = read_slot_obj(scope, global, wm_slot) {
        wm_set(scope, wm, o.into(), rec.into());
    }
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
}

// Data = (wm_slot << 1) | op: 0=TrustedTypePolicy.name, 1=TrustedTypePolicy.createParserOptions
unsafe extern "C" fn cb_tt_policy_op(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_brand(scope, global, this.into(), "TrustedTypePolicy") {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let rec =
        read_slot_obj(scope, global, packed >> 1).and_then(|wm| wm_get_obj(scope, wm, this.into()));
    if (packed & 1) == 0 {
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
    let run_scripts = as_obj(options)
        .and_then(|o| get_prop(scope, o, "runScripts"))
        .is_some_and(|v| v.boolean_value(scope));
    let arg_obj = v8::Object::new(scope);
    let rb = v8::Boolean::new(scope, run_scripts);
    set_prop(scope, arg_obj, "runScripts", rb.into());
    let undef = v8::undefined(scope);
    if pf.call(scope, undef.into(), &[arg_obj.into()]).is_none() {
        return;
    }
    if let Some(inst) = proto_of(scope, global, "TrustedHTMLParserOptions")
        .and_then(|op| obj_create_proto(scope, op))
    {
        rv.set(inst.into());
    }
}

// ---------------------------------------------------------------------------
// 4. AnimationTrigger / TimelineTrigger / TimelineTriggerRangeList
// ---------------------------------------------------------------------------

fn at_anims<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(a) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return a;
    }
    let arr = v8::Array::new(scope, 0);
    wm_set(scope, wm, this.into(), arr.into());
    arr
}

// Data = (at_slot << 2) | op: 0=addAnimation, 1=removeAnimation, 2=getAnimations
unsafe extern "C" fn cb_at_method(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_brand(scope, global, this.into(), "AnimationTrigger") {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = packed & 3;
    if op == 0 || op == 1 {
        let (method, need) = if op == 0 {
            ("addAnimation", 2)
        } else {
            ("removeAnimation", 1)
        };
        if !require_args(scope, &args, need, method, "AnimationTrigger") {
            return;
        }
        let anim = args.get(0);
        if !is_instance_of_global(scope, global, anim, "Animation") {
            fail(
                scope,
                &format!("Failed to execute '{method}' on 'AnimationTrigger': parameter 1 is not of type 'Animation'."),
            );
            return;
        }
        if op == 0 {
            let Some(bs) = args.get(1).to_string(scope) else {
                return;
            };
            let b = bs.to_rust_string_lossy(scope);
            if !matches!(b.as_str(), "none" | "pause" | "play" | "reset") {
                fail(
                    scope,
                    &format!("Failed to execute 'addAnimation' on 'AnimationTrigger': The provided value '{b}' is not a valid enum value of type AnimationTriggerBehavior."),
                );
                return;
            }
        }
        let Some(wm) = read_slot_obj(scope, global, packed >> 2) else {
            return;
        };
        let arr = at_anims(scope, wm, this);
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
        let Some(wm) = read_slot_obj(scope, global, packed >> 2) else {
            return;
        };
        let arr = at_anims(scope, wm, this);
        let out = v8::Array::new(scope, arr.length() as i32);
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                out.set_index(scope, i, v);
            }
        }
        rv.set(out.into());
    }
}

// Data = (slot << 2) | op: 0=TTRL.item, 1=TTRL.forEach, 2=TTRL iter, 3=TimelineTrigger.ranges
unsafe extern "C" fn cb_ttrl_method(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let op = packed & 3;
    let this = args.this();
    if op == 3 {
        if !check_brand(scope, global, this.into(), "TimelineTrigger") {
            return;
        }
        let Some(wm) = read_slot_obj(scope, global, packed >> 2) else {
            return;
        };
        if let Some(v) = wm_get(scope, wm, this.into()).filter(|v| !v.is_undefined()) {
            rv.set(v);
            return;
        }
        if let Some(list) = proto_of(scope, global, "TimelineTriggerRangeList")
            .and_then(|lp| obj_create_proto(scope, lp))
        {
            wm_set(scope, wm, this.into(), list.into());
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
                rv.set(v8::null(scope).into());
            }
        }
        1 => {
            let _ = require_args(scope, &args, 1, "forEach", "TimelineTriggerRangeList");
        }
        2 => {
            let arr = v8::Array::new(scope, 0);
            let sym = v8::Symbol::get_iterator(scope);
            if let Some(it) = arr
                .get(scope, sym.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|f| f.call(scope, arr.into(), &[]))
            {
                rv.set(it);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_tail_chrome157(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let (Some(dgp), Some(wtp)) = (
        proto_of(scope, global, "WebTransportDatagramDuplexStream"),
        proto_of(scope, global, "WebTransport"),
    ) {
        if let Some(dg_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, dg_wm.into());
            for (i, name, rw) in [
                (0, "readable", false),
                (1, "writable", false),
                (2, "incomingMaxBufferedDatagrams", true),
                (3, "outgoingMaxBufferedDatagrams", true),
            ] {
                let tag = (wm_slot << 3) | i;
                if rw {
                    let d = v8::Integer::new(scope, tag);
                    def_rw_if_missing(scope, dgp, name, cb_wt_dg_get, cb_wt_dg_set, Some(d.into()));
                } else {
                    def_ro_i32(scope, dgp, name, cb_wt_dg_get, tag);
                }
            }
            let d4 = v8::Integer::new(scope, (wm_slot << 3) | 4);
            if let Some(g) =
                make_native_fn(scope, cb_wt_dg_get, "get datagrams", 0, Some(d4.into()))
            {
                let dk: Local<Name> = v8_str(scope, "datagrams").into();
                define_accessor(scope, wtp, dk, Some(g), None);
            }
        }
    }

    if let (Some(p), Some(_)) = (
        proto_of(scope, global, "MediaStreamTrackProcessor"),
        proto_of(scope, global, "MediaStreamTrack"),
    ) {
        if let Some(ms_wm) = new_wm(scope, global) {
            let ms_slot = alloc_patch_slot(scope, global, ms_wm.into());
            let wsmi = v8::Integer::new(scope, ms_slot);
            if let Some(ctor) = make_ctor(
                scope,
                cb_mstp_ctor,
                "MediaStreamTrackProcessor",
                1,
                Some(wsmi.into()),
            ) {
                set_prop(scope, ctor.into(), "prototype", p.into());
                let (ck, gk) = (
                    v8_str(scope, "constructor"),
                    v8_str(scope, "MediaStreamTrackProcessor"),
                );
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
                for (prop, key) in [
                    ("readable", "readable"),
                    ("totalFrames", "total"),
                    ("discardedFrames", "discarded"),
                ] {
                    def_wm_ro(
                        scope,
                        global,
                        p,
                        prop,
                        ms_wm,
                        Some(key),
                        Some("MediaStreamTrackProcessor"),
                    );
                }
            }
        }
    }

    if let (Some(pp), Some(fp), Some(op)) = (
        proto_of(scope, global, "TrustedTypePolicy"),
        proto_of(scope, global, "TrustedTypePolicyFactory"),
        proto_of(scope, global, "TrustedHTMLParserOptions"),
    ) {
        ensure_to_string_tag(scope, op, "TrustedHTMLParserOptions");
        if let Some(tt_wm) = new_wm(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, tt_wm.into());
            def_m_i32(scope, fp, "createPolicy", 1, cb_tt_create_policy, wm_slot);
            super::finalize_ladders::mark_proto_self_arity(
                scope,
                fp,
                "TrustedTypePolicyFactory",
                "createPolicy",
                1,
                false,
            );
            def_ro_i32(scope, pp, "name", cb_tt_policy_op, wm_slot << 1);
            def_m_i32(
                scope,
                pp,
                "createParserOptions",
                0,
                cb_tt_policy_op,
                (wm_slot << 1) | 1,
            );
        }
    }

    if let (Some(atp), Some(ttp), Some(lp), Some(_)) = (
        proto_of(scope, global, "AnimationTrigger"),
        proto_of(scope, global, "TimelineTrigger"),
        proto_of(scope, global, "TimelineTriggerRangeList"),
        proto_of(scope, global, "Animation"),
    ) {
        if let (Some(at_wm), Some(list_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            let at_slot = alloc_patch_slot(scope, global, at_wm.into());
            for (op, name, len) in [
                (0, "addAnimation", 2),
                (1, "removeAnimation", 1),
                (2, "getAnimations", 0),
            ] {
                def_m_i32(scope, atp, name, len, cb_at_method, (at_slot << 2) | op);
            }
            let list_slot = alloc_patch_slot(scope, global, list_wm.into());
            def_ro_i32(scope, ttp, "ranges", cb_ttrl_method, (list_slot << 2) | 3);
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
}
