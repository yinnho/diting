//! Native Rust implementation of `tail_members.js` Part 1 (Phase D1b):
//! shared helpers, event handlers, legacy constants, AudioNode/AudioContext,
//! ChildNode/DOM/Canvas/Path2D, Chrome 157 element-image canvas face,
//! `createValueRange`, and `OpaqueRange`.

use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot as raw_alloc_patch_slot, define_accessor as raw_define_accessor,
    make_native_fn, read_patch_slot as raw_read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, has_own};
use super::value_families::{
    define_method_on as raw_define_method_on, require_args as raw_require_args,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn tail_dom_canvas_external_refs() -> [RawCb; 23] {
    [
        cb_tail_on_get,
        cb_tail_on_set,
        cb_an_connect,
        cb_an_disconnect,
        cb_an_get,
        cb_an_cc_set,
        cb_an_ccm_set,
        cb_an_ci_set,
        cb_ac_sink_id_get,
        cb_ac_set_sink_id,
        cb_ac_sink_dispatch,
        cb_bac_rq_size_get,
        cb_bac_worklet_get,
        cb_doctype_forward,
        cb_range_expand,
        cb_attr_str_get,
        cb_attr_str_set,
        cb_attr_bool_get,
        cb_attr_bool_set,
        cb_iframe_fp_get,
        cb_sr_ref_target_get,
        cb_sr_ref_target_set,
        cb_tail_const_get,
    ]
}

// ---------------------------------------------------------------------------
// Shared helpers reused by tail_media_css.rs and tail_chrome157.rs
// ---------------------------------------------------------------------------

pub(super) fn alloc_patch_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> i32 {
    raw_alloc_patch_slot(scope, global, val)
        .int32_value(scope)
        .unwrap_or(-1)
}

pub(super) fn read_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<v8::Object>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    if idx < 0 {
        return None;
    }
    let iv = v8::Integer::new(scope, idx);
    raw_read_patch_slot(scope, iv.into())
}

pub(super) fn define_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    key: Local<Name>,
    get: Option<Local<v8::Function>>,
    set: Option<Local<v8::Function>>,
) {
    let global = scope.get_current_context().global(scope);
    if let Some(h) = obj_helpers(scope, global) {
        raw_define_accessor(scope, &h, obj, key, get, set, true, true);
    }
}

pub(super) fn define_method_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    cb: RawCb,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
) {
    raw_define_method_on(scope, proto, name, len, cb, data);
}

pub(super) fn require_args(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments,
    need: i32,
    method: &str,
    iface: &str,
) -> bool {
    let ctx = format!("Failed to execute '{method}' on '{iface}'");
    raw_require_args(scope, args.length(), need, &ctx)
}

pub(super) fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

pub(super) fn obj_create_null<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let oc = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let cf = Local::<v8::Function>::try_from(oc.get(scope, ck.into())?).ok()?;
    let nv = v8::null(scope);
    Local::<v8::Object>::try_from(cf.call(scope, oc.into(), &[nv.into()])?).ok()
}

pub(super) fn obj_create_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let oc = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let cf = Local::<v8::Function>::try_from(oc.get(scope, ck.into())?).ok()?;
    Local::<v8::Object>::try_from(cf.call(scope, oc.into(), &[proto.into()])?).ok()
}

pub(super) fn proto_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    cn: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, cn).unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

pub(super) fn check_obj(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Value>) -> bool {
    if this.is_null() || (!this.is_object() && !this.is_function()) {
        illegal(scope);
        return false;
    }
    true
}

pub(super) fn get_or_init_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<v8::Object>,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(v) = wm_get(scope, wm, this) {
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            return Some(o);
        }
    }
    let bag = v8::Object::new(scope);
    let h = obj_create_null(scope)?;
    let v = obj_create_null(scope)?;
    let hk = v8::String::new(scope, "h").unwrap();
    let vk = v8::String::new(scope, "v").unwrap();
    bag.set(scope, hk.into(), h.into());
    bag.set(scope, vk.into(), v.into());
    wm_set(scope, wm, this, bag.into());
    Some(bag)
}

pub(super) fn bag_sub<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<v8::Object>,
    this: Local<v8::Value>,
    sub: &str,
) -> Option<Local<'s, v8::Object>> {
    let bag = get_or_init_bag(scope, wm, this)?;
    let sk = v8::String::new(scope, sub).unwrap();
    Local::<v8::Object>::try_from(bag.get(scope, sk.into())?).ok()
}

pub(super) fn def_ro_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    get_cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if has_own(scope, proto, name) {
        return;
    }
    let nk: Local<Name> = v8::String::new(scope, name).unwrap().into();
    let Some(g) = make_native_fn(scope, get_cb, &format!("get {name}"), 0, data) else {
        return;
    };
    define_accessor(scope, proto, nk, Some(g), None);
}

pub(super) fn def_rw_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if has_own(scope, proto, name) {
        return;
    }
    let nk: Local<Name> = v8::String::new(scope, name).unwrap().into();
    let Some(g) = make_native_fn(scope, get_cb, &format!("get {name}"), 0, data) else {
        return;
    };
    let Some(s) = make_native_fn(scope, set_cb, &format!("set {name}"), 1, data) else {
        return;
    };
    define_accessor(scope, proto, nk, Some(g), Some(s));
}

pub(super) fn def_method_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if has_own(scope, proto, name) {
        return;
    }
    define_method_on(scope, proto, name, cb, len, data);
}

pub(super) fn seat_proto_order(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    want: &[&str],
) {
    let global = scope.get_current_context().global(scope);
    let Some(helpers) = obj_helpers(scope, global) else {
        return;
    };
    let Some(raw) = helpers
        .gopn
        .call(scope, helpers.object.into(), &[proto.into()])
    else {
        return;
    };
    let Ok(arr) = Local::<v8::Array>::try_from(raw) else {
        return;
    };
    let mut names = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(v) = arr.get_index(scope, i) {
            names.push(v.to_rust_string_lossy(scope));
        }
    }
    let mut seq: Vec<String> = Vec::with_capacity(names.len());
    for &w in want {
        if names.iter().any(|n| n == w) {
            seq.push(w.to_string());
        }
    }
    for n in &names {
        if !want.contains(&n.as_str()) {
            seq.push(n.clone());
        }
    }
    if seq == names {
        return;
    }
    let mut saved = Vec::new();
    for k in &seq {
        if let Some(desc) = get_own_desc(scope, &helpers, proto, k) {
            let ck = v8::String::new(scope, "configurable").unwrap();
            let is_cfg = desc
                .get(scope, ck.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if is_cfg {
                let ks: Local<Name> = v8::String::new(scope, k).unwrap().into();
                let _ = proto.delete(scope, ks.into());
                saved.push((ks, desc));
            }
        }
    }
    for (ks, desc) in saved {
        let _ = helpers.def.call(
            scope,
            helpers.object.into(),
            &[proto.into(), ks.into(), desc.into()],
        );
    }
}

pub(super) fn seat_after(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    anchor: &str,
    prop: &str,
) {
    let global = scope.get_current_context().global(scope);
    let Some(helpers) = obj_helpers(scope, global) else {
        return;
    };
    let Some(raw) = helpers
        .gopn
        .call(scope, helpers.object.into(), &[proto.into()])
    else {
        return;
    };
    let Ok(arr) = Local::<v8::Array>::try_from(raw) else {
        return;
    };
    let mut names = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(v) = arr.get_index(scope, i) {
            names.push(v.to_rust_string_lossy(scope));
        }
    }
    let Some(at) = names.iter().position(|n| n == anchor) else {
        return;
    };
    if names.get(at + 1).map(|s| s.as_str()) == Some(prop) {
        return;
    }
    let mut tail = Vec::new();
    for name in &names[at + 1..] {
        if name == prop {
            continue;
        }
        if let Some(desc) = get_own_desc(scope, &helpers, proto, name) {
            let ck = v8::String::new(scope, "configurable").unwrap();
            if desc
                .get(scope, ck.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                let ks: Local<Name> = v8::String::new(scope, name).unwrap().into();
                let _ = proto.delete(scope, ks.into());
                tail.push((ks, desc));
            }
        }
    }
    if let Some(mine) = get_own_desc(scope, &helpers, proto, prop) {
        let ck = v8::String::new(scope, "configurable").unwrap();
        if mine
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            let pk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            let _ = proto.delete(scope, pk.into());
            let _ = helpers.def.call(
                scope,
                helpers.object.into(),
                &[proto.into(), pk.into(), mine.into()],
            );
        }
    }
    for (ks, desc) in tail {
        let _ = helpers.def.call(
            scope,
            helpers.object.into(),
            &[proto.into(), ks.into(), desc.into()],
        );
    }
}

pub(super) fn alloc_pair_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    a: Local<v8::Value>,
    b: Local<v8::Value>,
) -> i32 {
    let arr = v8::Array::new(scope, 2);
    arr.set_index(scope, 0, a);
    arr.set_index(scope, 1, b);
    alloc_patch_slot(scope, global, arr.into())
}

pub(super) fn install_on_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
    cn: &str,
    types: &[&str],
) {
    let Some(proto) = proto_of(scope, global, cn) else {
        return;
    };
    for &t in types {
        let tk = v8::String::new(scope, t).unwrap();
        let slot = alloc_pair_slot(scope, global, wm.into(), tk.into());
        let data = v8::Integer::new(scope, slot);
        def_rw_if_missing(
            scope,
            proto,
            &format!("on{t}"),
            cb_tail_on_get,
            cb_tail_on_set,
            Some(data.into()),
        );
    }
}

pub(super) fn install_ro_const(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    val: Local<v8::Value>,
) {
    let slot = alloc_patch_slot(scope, global, val);
    let data = v8::Integer::new(scope, slot);
    def_ro_if_missing(scope, proto, name, cb_tail_const_get, Some(data.into()));
}

unsafe extern "C" fn cb_tail_const_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(v) = read_patch_slot(scope, global, idx) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

// ---------------------------------------------------------------------------
// 1. Event-handler attributes
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_tail_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(tk) = pair.get_index(scope, 1) else {
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(h) = bag_sub(scope, wm, this.into(), "h") {
        if let Some(val) = h.get(scope, tk) {
            if !val.is_undefined() && !val.is_null() {
                rv.set(val);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_tail_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(tk) = pair.get_index(scope, 1) else {
        return;
    };
    if let Some(h) = bag_sub(scope, wm, this.into(), "h") {
        let v = args.get(0);
        let stored: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        h.set(scope, tk, stored);
    }
}

// ---------------------------------------------------------------------------
// 2. AudioNode / AudioContext / BaseAudioContext
// ---------------------------------------------------------------------------

fn need_an_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new(scope, "__diting_anState").unwrap();
    let wm = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok();
    if let Some(wm) = wm {
        if let Some(v) = wm_get(scope, wm, this.into()) {
            if let Ok(o) = Local::<v8::Object>::try_from(v) {
                return Some(o);
            }
        }
    }
    illegal(scope);
    None
}

unsafe extern "C" fn cb_an_connect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new(scope, "__diting_anConnect").unwrap();
    let Some(f) = global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let dest = args.get(0);
    if let Some(res) = f.call(scope, args.this().into(), &[dest]) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

unsafe extern "C" fn cb_an_disconnect(_info: *const FunctionCallbackInfo) {}

const AN_GET_PROPS: [&str; 6] = [
    "context",
    "numberOfInputs",
    "numberOfOutputs",
    "channelCount",
    "channelCountMode",
    "channelInterpretation",
];

unsafe extern "C" fn cb_an_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(s) = need_an_state(scope, this) else {
        return;
    };
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&prop) = AN_GET_PROPS.get(idx) else {
        return;
    };
    let pk = v8::String::new(scope, prop).unwrap();
    if let Some(v) = s.get(scope, pk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_an_cc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(s) = need_an_state(scope, this) else {
        return;
    };
    let Some(num) = args.get(0).number_value(scope) else {
        return;
    };
    let n = if num.is_finite() {
        (num.trunc() as i64) as u32
    } else {
        0
    };
    if !(1..=32).contains(&n) {
        throw_dom_exception(
            scope,
            &format!("Failed to set the 'channelCount' property on 'AudioNode': The channel count provided ({n}) is outside the range [1, 32]."),
            "NotSupportedError",
        );
        return;
    }
    let pk = v8::String::new(scope, "channelCount").unwrap();
    let nv = v8::Integer::new_from_unsigned(scope, n);
    s.set(scope, pk.into(), nv.into());
}

unsafe extern "C" fn cb_an_ccm_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(s) = need_an_state(scope, this) else {
        return;
    };
    let Some(xs) = args.get(0).to_string(scope) else {
        return;
    };
    let x = xs.to_rust_string_lossy(scope);
    if matches!(x.as_str(), "max" | "clamped-max" | "explicit") {
        let pk = v8::String::new(scope, "channelCountMode").unwrap();
        s.set(scope, pk.into(), xs.into());
    }
}

unsafe extern "C" fn cb_an_ci_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(s) = need_an_state(scope, this) else {
        return;
    };
    let Some(xs) = args.get(0).to_string(scope) else {
        return;
    };
    let x = xs.to_rust_string_lossy(scope);
    if matches!(x.as_str(), "speakers" | "discrete") {
        let pk = v8::String::new(scope, "channelInterpretation").unwrap();
        s.set(scope, pk.into(), xs.into());
    }
}

unsafe extern "C" fn cb_ac_sink_id_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(vbag) = bag_sub(scope, wm, this.into(), "v") {
        let k = v8::String::new(scope, "sinkId").unwrap();
        if let Some(v) = vbag.get(scope, k.into()) {
            if !v.is_undefined() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::String::empty(scope).into());
}

unsafe extern "C" fn cb_ac_sink_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, "Event").unwrap();
    let dk = v8::String::new(scope, "dispatchEvent").unwrap();
    let Some(ec) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(df) = target
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let sk = v8::String::new(tc, "sinkchange").unwrap();
    if let Some(ev) = ec.new_instance(tc, &[sk.into()]) {
        let _ = df.call(tc, target.into(), &[ev.into()]);
    }
}

unsafe extern "C" fn cb_ac_set_sink_id(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let this = args.this();
    if this.is_null() || (!this.is_object() && !this.is_function()) {
        let msg = v8::String::new(scope, "Illegal invocation").unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
        rv.set(promise.into());
        return;
    }
    if args.length() < 1 {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'setSinkId' on 'AudioContext': 1 argument required, but only 0 present.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
        rv.set(promise.into());
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let u = v8::undefined(scope);
        resolver.resolve(scope, u.into());
        rv.set(promise.into());
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        let u = v8::undefined(scope);
        resolver.resolve(scope, u.into());
        rv.set(promise.into());
        return;
    };
    let id = args.get(0);
    let next: Local<v8::Value> = if !id.is_null() && id.is_object() {
        let id_obj = Local::<v8::Object>::try_from(id).unwrap();
        let tk = v8::String::new(scope, "type").unwrap();
        let tv = id_obj
            .get(scope, tk.into())
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8::String::new(scope, "undefined").unwrap());
        let o = v8::Object::new(scope);
        o.set(scope, tk.into(), tv.into());
        o.into()
    } else {
        match id.to_string(scope) {
            Some(s) => s.into(),
            None => return,
        }
    };
    let sk = v8::String::new(scope, "sinkId").unwrap();
    let prev = vbag
        .get(scope, sk.into())
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let prev_j = v8::json::stringify(scope, prev)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let next_j = v8::json::stringify(scope, next)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    vbag.set(scope, sk.into(), next);
    if prev_j != next_j {
        if let Some(r2) = v8::PromiseResolver::new(scope) {
            let p2 = r2.get_promise(scope);
            let u = v8::undefined(scope);
            r2.resolve(scope, u.into());
            if let Some(cb) = v8::Function::builder_raw(cb_ac_sink_dispatch)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = p2.then(scope, cb);
            }
        }
    }
    let u = v8::undefined(scope);
    resolver.resolve(scope, u.into());
    rv.set(promise.into());
}

unsafe extern "C" fn cb_bac_rq_size_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Integer::new(scope, 128).into());
}

unsafe extern "C" fn cb_bac_worklet_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let wk = v8::String::new(scope, "worklet").unwrap();
    let existing = vbag.get(scope, wk.into());
    if let Some(v) = existing {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let inst = proto_of(scope, global, "AudioWorklet")
        .and_then(|p| obj_create_proto(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    vbag.set(scope, wk.into(), inst.into());
    ReturnValue::from_function_callback_info(info).set(inst.into());
}

// ---------------------------------------------------------------------------
// 3. ChildNode / DOM / HTMLCanvas / Path2D
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_doctype_forward(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(f) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut call_args = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        call_args.push(args.get(i));
    }
    if let Some(res) = f.call(scope, this.into(), &call_args) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

unsafe extern "C" fn cb_range_expand(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    let u = args.get(0);
    if !u.is_undefined() {
        let _ = u.to_string(scope);
    }
}

unsafe extern "C" fn cb_attr_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(attr) = read_patch_slot(scope, global, idx) else {
        return;
    };
    let gk = v8::String::new(scope, "getAttribute").unwrap();
    let Some(gf) = this
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(v) = gf.call(scope, this.into(), &[attr]) else {
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    if v.is_null() {
        rv.set(v8::String::empty(scope).into());
    } else {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_attr_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(attr) = read_patch_slot(scope, global, idx) else {
        return;
    };
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let sk = v8::String::new(scope, "setAttribute").unwrap();
    if let Some(sf) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = sf.call(scope, this.into(), &[attr, sv.into()]);
    }
}

unsafe extern "C" fn cb_attr_bool_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(attr) = read_patch_slot(scope, global, idx) else {
        return;
    };
    let hk = v8::String::new(scope, "hasAttribute").unwrap();
    let Some(hf) = this
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(v) = hf.call(scope, this.into(), &[attr]) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_attr_bool_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(attr) = read_patch_slot(scope, global, idx) else {
        return;
    };
    if args.get(0).boolean_value(scope) {
        let sk = v8::String::new(scope, "setAttribute").unwrap();
        if let Some(sf) = this
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let empty = v8::String::empty(scope);
            let _ = sf.call(scope, this.into(), &[attr, empty.into()]);
        }
    } else {
        let rk = v8::String::new(scope, "removeAttribute").unwrap();
        if let Some(rf) = this
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = rf.call(scope, this.into(), &[attr]);
        }
    }
}

unsafe extern "C" fn cb_iframe_fp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let fk = v8::String::new(scope, "fp").unwrap();
    if let Some(v) = vbag.get(scope, fk.into()) {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let fp: Local<v8::Value> = if let Some(p) = proto_of(scope, global, "FeaturePolicy") {
        obj_create_proto(scope, p)
            .map(Into::into)
            .unwrap_or_else(|| v8::Object::new(scope).into())
    } else {
        let dk = v8::String::new(scope, "document").unwrap();
        let fpk = v8::String::new(scope, "featurePolicy").unwrap();
        global
            .get(scope, dk.into())
            .and_then(|d| Local::<v8::Object>::try_from(d).ok())
            .and_then(|d| d.get(scope, fpk.into()))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Object::new(scope).into())
    };
    vbag.set(scope, fk.into(), fp);
    ReturnValue::from_function_callback_info(info).set(fp);
}

unsafe extern "C" fn cb_sr_ref_target_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(vbag) = bag_sub(scope, wm, this.into(), "v") {
        if has_own(scope, vbag, "rt") {
            let rk = v8::String::new(scope, "rt").unwrap();
            if let Some(v) = vbag.get(scope, rk.into()) {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_sr_ref_target_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let v = args.get(0);
    if v.is_symbol() {
        fail(
            scope,
            "Failed to set the 'referenceTarget' property on 'ShadowRoot': Cannot convert a Symbol value to a string",
        );
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(vbag) = bag_sub(scope, wm, this.into(), "v") {
        let stored: Local<v8::Value> = if v.is_null() || v.is_undefined() {
            v8::null(scope).into()
        } else {
            match v.to_string(scope) {
                Some(s) => s.into(),
                None => return,
            }
        };
        let rk = v8::String::new(scope, "rt").unwrap();
        vbag.set(scope, rk.into(), stored);
    }
}

// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_tail_dom_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    // 1. Event-handler attributes
    let handler_specs: &[(&str, &[&str])] = &[
        (
            "BatteryManager",
            &[
                "chargingchange",
                "chargingtimechange",
                "dischargingtimechange",
                "levelchange",
            ],
        ),
        (
            "MediaStream",
            &["addtrack", "removetrack", "active", "inactive"],
        ),
        ("OffscreenCanvas", &["contextlost", "contextrestored"]),
        ("Performance", &["resourcetimingbufferfull"]),
        ("RTCDtlsTransport", &["statechange", "error"]),
        ("RTCSctpTransport", &["statechange"]),
        (
            "ServiceWorkerContainer",
            &["controllerchange", "message", "messageerror"],
        ),
        ("SharedWorker", &["error"]),
        ("TextTrackCue", &["enter", "exit"]),
        ("VisualViewport", &["resize", "scroll", "scrollend"]),
        ("AudioContext", &["sinkchange"]),
        ("MediaSource", &["sourceopen", "sourceended", "sourceclose"]),
    ];
    for &(cn, types) in handler_specs {
        install_on_handlers(scope, global, wm, cn, types);
    }

    // 2. Legacy constants
    type ConstGroup<'a> = (&'a str, &'a [(&'a str, i32)], bool);
    let const_specs: &[ConstGroup<'_>] = &[
        (
            "WebSocket",
            &[
                ("CONNECTING", 0),
                ("OPEN", 1),
                ("CLOSING", 2),
                ("CLOSED", 3),
            ],
            false,
        ),
        (
            "EventSource",
            &[("CONNECTING", 0), ("OPEN", 1), ("CLOSED", 2)],
            false,
        ),
        ("Window", &[("TEMPORARY", 0), ("PERSISTENT", 1)], false),
        (
            "SVGTextPathElement",
            &[
                ("TEXTPATH_SIDETYPE_UNKNOWN", 0),
                ("TEXTPATH_SIDETYPE_LEFT", 1),
                ("TEXTPATH_SIDETYPE_RIGHT", 2),
            ],
            true,
        ),
    ];
    for &(cn, entries, ctor_cfg) in const_specs {
        let p = proto_of(scope, global, cn);
        let ck = v8::String::new(scope, cn).unwrap();
        let c = global
            .get(scope, ck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        for &(name, val) in entries {
            let nk: Local<Name> = v8::String::new(scope, name).unwrap().into();
            let nv = v8::Integer::new(scope, val);
            if let Some(proto) = p {
                if !has_own(scope, proto, name) {
                    let p_attrs = if ctor_cfg {
                        PropertyAttribute::READ_ONLY
                    } else {
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE
                    };
                    let _ = proto.define_own_property(scope, nk, nv.into(), p_attrs);
                }
            }
            if let Some(ctor) = c {
                let ctor_obj: Local<v8::Object> = ctor.into();
                if !has_own(scope, ctor_obj, name) {
                    let attrs = if ctor_cfg {
                        PropertyAttribute::READ_ONLY
                    } else {
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE
                    };
                    let _ = ctor_obj.define_own_property(scope, nk, nv.into(), attrs);
                }
            }
        }
    }

    // 3. AudioNode / AudioContext / BaseAudioContext
    if let Some(anp) = proto_of(scope, global, "AudioNode") {
        let ck = v8::String::new(scope, "__diting_anConnect").unwrap();
        if global
            .get(scope, ck.into())
            .map(|v| v.is_function())
            .unwrap_or(false)
        {
            define_method_on(scope, anp, "connect", cb_an_connect, 1, None);
            define_method_on(scope, anp, "disconnect", cb_an_disconnect, 0, None);
        }
        for (i, &name) in ["context", "numberOfInputs", "numberOfOutputs"]
            .iter()
            .enumerate()
        {
            let d = v8::Integer::new(scope, i as i32);
            def_ro_if_missing(scope, anp, name, cb_an_get, Some(d.into()));
        }
        let d3 = v8::Integer::new(scope, 3);
        def_rw_if_missing(
            scope,
            anp,
            "channelCount",
            cb_an_get,
            cb_an_cc_set,
            Some(d3.into()),
        );
        let d4 = v8::Integer::new(scope, 4);
        def_rw_if_missing(
            scope,
            anp,
            "channelCountMode",
            cb_an_get,
            cb_an_ccm_set,
            Some(d4.into()),
        );
        let d5 = v8::Integer::new(scope, 5);
        def_rw_if_missing(
            scope,
            anp,
            "channelInterpretation",
            cb_an_get,
            cb_an_ci_set,
            Some(d5.into()),
        );
    }
    if let Some(acp) = proto_of(scope, global, "AudioContext") {
        def_ro_if_missing(scope, acp, "sinkId", cb_ac_sink_id_get, Some(wm_smi.into()));
        def_method_if_missing(
            scope,
            acp,
            "setSinkId",
            1,
            cb_ac_set_sink_id,
            Some(wm_smi.into()),
        );
    }
    if let Some(bacp) = proto_of(scope, global, "BaseAudioContext") {
        def_ro_if_missing(scope, bacp, "renderQuantumSize", cb_bac_rq_size_get, None);
        def_ro_if_missing(
            scope,
            bacp,
            "audioWorklet",
            cb_bac_worklet_get,
            Some(wm_smi.into()),
        );
    }

    // 4. ChildNode / DOM / HTMLCanvas / Path2D
    if let (Some(ep), Some(dtp), Some(helpers)) = (
        proto_of(scope, global, "Element"),
        proto_of(scope, global, "DocumentType"),
        obj_helpers(scope, global),
    ) {
        let vk = v8::String::new(scope, "value").unwrap();
        for name in ["after", "before", "remove", "replaceWith"] {
            if let Some(desc) = get_own_desc(scope, &helpers, ep, name) {
                if let Some(f) = desc
                    .get(scope, vk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let slot = alloc_patch_slot(scope, global, f.into());
                    let data = v8::Integer::new(scope, slot);
                    def_method_if_missing(
                        scope,
                        dtp,
                        name,
                        0,
                        cb_doctype_forward,
                        Some(data.into()),
                    );
                }
            }
        }
    }
    if let Some(rp) = proto_of(scope, global, "Range") {
        def_method_if_missing(scope, rp, "expand", 0, cb_range_expand, None);
    }
    let str_attrs: &[(&str, &str, &str)] = &[
        ("HTMLHtmlElement", "version", "version"),
        ("HTMLIFrameElement", "privateToken", "privatetoken"),
        ("SVGStyleElement", "media", "media"),
        ("SVGStyleElement", "title", "title"),
    ];
    for &(cn, prop, attr) in str_attrs {
        if let Some(p) = proto_of(scope, global, cn) {
            let ak = v8::String::new(scope, attr).unwrap();
            let slot = alloc_patch_slot(scope, global, ak.into());
            let data = v8::Integer::new(scope, slot);
            def_rw_if_missing(
                scope,
                p,
                prop,
                cb_attr_str_get,
                cb_attr_str_set,
                Some(data.into()),
            );
        }
    }
    if let Some(ip) = proto_of(scope, global, "HTMLIFrameElement") {
        for &(prop, attr) in &[
            ("browsingTopics", "browsingtopics"),
            ("adAuctionHeaders", "adauctionheaders"),
        ] {
            let ak = v8::String::new(scope, attr).unwrap();
            let slot = alloc_patch_slot(scope, global, ak.into());
            let data = v8::Integer::new(scope, slot);
            def_rw_if_missing(
                scope,
                ip,
                prop,
                cb_attr_bool_get,
                cb_attr_bool_set,
                Some(data.into()),
            );
        }
        def_ro_if_missing(
            scope,
            ip,
            "featurePolicy",
            cb_iframe_fp_get,
            Some(wm_smi.into()),
        );
    }
    if let Some(srp) = proto_of(scope, global, "ShadowRoot") {
        def_rw_if_missing(
            scope,
            srp,
            "referenceTarget",
            cb_sr_ref_target_get,
            cb_sr_ref_target_set,
            Some(wm_smi.into()),
        );
    }
}
