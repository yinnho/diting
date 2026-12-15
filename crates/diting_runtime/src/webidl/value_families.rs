//! Native WebIDL value, list, and record interface families (Phase C2).
//!
//! Replaces 17 `platform/` JS modules (7 `.gen.js` + 10 `.impl.js`):
//! - List/record faces: `DOMRectList`, `StyleSheetList`, `MutationRecord`
//! - Simple values: `InputDeviceCapabilities`, `CSSKeywordValue`,
//!   `SpeechRecognitionPhrase`, `TextFormat`
//! - Rich values: `CSSUnitValue`, `RTCIceCandidate`, `VTTCue`
//!
//! All callbacks obey the V8 152 snapshot invariant: `CallHandlerInfo::data`
//! carries only Smi indices (into `globalThis.__diting_patch_slots`) or small
//! Smi tags, and all non-constructor functions use `ConstructorBehavior::Throw`.

use super::convert::{
    boolean, dom_string, double, enum_str, fail, float, illegal_invocation, throw_dom_exception,
    unsigned_long, usv_string,
};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn value_family_external_refs() -> [RawCb; 16] {
    [
        cb_list_illegal_ctor,
        cb_list_len_get,
        cb_list_item,
        cb_list_make,
        cb_mutrec_make,
        cb_wm_array_get,
        cb_wm_has_fn,
        cb_inputdevice_ctor,
        cb_csskeyword_ctor,
        cb_csskeyword_get,
        cb_csskeyword_set,
        cb_phrase_ctor,
        cb_textformat_ctor,
        cb_cssunit_ctor,
        cb_cssunit_get,
        cb_cssunit_set,
    ]
}

// ---------------------------------------------------------------------------
// Shared install / callback helpers
// ---------------------------------------------------------------------------

pub(super) fn push_hide_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    name: &str,
) {
    let hk = v8::String::new(scope, "__diting_hide_list").unwrap();
    let Some(arr) = global
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pk = v8::String::new(scope, "push").unwrap();
    let Some(push_fn) = arr
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ns: Local<v8::Value> = v8::String::new(scope, name).unwrap().into();
    let _ = push_fn.call(scope, arr.into(), &[ns]);
}

fn ensure_tom_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "__ditingTOM").unwrap();
    if let Some(existing) = global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let wm = new_weak_map(scope, global)?;
    let _ = global.define_own_property(scope, k.into(), wm.into(), PropertyAttribute::DONT_ENUM);
    Some(wm)
}

pub(super) fn require_new(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments,
    ctx: &str,
) -> bool {
    if args.is_construct_call() {
        return true;
    }
    fail(
        scope,
        "Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        Some(ctx),
    );
    false
}

pub(super) fn require_args(
    scope: &mut v8::PinScope<'_, '_>,
    got: i32,
    need: i32,
    ctx: &str,
) -> bool {
    if got >= need {
        return true;
    }
    let plural = if need == 1 { "" } else { "s" };
    fail(
        scope,
        &format!("{need} argument{plural} required, but only {got} present."),
        Some(ctx),
    );
    false
}

/// Optional WebIDL dictionary parameter: `undefined`/`null` -> `Some(None)`,
/// object/function -> `Some(Some(obj))`, primitive -> throws TypeError (`None`).
pub(super) fn parse_optional_dict<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    dict_name: &str,
    ctx: &str,
) -> Option<Option<Local<'s, v8::Object>>> {
    if v.is_undefined() || v.is_null() {
        return Some(None);
    }
    if v.is_object() || v.is_function() {
        return Some(Local::<v8::Object>::try_from(v).ok());
    }
    fail(
        scope,
        &format!("The provided value is not of type '{dict_name}'."),
        Some(ctx),
    );
    None
}

pub(super) fn build_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    length: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let name_s = v8::String::new(scope, name).unwrap();
    let mut b = v8::FunctionTemplate::builder_raw(cb).length(length);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tmpl = b.build(scope);
    tmpl.set_class_name(name_s);
    tmpl.read_only_prototype();
    let ctor_fn = tmpl.get_function(scope)?;
    ctor_fn.set_name(name_s);
    let ctor_obj: Local<v8::Object> = ctor_fn.into();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let proto = Local::<v8::Object>::try_from(ctor_obj.get(scope, pk.into())?).ok()?;
    // Remove default `constructor` first so `seal_iface` appends it after all
    // members in Chrome's own order.
    let ck = v8::String::new(scope, "constructor").unwrap();
    let _ = proto.delete(scope, ck.into());
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let _ = proto.define_own_property(
        scope,
        tag_sym,
        name_s.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let _ = global.define_own_property(
        scope,
        name_s.into(),
        ctor_obj.into(),
        PropertyAttribute::DONT_ENUM,
    );
    Some((ctor_obj, proto))
}

pub(super) fn seal_iface(
    scope: &mut v8::PinScope<'_, '_>,
    ctor_obj: Local<v8::Object>,
    proto: Local<v8::Object>,
) {
    let ck = v8::String::new(scope, "constructor").unwrap();
    let _ = proto.define_own_property(
        scope,
        ck.into(),
        ctor_obj.into(),
        PropertyAttribute::DONT_ENUM,
    );
}

pub(super) fn seal_iface_ro(
    scope: &mut v8::PinScope<'_, '_>,
    ctor_obj: Local<v8::Object>,
    proto: Local<v8::Object>,
) {
    let pk = v8::String::new(scope, "prototype").unwrap();
    let _ = ctor_obj.define_own_property(
        scope,
        pk.into(),
        proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    seal_iface(scope, ctor_obj, proto);
}

pub(super) fn define_method_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if let Some(f) = make_native_fn(scope, cb, name, len, data) {
        let k = v8::String::new(scope, name).unwrap();
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
    }
}

pub(super) fn define_wm_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    wm: Local<v8::Object>,
    name: &str,
    idx: i32,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, wm.into());
    pair.set_index(scope, 1, v8::Integer::new(scope, idx).into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    let gname = format!("get {name}");
    if let Some(gf) = make_native_fn(scope, cb_wm_array_get, &gname, 0, Some(slot)) {
        let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, h, proto, fk, Some(gf), None, true, true);
    }
}

pub(super) fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj = v8::Object::new(scope);
    obj.set_prototype(scope, proto.into())?;
    Some(obj)
}

pub(super) use super::blob_form_d1e::call_method;

pub(super) fn build_sub_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    length: i32,
    parent_name: &str,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let (parent_ctor, parent_proto) = super::finalize::get_proto(scope, global, parent_name)?;
    let (ctor_obj, proto) = build_iface(scope, global, name, length, cb, data)?;
    let _ = ctor_obj.set_prototype(scope, parent_ctor.into());
    let _ = proto.set_prototype(scope, parent_proto.into());
    Some((ctor_obj, proto))
}

pub(super) fn reflect_construct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    parent_name: &str,
    ctor_args: &[Local<'_, v8::Value>],
    new_target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pk = v8::String::new(scope, parent_name).unwrap();
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let ck = v8::String::new(scope, "construct").unwrap();
    let parent_ctor = Local::<v8::Function>::try_from(global.get(scope, pk.into())?).ok()?;
    let reflect = Local::<v8::Object>::try_from(global.get(scope, rk.into())?).ok()?;
    let construct_fn = Local::<v8::Function>::try_from(reflect.get(scope, ck.into())?).ok()?;
    let arr = v8::Array::new(scope, ctor_args.len() as i32);
    for (i, &a) in ctor_args.iter().enumerate() {
        arr.set_index(scope, i as u32, a);
    }
    construct_fn.call(
        scope,
        reflect.into(),
        &[parent_ctor.into(), arr.into(), new_target],
    )
}

pub(super) fn is_instance_of_global(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
    ctor_name: &str,
) -> bool {
    let Ok(raw_obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some(obj) = super::dispatch::unwrap_platform_proxy(scope, raw_obj) else {
        return false;
    };
    let Some((_, target_proto)) = super::finalize::get_proto(scope, global, ctor_name) else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    while let Some(p) = cur {
        if p.strict_equals(target_proto.into()) {
            return true;
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    false
}

// ---------------------------------------------------------------------------
// Generic WeakMap array getter & brand predicate
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_wm_array_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(vals) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(val) = vals.get_index(scope, idx) {
        rv.set(val);
    }
}

unsafe extern "C" fn cb_wm_has_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let target = args.get(0);
    if !target.is_object() || target.is_null() || target.is_function() {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let found = wm_get(scope, wm, target)
        .map(|v| !v.is_undefined())
        .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, found).into());
}

// ---------------------------------------------------------------------------
// Group A: DOMRectList, StyleSheetList, MutationRecord
// ---------------------------------------------------------------------------

const ILLEGAL_CTOR_NAMES: &[&str] = &["DOMRectList", "StyleSheetList", "MutationRecord"];

unsafe extern "C" fn cb_list_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = ILLEGAL_CTOR_NAMES.get(idx).copied().unwrap_or("Object");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
}

unsafe extern "C" fn cb_list_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(val) = wm_get(scope, wm, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    if val.is_undefined() {
        illegal_invocation(scope);
        return;
    }
    rv.set(val);
}

unsafe extern "C" fn cb_list_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let iface = ILLEGAL_CTOR_NAMES.get(idx).copied().unwrap_or("List");
    let Some(n_val) = wm_get(scope, wm, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    if n_val.is_undefined() {
        illegal_invocation(scope);
        return;
    }
    let n = n_val.uint32_value(scope).unwrap_or(0);
    let ctx = format!("Failed to execute 'item' on '{iface}'");
    if !require_args(scope, args.length(), 1, &ctx) {
        return;
    }
    let Some(k_f) = unsigned_long(scope, args.get(0), &ctx) else {
        return;
    };
    let k = k_f as u32;
    if k < n {
        if let Some(el) = args.this().get_index(scope, k) {
            rv.set(el);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_list_make(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(proto), Some(wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(out) = object_create(scope, proto) else {
        return;
    };
    let mut len = 0u32;
    if let Ok(items) = Local::<v8::Object>::try_from(args.get(0)) {
        let lk = v8::String::new(scope, "length").unwrap();
        len = items
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(item) = items.get_index(scope, i) {
                out.set_index(scope, i, item);
            }
        }
    }
    let len_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, len).into();
    wm_set(scope, wm, out.into(), len_v);
    rv.set(out.into());
}

const MUTATION_RECORD_FIELDS: &[&str] = &[
    "type",
    "target",
    "addedNodes",
    "removedNodes",
    "previousSibling",
    "nextSibling",
    "attributeName",
    "attributeNamespace",
    "oldValue",
];

unsafe extern "C" fn cb_mutrec_make(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(proto), Some(wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(out) = object_create(scope, proto) else {
        return;
    };
    let src = Local::<v8::Object>::try_from(args.get(0)).ok();
    let vals = v8::Array::new(scope, MUTATION_RECORD_FIELDS.len() as i32);
    for (i, &field) in MUTATION_RECORD_FIELDS.iter().enumerate() {
        let val: Local<v8::Value> = if let Some(s) = src {
            let k = v8::String::new(scope, field).unwrap();
            let got = s.get(scope, k.into());
            if field == "attributeNamespace" {
                got.filter(|v| !v.is_undefined())
                    .unwrap_or_else(|| v8::null(scope).into())
            } else {
                got.unwrap_or_else(|| v8::undefined(scope).into())
            }
        } else if field == "attributeNamespace" {
            v8::null(scope).into()
        } else {
            v8::undefined(scope).into()
        };
        vals.set_index(scope, i as u32, val);
    }
    wm_set(scope, wm, out.into(), vals.into());
    rv.set(out.into());
}

fn install_indexed_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    tag: i32,
    name: &str,
    factory_name: &str,
) {
    let Some(wm) = new_weak_map(scope, global) else {
        return;
    };
    let tag_v: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    let Some((ctor_obj, proto)) =
        build_iface(scope, global, name, 0, cb_list_illegal_ctor, Some(tag_v))
    else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    if let Some(gf) = make_native_fn(scope, cb_list_len_get, "get length", 0, Some(wm_slot)) {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, h, proto, lk, Some(gf), None, true, true);
    }
    let item_data = v8::Array::new(scope, 2);
    item_data.set_index(scope, 0, wm.into());
    item_data.set_index(scope, 1, v8::Integer::new(scope, tag).into());
    let item_slot = alloc_patch_slot(scope, global, item_data.into());
    define_method_on(scope, proto, "item", 1, cb_list_item, Some(item_slot));

    let ak = v8::String::new(scope, "Array").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let vk = v8::String::new(scope, "values").unwrap();
    if let Some(arr_values) = global
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, vk.into()))
    {
        let iter_sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ =
            proto.define_own_property(scope, iter_sym, arr_values, PropertyAttribute::DONT_ENUM);
    }
    seal_iface(scope, ctor_obj, proto);

    let mk_data = v8::Array::new(scope, 2);
    mk_data.set_index(scope, 0, proto.into());
    mk_data.set_index(scope, 1, wm.into());
    let mk_slot = alloc_patch_slot(scope, global, mk_data.into());
    if let Some(mk_fn) = make_native_fn(scope, cb_list_make, factory_name, 1, Some(mk_slot)) {
        let fk = v8::String::new(scope, factory_name).unwrap();
        let _ = global.define_own_property(
            scope,
            fk.into(),
            mk_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
        push_hide_list(scope, global, factory_name);
    }
}

fn install_mutation_record(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
) {
    let Some(wm) = new_weak_map(scope, global) else {
        return;
    };
    let tag_v: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let Some((ctor_obj, proto)) = build_iface(
        scope,
        global,
        "MutationRecord",
        0,
        cb_list_illegal_ctor,
        Some(tag_v),
    ) else {
        return;
    };
    for (i, &field) in MUTATION_RECORD_FIELDS.iter().enumerate() {
        define_wm_getter(scope, global, h, proto, wm, field, i as i32);
    }
    seal_iface(scope, ctor_obj, proto);

    let mk_data = v8::Array::new(scope, 2);
    mk_data.set_index(scope, 0, proto.into());
    mk_data.set_index(scope, 1, wm.into());
    let mk_slot = alloc_patch_slot(scope, global, mk_data.into());
    if let Some(mk_fn) = make_native_fn(
        scope,
        cb_mutrec_make,
        "__diting_mkMutationRecord",
        1,
        Some(mk_slot),
    ) {
        let fk = v8::String::new(scope, "__diting_mkMutationRecord").unwrap();
        let _ = global.define_own_property(
            scope,
            fk.into(),
            mk_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
        push_hide_list(scope, global, "__diting_mkMutationRecord");
    }
}

// ---------------------------------------------------------------------------
// Group B: InputDeviceCapabilities, CSSKeywordValue, SpeechRecognitionPhrase, TextFormat
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_inputdevice_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'InputDeviceCapabilities'";
    if !require_new(scope, &args, CTX) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(init_opt) =
        parse_optional_dict(scope, args.get(0), "InputDeviceCapabilitiesInit", CTX)
    else {
        return;
    };
    let fires = if let Some(io) = init_opt {
        let fk = v8::String::new(scope, "firesTouchEvents").unwrap();
        let Some(v) = io.get(scope, fk.into()) else {
            return;
        };
        boolean(scope, v)
    } else {
        false
    };
    let vals = v8::Array::new(scope, 1);
    vals.set_index(scope, 0, v8::Boolean::new(scope, fires).into());
    wm_set(scope, wm, args.this().into(), vals.into());
}

unsafe extern "C" fn cb_csskeyword_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'CSSKeywordValue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(value) = usv_string(scope, args.get(0), CTX) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(tom) = ensure_tom_map(scope, global) else {
        return;
    };
    let slot = v8::Object::new(scope);
    let vs = v8::String::new(scope, &value).unwrap();
    let sk = v8::String::new(scope, "src").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let _ = slot.set(scope, sk.into(), vs.into());
    let _ = slot.set(scope, vk.into(), vs.into());
    wm_set(scope, tom, args.this().into(), slot.into());
}

fn csskeyword_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let tk = v8::String::new(scope, "__ditingTOM").unwrap();
    let tom = Local::<v8::Object>::try_from(global.get(scope, tk.into())?).ok()?;
    let slot = Local::<v8::Object>::try_from(wm_get(scope, tom, this.into())?).ok()?;
    let vk = v8::String::new(scope, "value").unwrap();
    let val = slot.get(scope, vk.into())?;
    if val.is_undefined() {
        return None;
    }
    Some(slot)
}

unsafe extern "C" fn cb_csskeyword_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(slot) = csskeyword_slot(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let vk = v8::String::new(scope, "value").unwrap();
    if let Some(v) = slot.get(scope, vk.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_csskeyword_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(slot) = csskeyword_slot(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to set the 'value' property on 'CSSKeywordValue'";
    let Some(next) = usv_string(scope, args.get(0), CTX) else {
        return;
    };
    let ns = v8::String::new(scope, &next).unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let sk = v8::String::new(scope, "src").unwrap();
    let _ = slot.set(scope, vk.into(), ns.into());
    let _ = slot.set(scope, sk.into(), ns.into());
}

unsafe extern "C" fn cb_phrase_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'SpeechRecognitionPhrase'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(text) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    let boost = if args.length() < 2 || args.get(1).is_undefined() {
        1.0_f32
    } else {
        let Some(b) = float(scope, args.get(1), CTX) else {
            return;
        };
        b
    };
    if !(0.0..=10.0).contains(&boost) {
        throw_dom_exception(
            scope,
            &format!(
                "{CTX}: Speech recognition phrase boost value must be inside the range [0, 10]."
            ),
            "SyntaxError",
        );
        return;
    }
    let vals = v8::Array::new(scope, 2);
    vals.set_index(scope, 0, v8::String::new(scope, &text).unwrap().into());
    vals.set_index(scope, 1, v8::Number::new(scope, f64::from(boost)).into());
    wm_set(scope, wm, args.this().into(), vals.into());
}

const UNDERLINE_STYLES: &[&str] = &["none", "solid", "dotted", "dashed", "wavy"];
const UNDERLINE_THICK: &[&str] = &["none", "thin", "thick"];

unsafe extern "C" fn cb_textformat_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'TextFormat'";
    if !require_new(scope, &args, CTX) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(init_opt) = parse_optional_dict(scope, args.get(0), "TextFormatInit", CTX) else {
        return;
    };
    // Exact WebIDL alphabetical read order: rangeEnd, rangeStart, underlineStyle, underlineThickness.
    let mut range_end = 0.0_f64;
    let mut range_start = 0.0_f64;
    let mut style: &str = "none";
    let mut thick: &str = "none";

    if let Some(o) = init_opt {
        let k_end = v8::String::new(scope, "rangeEnd").unwrap();
        let Some(v_end) = o.get(scope, k_end.into()) else {
            return;
        };
        if !v_end.is_undefined() {
            let p = format!("{CTX}: Failed to read the 'rangeEnd' property from 'TextFormatInit'");
            let Some(n) = unsigned_long(scope, v_end, &p) else {
                return;
            };
            range_end = n;
        }
        let k_start = v8::String::new(scope, "rangeStart").unwrap();
        let Some(v_start) = o.get(scope, k_start.into()) else {
            return;
        };
        if !v_start.is_undefined() {
            let p =
                format!("{CTX}: Failed to read the 'rangeStart' property from 'TextFormatInit'");
            let Some(n) = unsigned_long(scope, v_start, &p) else {
                return;
            };
            range_start = n;
        }
        let k_st = v8::String::new(scope, "underlineStyle").unwrap();
        let Some(v_st) = o.get(scope, k_st.into()) else {
            return;
        };
        if !v_st.is_undefined() {
            let p = format!(
                "{CTX}: Failed to read the 'underlineStyle' property from 'TextFormatInit'"
            );
            let Some(s) = enum_str(scope, v_st, "UnderlineStyle", UNDERLINE_STYLES, &p) else {
                return;
            };
            style = s;
        }
        let k_th = v8::String::new(scope, "underlineThickness").unwrap();
        let Some(v_th) = o.get(scope, k_th.into()) else {
            return;
        };
        if !v_th.is_undefined() {
            let p = format!(
                "{CTX}: Failed to read the 'underlineThickness' property from 'TextFormatInit'"
            );
            let Some(s) = enum_str(scope, v_th, "UnderlineThickness", UNDERLINE_THICK, &p) else {
                return;
            };
            thick = s;
        }
    }

    // Stored in prototype getter order: rangeStart, rangeEnd, underlineStyle, underlineThickness.
    let vals = v8::Array::new(scope, 4);
    vals.set_index(scope, 0, v8::Number::new(scope, range_start).into());
    vals.set_index(scope, 1, v8::Number::new(scope, range_end).into());
    vals.set_index(scope, 2, v8::String::new(scope, style).unwrap().into());
    vals.set_index(scope, 3, v8::String::new(scope, thick).unwrap().into());
    wm_set(scope, wm, args.this().into(), vals.into());
}

// ---------------------------------------------------------------------------
// Group C1: CSSUnitValue
// ---------------------------------------------------------------------------

// Sorted lowercase list of the 64 valid CSSUnitValue unit strings (Chrome 157).
const CSS_UNITS: &[&str] = &[
    "cap", "ch", "cm", "cqb", "cqh", "cqi", "cqmax", "cqmin", "cqw", "deg", "dpcm", "dpi", "dppx",
    "dvb", "dvh", "dvi", "dvmax", "dvmin", "dvw", "em", "ex", "fr", "grad", "hz", "ic", "in",
    "khz", "lh", "lvb", "lvh", "lvi", "lvmax", "lvmin", "lvw", "mm", "ms", "number", "pc",
    "percent", "pt", "px", "q", "rad", "rcap", "rch", "rem", "rex", "ric", "rlh", "s", "svb",
    "svh", "svi", "svmax", "svmin", "svw", "turn", "vb", "vh", "vi", "vmax", "vmin", "vw", "x",
];

unsafe extern "C" fn cb_cssunit_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'CSSUnitValue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 2, CTX) {
        return;
    }
    let Some(val) = double(scope, args.get(0), CTX) else {
        return;
    };
    let Some(raw_unit) = usv_string(scope, args.get(1), CTX) else {
        return;
    };
    let lower = raw_unit.to_ascii_lowercase();
    if CSS_UNITS.binary_search(&lower.as_str()).is_err() {
        fail(scope, &format!("Invalid unit: {raw_unit}"), Some(CTX));
        return;
    }
    // Cross-file contract with `typedom_math.js`: non-enumerable own `_v` and `_u`.
    let this = args.this();
    let kv = v8::String::new(scope, "_v").unwrap();
    let ku = v8::String::new(scope, "_u").unwrap();
    let _ = this.define_own_property(
        scope,
        kv.into(),
        v8::Number::new(scope, val).into(),
        PropertyAttribute::DONT_ENUM,
    );
    let _ = this.define_own_property(
        scope,
        ku.into(),
        v8::String::new(scope, &lower).unwrap().into(),
        PropertyAttribute::DONT_ENUM,
    );
}

unsafe extern "C" fn cb_cssunit_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let this = args.this();
    let ku = v8::String::new(scope, "_u").unwrap();
    let Some(u_val) = this.get(scope, ku.into()) else {
        illegal_invocation(scope);
        return;
    };
    if u_val.is_undefined() {
        illegal_invocation(scope);
        return;
    }
    if args.data().int32_value(scope).unwrap_or(0) == 1 {
        rv.set(u_val);
    } else {
        let kv = v8::String::new(scope, "_v").unwrap();
        if let Some(v_val) = this.get(scope, kv.into()) {
            rv.set(v_val);
        }
    }
}

unsafe extern "C" fn cb_cssunit_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let this = args.this();
    let ku = v8::String::new(scope, "_u").unwrap();
    let Some(u_val) = this.get(scope, ku.into()) else {
        illegal_invocation(scope);
        return;
    };
    if u_val.is_undefined() {
        illegal_invocation(scope);
        return;
    }
    const CTX: &str = "Failed to set the 'value' property on 'CSSUnitValue'";
    let Some(next) = double(scope, args.get(0), CTX) else {
        return;
    };
    let kv = v8::String::new(scope, "_v").unwrap();
    let _ = this.set(scope, kv.into(), v8::Number::new(scope, next).into());
}

// ---------------------------------------------------------------------------
// Top-level installer (called from build.rs hook after cookie_gate.js)
// ---------------------------------------------------------------------------

pub fn install_value_families(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // Group A: DOMRectList, StyleSheetList, MutationRecord
    install_indexed_list(scope, global, &h, 0, "DOMRectList", "__diting_mkRectList");
    install_indexed_list(
        scope,
        global,
        &h,
        1,
        "StyleSheetList",
        "__diting_mkSheetList",
    );
    install_mutation_record(scope, global, &h);

    // Group B1: InputDeviceCapabilities
    if let Some(wm) = new_weak_map(scope, global) {
        let slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, proto)) = build_iface(
            scope,
            global,
            "InputDeviceCapabilities",
            0,
            cb_inputdevice_ctor,
            Some(slot),
        ) {
            define_wm_getter(scope, global, &h, proto, wm, "firesTouchEvents", 0);
            seal_iface(scope, ctor_obj, proto);
        }
    }

    // Group B2: CSSKeywordValue
    let _ = ensure_tom_map(scope, global);
    if let Some((ctor_obj, proto)) = build_iface(
        scope,
        global,
        "CSSKeywordValue",
        1,
        cb_csskeyword_ctor,
        None,
    ) {
        let gf = make_native_fn(scope, cb_csskeyword_get, "get value", 0, None);
        let sf = make_native_fn(scope, cb_csskeyword_set, "set value", 1, None);
        let vk: Local<Name> = v8::String::new(scope, "value").unwrap().into();
        define_accessor(scope, &h, proto, vk, gf, sf, true, true);
        seal_iface(scope, ctor_obj, proto);
    }

    // Group B3: SpeechRecognitionPhrase + __diting_isSpeechPhrase
    if let Some(wm) = new_weak_map(scope, global) {
        let slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, proto)) = build_iface(
            scope,
            global,
            "SpeechRecognitionPhrase",
            1,
            cb_phrase_ctor,
            Some(slot),
        ) {
            define_wm_getter(scope, global, &h, proto, wm, "phrase", 0);
            define_wm_getter(scope, global, &h, proto, wm, "boost", 1);
            seal_iface(scope, ctor_obj, proto);
        }
        let has_slot = alloc_patch_slot(scope, global, wm.into());
        if let Some(fn_v) = make_native_fn(
            scope,
            cb_wm_has_fn,
            "__diting_isSpeechPhrase",
            1,
            Some(has_slot),
        ) {
            let k = v8::String::new(scope, "__diting_isSpeechPhrase").unwrap();
            let _ = global.define_own_property(
                scope,
                k.into(),
                fn_v.into(),
                PropertyAttribute::DONT_ENUM,
            );
            push_hide_list(scope, global, "__diting_isSpeechPhrase");
        }
    }

    // Group B4: TextFormat + __diting_isTextFormat
    if let Some(wm) = new_weak_map(scope, global) {
        let slot = alloc_patch_slot(scope, global, wm.into());
        if let Some((ctor_obj, proto)) = build_iface(
            scope,
            global,
            "TextFormat",
            0,
            cb_textformat_ctor,
            Some(slot),
        ) {
            define_wm_getter(scope, global, &h, proto, wm, "rangeStart", 0);
            define_wm_getter(scope, global, &h, proto, wm, "rangeEnd", 1);
            define_wm_getter(scope, global, &h, proto, wm, "underlineStyle", 2);
            define_wm_getter(scope, global, &h, proto, wm, "underlineThickness", 3);
            seal_iface(scope, ctor_obj, proto);
        }
        let has_slot = alloc_patch_slot(scope, global, wm.into());
        if let Some(fn_v) = make_native_fn(
            scope,
            cb_wm_has_fn,
            "__diting_isTextFormat",
            1,
            Some(has_slot),
        ) {
            let k = v8::String::new(scope, "__diting_isTextFormat").unwrap();
            let _ = global.define_own_property(
                scope,
                k.into(),
                fn_v.into(),
                PropertyAttribute::DONT_ENUM,
            );
            push_hide_list(scope, global, "__diting_isTextFormat");
        }
    }

    // Group C1: CSSUnitValue
    if let Some((ctor_obj, proto)) =
        build_iface(scope, global, "CSSUnitValue", 2, cb_cssunit_ctor, None)
    {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let gv = make_native_fn(scope, cb_cssunit_get, "get value", 0, Some(zero));
        let sv = make_native_fn(scope, cb_cssunit_set, "set value", 1, None);
        let vk: Local<Name> = v8::String::new(scope, "value").unwrap().into();
        define_accessor(scope, &h, proto, vk, gv, sv, true, true);
        let gu = make_native_fn(scope, cb_cssunit_get, "get unit", 0, Some(one));
        let uk: Local<Name> = v8::String::new(scope, "unit").unwrap().into();
        define_accessor(scope, &h, proto, uk, gu, None, true, true);
        seal_iface(scope, ctor_obj, proto);
    }

    super::media_rtc_values::install_media_rtc_values(scope, global, &h);
}
