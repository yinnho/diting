//! Native Rust implementation of `tail_members.js` Part 1 (Phase D1b):
//! shared helpers, event handlers, legacy constants, AudioNode/AudioContext,
//! and ChildNode/DOM/ShadowRoot faces.

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot as raw_alloc_patch_slot, define_accessor as raw_define_accessor,
    make_native_fn, read_patch_slot as raw_read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, has_own};
use super::tail_media_css::def_slot_lazy;
use super::v8_util::{ctx_obj, read_slot_arr, read_slot_obj, rejected_promise};
use super::value_families::{
    define_method_on as raw_define_method_on, is_instance_of_global,
    require_args as raw_require_args,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute};

pub(crate) fn tail_dom_canvas_external_refs() -> [RawCb; 11] {
    [
        cb_bag_get,
        cb_bag_set,
        cb_noop,
        cb_an_get,
        cb_an_set,
        cb_ac_set_sink_id,
        cb_ac_sink_dispatch,
        cb_doctype_forward,
        cb_attr_get,
        cb_attr_set,
        cb_tail_const_get,
    ]
}

// ---------------------------------------------------------------------------
// Shared callback macro & helpers reused across all `tail_*.rs` & `webidl/`
// ---------------------------------------------------------------------------

macro_rules! cb_enter {
    ($info:ident => $scope:ident, $args:ident) => {
        let $info = unsafe { &*$info };
        let _p = $info.get_parts();
        let $args = v8::FunctionCallbackArguments::from_function_callback_info_parts($info, &_p);
        v8::callback_scope!(unsafe $scope, $info);
    };
    ($info:ident => $scope:ident, $args:ident, $rv:ident) => {
        let $info = unsafe { &*$info };
        let _p = $info.get_parts();
        let $args = v8::FunctionCallbackArguments::from_function_callback_info_parts($info, &_p);
        v8::callback_scope!(unsafe $scope, $info);
        let mut $rv = v8::ReturnValue::from_function_callback_info($info);
    };
    ($info:ident => $scope:ident, $args:ident, $rv:ident, $global:ident) => {
        let $info = unsafe { &*$info };
        let _p = $info.get_parts();
        let $args = v8::FunctionCallbackArguments::from_function_callback_info_parts($info, &_p);
        v8::callback_scope!(unsafe $scope, $info);
        let mut $rv = v8::ReturnValue::from_function_callback_info($info);
        let $global = $scope.get_current_context().global($scope);
    };
}
pub(super) use cb_enter;

pub(super) use super::v8_util::new_wm;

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
    raw_require_args(
        scope,
        args.length(),
        need,
        &format!("Failed to execute '{method}' on '{iface}'"),
    )
}

#[inline]
pub(super) fn as_obj(v: Local<'_, v8::Value>) -> Option<Local<'_, v8::Object>> {
    Local::<v8::Object>::try_from(v).ok()
}

#[inline]
pub(super) fn get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, obj, name).and_then(as_obj)
}

#[inline]
pub(super) fn wm_get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, key).and_then(as_obj)
}

#[inline]
pub(super) fn get_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop(scope, obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

#[inline]
pub(super) fn new_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    call_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Object>> {
    get_fn(scope, global, name)?.new_instance(scope, call_args)
}

#[inline]
pub(super) fn check_brand(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
    cn: &str,
) -> bool {
    if is_instance_of_global(scope, global, val, cn) {
        return true;
    }
    illegal(scope);
    false
}

fn obj_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let oc = get_obj(scope, global, "Object")?;
    call_method(scope, oc, "create", &[arg]).and_then(as_obj)
}

pub(super) fn obj_create_null<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Object>> {
    let nv = v8::null(scope);
    obj_create(scope, nv.into())
}

pub(super) fn obj_create_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    obj_create(scope, proto.into())
}

pub(super) fn proto_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    cn: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_fn(scope, global, cn)?;
    get_obj(scope, ctor.into(), "prototype")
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
    if let Some(o) = wm_get_obj(scope, wm, this) {
        return Some(o);
    }
    let bag = v8::Object::new(scope);
    let (h, v) = (obj_create_null(scope)?, obj_create_null(scope)?);
    set_prop(scope, bag, "h", h.into());
    set_prop(scope, bag, "v", v.into());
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
    get_obj(scope, bag, sub)
}

pub(super) fn def_ro_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    get_cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if !has_own(scope, proto, name) {
        let nk: Local<Name> = v8_str(scope, name).into();
        if let Some(g) = make_native_fn(scope, get_cb, &format!("get {name}"), 0, data) {
            define_accessor(scope, proto, nk, Some(g), None);
        }
    }
}

pub(super) fn def_rw_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if !has_own(scope, proto, name) {
        let nk: Local<Name> = v8_str(scope, name).into();
        if let (Some(g), Some(s)) = (
            make_native_fn(scope, get_cb, &format!("get {name}"), 0, data),
            make_native_fn(scope, set_cb, &format!("set {name}"), 1, data),
        ) {
            define_accessor(scope, proto, nk, Some(g), Some(s));
        }
    }
}

pub(super) fn def_method_if_missing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if !has_own(scope, proto, name) {
        define_method_on(scope, proto, name, cb, len, data);
    }
}

pub(super) fn def_ro_i32(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    cb: RawCb,
    tag: i32,
) {
    let d = v8::Integer::new(scope, tag);
    def_ro_if_missing(scope, proto, name, cb, Some(d.into()));
}

pub(super) fn def_m_i32(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    tag: i32,
) {
    let d = v8::Integer::new(scope, tag);
    def_method_if_missing(scope, proto, name, len, cb, Some(d.into()));
}

fn take_cfg_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    name: &str,
) -> Option<(Local<'s, Name>, Local<'s, v8::Object>)> {
    let desc = get_own_desc(scope, h, proto, name)?;
    if !get_prop(scope, desc, "configurable").is_some_and(|v| v.boolean_value(scope)) {
        return None;
    }
    let ks: Local<Name> = v8_str(scope, name).into();
    let _ = proto.delete(scope, ks.into());
    Some((ks, desc))
}

fn redef_prop(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    ks: Local<Name>,
    desc: Local<v8::Object>,
) {
    let _ = h.def.call(
        scope,
        h.object.into(),
        &[proto.into(), ks.into(), desc.into()],
    );
}

fn own_prop_names(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
) -> Option<Vec<String>> {
    let arr =
        Local::<v8::Array>::try_from(h.gopn.call(scope, h.object.into(), &[proto.into()])?).ok()?;
    Some(
        (0..arr.length())
            .filter_map(|i| {
                arr.get_index(scope, i)
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .collect(),
    )
}

pub(super) fn seat_proto_order(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    want: &[&str],
) {
    let global = scope.get_current_context().global(scope);
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(names) = own_prop_names(scope, &h, proto) else {
        return;
    };
    let mut seq: Vec<String> = want
        .iter()
        .filter(|&&w| names.iter().any(|n| n == w))
        .map(|&w| w.to_string())
        .collect();
    seq.extend(
        names
            .iter()
            .filter(|n| !want.contains(&n.as_str()))
            .cloned(),
    );
    if seq != names {
        let saved: Vec<_> = seq
            .iter()
            .filter_map(|k| take_cfg_prop(scope, &h, proto, k))
            .collect();
        for (ks, desc) in saved {
            redef_prop(scope, &h, proto, ks, desc);
        }
    }
}

pub(super) fn seat_proto_str(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    spec: &str,
) {
    let want: Vec<&str> = spec.split_whitespace().collect();
    seat_proto_order(scope, proto, &want);
}

pub(super) fn seat_after(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    anchor: &str,
    prop: &str,
) {
    let global = scope.get_current_context().global(scope);
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(names) = own_prop_names(scope, &h, proto) else {
        return;
    };
    let Some(at) = names.iter().position(|n| n == anchor) else {
        return;
    };
    if names.get(at + 1).map(String::as_str) == Some(prop) {
        return;
    }
    let tail: Vec<_> = names[at + 1..]
        .iter()
        .filter(|n| n.as_str() != prop)
        .filter_map(|n| take_cfg_prop(scope, &h, proto, n))
        .collect();
    if let Some((pk, mine)) = take_cfg_prop(scope, &h, proto, prop) {
        redef_prop(scope, &h, proto, pk, mine);
    }
    for (ks, desc) in tail {
        redef_prop(scope, &h, proto, ks, desc);
    }
}

pub(super) fn seat_ctor_last(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
) {
    if let Some(h) = obj_helpers(scope, global) {
        if let Some((ck, cdesc)) = take_cfg_prop(scope, &h, proto, "constructor") {
            redef_prop(scope, &h, proto, ck, cdesc);
        }
    }
}

pub(super) fn ensure_to_string_tag(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
) {
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    if proto.has_own_property(scope, tag_sym.into()) != Some(true) {
        let tv = v8_str(scope, name);
        let _ = proto.define_own_property(
            scope,
            tag_sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
    }
}

pub(super) fn install_ctor_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    name: &str,
    ctor: Local<v8::Function>,
    proto: Local<v8::Object>,
    super_ctor: Local<v8::Function>,
) {
    let (ck, pk, gk) = (
        v8_str(scope, "constructor"),
        v8_str(scope, "prototype"),
        v8_str(scope, name),
    );
    let _ = proto.define_own_property(scope, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let _ = ctor.set_prototype(scope, super_ctor.into());
    ensure_to_string_tag(scope, proto, name);
    let _ = global.define_own_property(scope, gk.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
}

pub(super) fn to_number_or_fail(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<v8::Value>,
    err_prefix: &str,
) -> Option<f64> {
    if val.is_symbol() {
        fail(
            scope,
            &format!("{err_prefix}: Cannot convert a Symbol value to a number"),
        );
        return None;
    }
    let parsed: Result<f64, String> = {
        v8::tc_scope!(let tc, scope);
        match val.number_value(tc) {
            Some(n) => Ok(n),
            None => {
                let msg = tc
                    .exception()
                    .and_then(as_obj)
                    .and_then(|o| get_prop(tc, o, "message").map(|m| m.to_rust_string_lossy(tc)))
                    .unwrap_or_default();
                tc.reset();
                Err(msg)
            }
        }
    };
    parsed
        .map_err(|msg| fail(scope, &format!("{err_prefix}: {msg}")))
        .ok()
}

pub(super) fn reject_type_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let ms = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, ms);
    rejected_promise(scope, err)
}

pub(super) fn alloc_tuple_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    items: &[Local<v8::Value>],
) -> i32 {
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, &v) in items.iter().enumerate() {
        arr.set_index(scope, i as u32, v);
    }
    alloc_patch_slot(scope, global, arr.into())
}

pub(super) fn alloc_pair_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    a: Local<v8::Value>,
    b: Local<v8::Value>,
) -> i32 {
    alloc_tuple_slot(scope, global, &[a, b])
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
    let nv: Local<v8::Value> = v8::null(scope).into();
    for &t in types {
        let tk = v8_str(scope, t);
        let slot = alloc_tuple_slot(scope, global, &[wm.into(), tk.into(), nv]);
        let data = v8::Integer::new(scope, slot << 1);
        def_rw_if_missing(
            scope,
            proto,
            &format!("on{t}"),
            cb_bag_get,
            cb_bag_set,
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
    def_ro_i32(scope, proto, name, cb_tail_const_get, slot << 1);
}

pub(super) fn def_ro_const_unchecked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
    name: &str,
    val: Local<v8::Value>,
) {
    let slot = alloc_patch_slot(scope, global, val);
    def_ro_i32(scope, target, name, cb_tail_const_get, (slot << 1) | 1);
}

pub(super) fn def_method_const(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    len: i32,
    val: Local<v8::Value>,
) {
    let slot = alloc_patch_slot(scope, global, val);
    def_m_i32(scope, proto, name, len, cb_tail_const_get, slot << 1);
}

pub(super) fn def_attr_rw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    prop: &str,
    attr: &str,
    mode: i32,
) {
    let ak = v8_str(scope, attr);
    let slot = alloc_patch_slot(scope, global, ak.into());
    let data = v8::Integer::new(scope, (slot << 2) | (mode & 3));
    def_rw_if_missing(
        scope,
        proto,
        prop,
        cb_attr_get,
        cb_attr_set,
        Some(data.into()),
    );
}

// ---------------------------------------------------------------------------
// Generic & Domain Callbacks
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_noop(_info: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_tail_const_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 || ((packed & 1) == 0 && !check_obj(scope, args.this().into())) {
        return;
    }
    if let Some(v) = read_patch_slot(scope, global, packed >> 1) {
        rv.set(v);
    }
}

// Unified bag getter/setter. Data = (cfg_slot << 1) | is_vbag, cfg = [wm, key, default]:
//   is_vbag == 0 -> event-handler "h" sub-bag (getter returns fn|null; setter stores fn|null)
//   is_vbag == 1 -> value "v" sub-bag (getter returns val|def; setter = ShadowRoot.referenceTarget)
unsafe extern "C" fn cb_bag_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 || !check_obj(scope, this.into()) {
        return;
    }
    let Some(cfg) = read_slot_arr(scope, global, packed >> 1) else {
        return;
    };
    let (Some(wm), Some(key), Some(def)) = (
        ctx_obj(scope, cfg, 0),
        cfg.get_index(scope, 1),
        cfg.get_index(scope, 2),
    ) else {
        return;
    };
    let sub = if (packed & 1) != 0 { "v" } else { "h" };
    let val = bag_sub(scope, wm, this.into(), sub)
        .and_then(|b| b.get(scope, key))
        .filter(|v| !v.is_undefined())
        .unwrap_or(def);
    rv.set(val);
}

unsafe extern "C" fn cb_bag_set(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 || !check_obj(scope, this.into()) {
        return;
    }
    let is_rt = (packed & 1) != 0;
    let v = args.get(0);
    if is_rt && v.is_symbol() {
        fail(
            scope,
            "Failed to set the 'referenceTarget' property on 'ShadowRoot': Cannot convert a Symbol value to a string",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(cfg) = read_slot_arr(scope, global, packed >> 1) else {
        return;
    };
    let (Some(wm), Some(key)) = (ctx_obj(scope, cfg, 0), cfg.get_index(scope, 1)) else {
        return;
    };
    if let Some(bag) = bag_sub(scope, wm, this.into(), if is_rt { "v" } else { "h" }) {
        let stored: Local<v8::Value> = if is_rt {
            if v.is_null_or_undefined() {
                v8::null(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            }
        } else if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        bag.set(scope, key, stored);
    }
}

fn need_an_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    if let Some(o) =
        get_obj(scope, global, "__diting_anState").and_then(|wm| wm_get_obj(scope, wm, this.into()))
    {
        return Some(o);
    }
    illegal(scope);
    None
}

const AN_GET_PROPS: [&str; 6] = [
    "context",
    "numberOfInputs",
    "numberOfOutputs",
    "channelCount",
    "channelCountMode",
    "channelInterpretation",
];

// Data: 0..=5 AudioNode getters, 6 AudioNode.connect, 7 Range.expand
unsafe extern "C" fn cb_an_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    match idx {
        6 => {
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "AudioNode",
                "connect",
            ) {
                return;
            }
            if let Some(res) = get_fn(scope, global, "__diting_anConnect")
                .and_then(|f| f.call(scope, this.into(), &[args.get(0)]))
            {
                rv.set(res);
            }
        }
        7 => {
            if check_obj(scope, this.into()) && !args.get(0).is_undefined() {
                let _ = args.get(0).to_string(scope);
            }
        }
        0..=5 => {
            if !check_obj(scope, this.into()) {
                return;
            }
            if let Some(v) = need_an_state(scope, this)
                .and_then(|s| get_prop(scope, s, AN_GET_PROPS[idx as usize]))
            {
                rv.set(v);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_an_set(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(s) = need_an_state(scope, this) else {
        return;
    };
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    match idx {
        3 => {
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
            let nv = v8::Integer::new_from_unsigned(scope, n);
            set_prop(scope, s, "channelCount", nv.into());
        }
        4 | 5 => {
            let Some(xs) = args.get(0).to_string(scope) else {
                return;
            };
            let x = xs.to_rust_string_lossy(scope);
            let ok = if idx == 4 {
                matches!(x.as_str(), "max" | "clamped-max" | "explicit")
            } else {
                matches!(x.as_str(), "speakers" | "discrete")
            };
            if ok {
                set_prop(scope, s, AN_GET_PROPS[idx as usize], xs.into());
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ac_sink_dispatch(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let Some(target) = as_obj(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let (Some(ec), Some(df)) = (
        get_fn(scope, global, "Event"),
        get_fn(scope, target, "dispatchEvent"),
    ) {
        v8::tc_scope!(let tc, scope);
        let sk = v8_str(tc, "sinkchange");
        if let Some(ev) = ec.new_instance(tc, &[sk.into()]) {
            let _ = df.call(tc, target.into(), &[ev.into()]);
        }
    }
}

unsafe extern "C" fn cb_ac_set_sink_id(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if this.is_null() || (!this.is_object() && !this.is_function()) {
        if let Some(p) = reject_type_err(scope, "Illegal invocation") {
            rv.set(p);
        }
        return;
    }
    if args.length() < 1 {
        if let Some(p) = reject_type_err(
            scope,
            "Failed to execute 'setSinkId' on 'AudioContext': 1 argument required, but only 0 present.",
        ) {
            rv.set(p);
        }
        return;
    }
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(vbag) =
        read_slot_obj(scope, global, idx).and_then(|wm| bag_sub(scope, wm, this.into(), "v"))
    {
        let id = args.get(0);
        let next: Local<v8::Value> = if let Some(id_obj) = as_obj(id) {
            let tv = get_prop(scope, id_obj, "type")
                .and_then(|v| v.to_string(scope))
                .unwrap_or_else(|| v8_str(scope, "undefined"));
            let o = v8::Object::new(scope);
            set_prop(scope, o, "type", tv.into());
            o.into()
        } else {
            let Some(s) = id.to_string(scope) else {
                return;
            };
            s.into()
        };
        let prev = get_prop(scope, vbag, "sinkId")
            .filter(|v| !v.is_undefined())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let prev_j = v8::json::stringify(scope, prev)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let next_j = v8::json::stringify(scope, next)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        set_prop(scope, vbag, "sinkId", next);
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
    }
    let u = v8::undefined(scope);
    resolver.resolve(scope, u.into());
    rv.set(promise.into());
}

unsafe extern "C" fn cb_doctype_forward(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    if !check_obj(scope, this.into()) {
        return;
    }
    if let Some(f) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let call_args: Vec<_> = (0..args.length()).map(|i| args.get(i)).collect();
        if let Some(res) = f.call(scope, this.into(), &call_args) {
            rv.set(res);
        }
    }
}

// Reflected DOM attribute getter/setter. Data = (attr_slot << 2) | mode:
// 0 = string attribute (null -> ""), 1 = boolean attribute, 2 = canvas content enum
unsafe extern "C" fn cb_attr_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 || !check_obj(scope, this.into()) {
        return;
    }
    let Some(attr) = read_patch_slot(scope, global, packed >> 2) else {
        return;
    };
    match packed & 3 {
        0 => {
            if let Some(v) = call_method(scope, this, "getAttribute", &[attr]) {
                rv.set(if v.is_null() {
                    v8::String::empty(scope).into()
                } else {
                    v
                });
            }
        }
        1 => {
            if let Some(v) = call_method(scope, this, "hasAttribute", &[attr]) {
                rv.set(v);
            }
        }
        2 => {
            let ok = call_method(scope, this, "getAttribute", &[attr]).is_some_and(|v| {
                !v.is_null_or_undefined()
                    && v.to_rust_string_lossy(scope)
                        .eq_ignore_ascii_case("drawable")
            });
            rv.set(v8_str(scope, if ok { "drawable" } else { "fallback" }).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_attr_set(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 || !check_obj(scope, this.into()) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(attr) = read_patch_slot(scope, global, packed >> 2) else {
        return;
    };
    if (packed & 3) == 1 {
        if args.get(0).boolean_value(scope) {
            let empty = v8::String::empty(scope);
            let _ = call_method(scope, this, "setAttribute", &[attr, empty.into()]);
        } else {
            let _ = call_method(scope, this, "removeAttribute", &[attr]);
        }
    } else if let Some(sv) = args.get(0).to_string(scope) {
        let _ = call_method(scope, this, "setAttribute", &[attr, sv.into()]);
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

const HANDLER_SPECS: &[(&str, &str)] = &[
    (
        "BatteryManager",
        "chargingchange chargingtimechange dischargingtimechange levelchange",
    ),
    ("MediaStream", "addtrack removetrack active inactive"),
    ("OffscreenCanvas", "contextlost contextrestored"),
    ("Performance", "resourcetimingbufferfull"),
    ("RTCDtlsTransport", "statechange error"),
    ("RTCSctpTransport", "statechange"),
    (
        "ServiceWorkerContainer",
        "controllerchange message messageerror",
    ),
    ("SharedWorker", "error"),
    ("TextTrackCue", "enter exit"),
    ("VisualViewport", "resize scroll scrollend"),
    ("AudioContext", "sinkchange"),
    ("MediaSource", "sourceopen sourceended sourceclose"),
];

type ConstGroup = (&'static str, &'static [(&'static str, i32)], bool);

const CONST_SPECS: &[ConstGroup] = &[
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

pub(super) fn install_tail_dom_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());

    for &(cn, spec) in HANDLER_SPECS {
        let types: Vec<&str> = spec.split_whitespace().collect();
        install_on_handlers(scope, global, wm, cn, &types);
    }

    for &(cn, entries, ctor_cfg) in CONST_SPECS {
        let (p, c) = (proto_of(scope, global, cn), get_fn(scope, global, cn));
        for &(name, val) in entries {
            let nk: Local<Name> = v8_str(scope, name).into();
            let nv = v8::Integer::new(scope, val);
            if let Some(proto) = p {
                if !has_own(scope, proto, name) {
                    let _ = proto.define_own_property(
                        scope,
                        nk,
                        nv.into(),
                        PropertyAttribute::READ_ONLY,
                    );
                }
            }
            if let Some(ctor) = c {
                let co: Local<v8::Object> = ctor.into();
                if !has_own(scope, co, name) {
                    let attrs = if ctor_cfg {
                        PropertyAttribute::READ_ONLY
                    } else {
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE
                    };
                    let _ = co.define_own_property(scope, nk, nv.into(), attrs);
                }
            }
        }
    }

    if let Some(anp) = proto_of(scope, global, "AudioNode") {
        if get_prop(scope, global, "__diting_anConnect").is_some_and(|v| v.is_function()) {
            let d6 = v8::Integer::new(scope, 6);
            define_method_on(scope, anp, "connect", cb_an_get, 1, Some(d6.into()));
            super::finalize_ladders::mark_proto_self_arity(
                scope,
                anp,
                "AudioNode",
                "connect",
                1,
                false,
            );
            define_method_on(scope, anp, "disconnect", cb_noop, 0, None);
        }
        for (i, &name) in AN_GET_PROPS.iter().enumerate() {
            if i < 3 {
                def_ro_i32(scope, anp, name, cb_an_get, i as i32);
            } else {
                let d = v8::Integer::new(scope, i as i32);
                def_rw_if_missing(scope, anp, name, cb_an_get, cb_an_set, Some(d.into()));
            }
        }
    }
    if let Some(acp) = proto_of(scope, global, "AudioContext") {
        let sk = v8_str(scope, "sinkId");
        let empty = v8::String::empty(scope);
        let slot = alloc_tuple_slot(scope, global, &[wm.into(), sk.into(), empty.into()]);
        def_ro_i32(scope, acp, "sinkId", cb_bag_get, (slot << 1) | 1);
        def_m_i32(scope, acp, "setSinkId", 1, cb_ac_set_sink_id, wm_slot);
    }
    if let Some(bacp) = proto_of(scope, global, "BaseAudioContext") {
        let v128 = v8::Integer::new(scope, 128);
        install_ro_const(scope, global, bacp, "renderQuantumSize", v128.into());
        def_slot_lazy(scope, bacp, "audioWorklet", wm_slot, 8);
    }

    if let (Some(ep), Some(dtp), Some(helpers)) = (
        proto_of(scope, global, "Element"),
        proto_of(scope, global, "DocumentType"),
        obj_helpers(scope, global),
    ) {
        for name in ["after", "before", "remove", "replaceWith"] {
            if let Some(f) =
                get_own_desc(scope, &helpers, ep, name).and_then(|d| get_fn(scope, d, "value"))
            {
                let slot = alloc_patch_slot(scope, global, f.into());
                def_m_i32(scope, dtp, name, 0, cb_doctype_forward, slot);
            }
        }
    }
    if let Some(rp) = proto_of(scope, global, "Range") {
        def_m_i32(scope, rp, "expand", 0, cb_an_get, 7);
    }
    for &(cn, prop, attr, mode) in &[
        ("HTMLHtmlElement", "version", "version", 0),
        ("HTMLIFrameElement", "privateToken", "privatetoken", 0),
        ("SVGStyleElement", "media", "media", 0),
        ("SVGStyleElement", "title", "title", 0),
        ("HTMLIFrameElement", "browsingTopics", "browsingtopics", 1),
        (
            "HTMLIFrameElement",
            "adAuctionHeaders",
            "adauctionheaders",
            1,
        ),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_attr_rw(scope, global, p, prop, attr, mode);
        }
    }
    if let Some(ip) = proto_of(scope, global, "HTMLIFrameElement") {
        def_slot_lazy(scope, ip, "featurePolicy", wm_slot, 9);
    }
    if let Some(srp) = proto_of(scope, global, "ShadowRoot") {
        let rk = v8_str(scope, "rt");
        let nv = v8::null(scope);
        let slot = alloc_tuple_slot(scope, global, &[wm.into(), rk.into(), nv.into()]);
        let d = v8::Integer::new(scope, (slot << 1) | 1);
        def_rw_if_missing(
            scope,
            srp,
            "referenceTarget",
            cb_bag_get,
            cb_bag_set,
            Some(d.into()),
        );
    }
}
