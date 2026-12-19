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
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, RawCb,
};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, idx_u32, istr, priv_get, priv_get_obj, priv_set, webidl_cb,
    PRIV_TOM_STATE,
};

const PRIV_RECT_LIST: &[u8] = b"diting#dom_rect_list";
const PRIV_SHEET_LIST: &[u8] = b"diting#style_sheet_list";
const PRIV_MUT_REC: &[u8] = b"diting#mutation_record";
const PRIV_INPUT_DEV: &[u8] = b"diting#input_device_caps";
const PRIV_SPEECH_PHRASE: &[u8] = b"diting#speech_phrase";
const PRIV_TEXT_FORMAT: &[u8] = b"diting#text_format";
pub(super) const PRIV_RTC_ICE: &[u8] = b"diting#rtc_ice_candidate";

pub(super) const PRIV_ARR_MUT_REC: i32 = 0;
pub(super) const PRIV_ARR_INPUT_DEV: i32 = 1;
pub(super) const PRIV_ARR_SPEECH_PHRASE: i32 = 2;
pub(super) const PRIV_ARR_TEXT_FORMAT: i32 = 3;
pub(super) const PRIV_ARR_RTC_ICE: i32 = 4;

const PRIV_ARR_KEYS: &[&[u8]] = &[
    PRIV_MUT_REC,
    PRIV_INPUT_DEV,
    PRIV_SPEECH_PHRASE,
    PRIV_TEXT_FORMAT,
    PRIV_RTC_ICE,
];
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

crate::webidl::v8_util::ext_refs!(=>
    cb_list_illegal_ctor, cb_list_len_get, cb_list_item, cb_list_make, cb_mutrec_make,
    cb_priv_array_get, cb_priv_has_fn, cb_inputdevice_ctor, cb_csskeyword_ctor, cb_csskeyword_get,
    cb_csskeyword_set, cb_phrase_ctor, cb_textformat_ctor, cb_cssunit_ctor, cb_cssunit_get,
    cb_cssunit_set,
);

// ---------------------------------------------------------------------------
// Shared install / callback helpers
// ---------------------------------------------------------------------------

pub(super) fn push_hide_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    name: &str,
) {
    let hk = istr(scope, b"__diting_hide_list");
    let Some(arr) = global.get(scope, hk.into()).and_then(as_obj) else {
        return;
    };
    let pk = istr(scope, b"push");
    let Some(push_fn) = arr.get(scope, pk.into()).and_then(as_fn) else {
        return;
    };
    let ns: Local<v8::Value> = v8::String::new(scope, name).unwrap().into();
    let _ = push_fn.call(scope, arr.into(), &[ns]);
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
        return Some(as_obj(v));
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
    let pk = istr(scope, b"prototype");
    let proto = as_obj(ctor_obj.get(scope, pk.into())?)?;
    // Remove default `constructor` first so `seal_iface` appends it after all
    // members in Chrome's own order.
    let ck = istr(scope, b"constructor");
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
    let ck = istr(scope, b"constructor");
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
    let pk = istr(scope, b"prototype");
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

pub(super) fn define_priv_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    priv_kind: i32,
    name: &str,
    idx: i32,
) {
    let packed: Local<v8::Value> = v8::Integer::new(scope, (priv_kind << 8) | idx).into();
    let gname = format!("get {name}");
    if let Some(gf) = make_native_fn(scope, cb_priv_array_get, &gname, 0, Some(packed)) {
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
    let rk = istr(scope, b"Reflect");
    let ck = istr(scope, b"construct");
    let parent_ctor = as_fn(global.get(scope, pk.into())?)?;
    let reflect = as_obj(global.get(scope, rk.into())?)?;
    let construct_fn = as_fn(reflect.get(scope, ck.into())?)?;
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
    let Some(raw_obj) = as_obj(val) else {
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
        let Some(po) = as_obj(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    false
}

// ---------------------------------------------------------------------------
// Generic private-slot array getter & brand predicate
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_priv_array_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let kind = (packed >> 8) as usize;
    let idx = (packed & 0xFF) as u32;
    let Some(&pk) = PRIV_ARR_KEYS.get(kind) else {
        illegal_invocation(scope);
        return;
    };
    let Some(vals) = priv_get(scope, args.this(), pk).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(val) = vals.get_index(scope, idx) {
        rv.set(val);
    }
});

webidl_cb!(fn cb_priv_has_fn(scope, args, mut rv) {
    let target = args.get(0);
    if !target.is_object() || target.is_null() || target.is_function() {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&pk) = PRIV_ARR_KEYS.get(kind) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let found = as_obj(target).is_some_and(|o| priv_get(scope, o, pk).is_some());
    rv.set(v8::Boolean::new(scope, found).into());
});

// ---------------------------------------------------------------------------
// Group A: DOMRectList, StyleSheetList, MutationRecord
// ---------------------------------------------------------------------------

const ILLEGAL_CTOR_NAMES: &[&str] = &["DOMRectList", "StyleSheetList", "MutationRecord"];

fn list_priv_key(tag: u32) -> Option<&'static [u8]> {
    match tag {
        0 => Some(PRIV_RECT_LIST),
        1 => Some(PRIV_SHEET_LIST),
        _ => None,
    }
}

webidl_cb!(fn cb_list_illegal_ctor(scope, args) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = ILLEGAL_CTOR_NAMES.get(idx).copied().unwrap_or("Object");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

webidl_cb!(fn cb_list_len_get(scope, args, mut rv) {
    let tag = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    let Some(pk) = list_priv_key(tag) else {
        illegal_invocation(scope);
        return;
    };
    let Some(val) = priv_get(scope, args.this(), pk) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(val);
});

webidl_cb!(fn cb_list_item(scope, args, mut rv) {
    let tag = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    let Some(pk) = list_priv_key(tag) else {
        illegal_invocation(scope);
        return;
    };
    let iface = ILLEGAL_CTOR_NAMES.get(tag as usize).copied().unwrap_or("List");
    let Some(n_val) = priv_get(scope, args.this(), pk) else {
        illegal_invocation(scope);
        return;
    };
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
});

webidl_cb!(fn cb_list_make(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(proto) = idx_obj(scope, data, 0) else {
        return;
    };
    let Some(pk) = idx_u32(scope, data, 1).and_then(list_priv_key) else {
        return;
    };
    let Some(out) = object_create(scope, proto) else {
        return;
    };
    let mut len = 0u32;
    if let Some(items) = as_obj(args.get(0)) {
        let lk = istr(scope, b"length");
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
    priv_set(scope, out, pk, len_v);
    rv.set(out.into());
});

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

webidl_cb!(fn cb_mutrec_make(scope, args, mut rv) {
    let Some(proto) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let Some(out) = object_create(scope, proto) else {
        return;
    };
    let src = as_obj(args.get(0));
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
    priv_set(scope, out, PRIV_MUT_REC, vals.into());
    rv.set(out.into());
});

fn install_indexed_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    tag: i32,
    name: &str,
    factory_name: &str,
) {
    let tag_v: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    let Some((ctor_obj, proto)) =
        build_iface(scope, global, name, 0, cb_list_illegal_ctor, Some(tag_v))
    else {
        return;
    };
    if let Some(gf) = make_native_fn(scope, cb_list_len_get, "get length", 0, Some(tag_v)) {
        let lk: Local<Name> = istr(scope, b"length").into();
        define_accessor(scope, h, proto, lk, Some(gf), None, true, true);
    }
    define_method_on(scope, proto, "item", 1, cb_list_item, Some(tag_v));

    let ak = istr(scope, b"Array");
    let pk = istr(scope, b"prototype");
    let vk = istr(scope, b"values");
    if let Some(arr_values) = global
        .get(scope, ak.into())
        .and_then(as_obj)
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(as_obj)
        .and_then(|p| p.get(scope, vk.into()))
    {
        let iter_sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ =
            proto.define_own_property(scope, iter_sym, arr_values, PropertyAttribute::DONT_ENUM);
    }
    seal_iface(scope, ctor_obj, proto);

    let mk_data = v8::Array::new(scope, 2);
    mk_data.set_index(scope, 0, proto.into());
    mk_data.set_index(scope, 1, tag_v);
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
        define_priv_getter(scope, h, proto, PRIV_ARR_MUT_REC, field, i as i32);
    }
    seal_iface(scope, ctor_obj, proto);

    let mk_slot = alloc_patch_slot(scope, global, proto.into());
    if let Some(mk_fn) = make_native_fn(
        scope,
        cb_mutrec_make,
        "__diting_mkMutationRecord",
        1,
        Some(mk_slot),
    ) {
        let fk = istr(scope, b"__diting_mkMutationRecord");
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

webidl_cb!(fn cb_inputdevice_ctor(scope, args) {
    const CTX: &str = "Failed to construct 'InputDeviceCapabilities'";
    if !require_new(scope, &args, CTX) {
        return;
    }
    let Some(init_opt) =
        parse_optional_dict(scope, args.get(0), "InputDeviceCapabilitiesInit", CTX)
    else {
        return;
    };
    let fires = if let Some(io) = init_opt {
        let fk = istr(scope, b"firesTouchEvents");
        let Some(v) = io.get(scope, fk.into()) else {
            return;
        };
        boolean(scope, v)
    } else {
        false
    };
    let vals = v8::Array::new(scope, 1);
    vals.set_index(scope, 0, v8::Boolean::new(scope, fires).into());
    priv_set(scope, args.this(), PRIV_INPUT_DEV, vals.into());
});

webidl_cb!(fn cb_csskeyword_ctor(scope, args) {
    const CTX: &str = "Failed to construct 'CSSKeywordValue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(value) = usv_string(scope, args.get(0), CTX) else {
        return;
    };
    let slot = v8::Object::new(scope);
    let vs = v8::String::new(scope, &value).unwrap();
    let sk = istr(scope, b"src");
    let vk = istr(scope, b"value");
    let _ = slot.set(scope, sk.into(), vs.into());
    let _ = slot.set(scope, vk.into(), vs.into());
    priv_set(scope, args.this(), PRIV_TOM_STATE, slot.into());
});

fn csskeyword_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let slot = priv_get_obj(scope, this, PRIV_TOM_STATE)?;
    let vk = istr(scope, b"value");
    let val = slot.get(scope, vk.into())?;
    if val.is_undefined() {
        return None;
    }
    Some(slot)
}

webidl_cb!(fn cb_csskeyword_get(scope, args, mut rv) {
    let Some(slot) = csskeyword_slot(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let vk = istr(scope, b"value");
    if let Some(v) = slot.get(scope, vk.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_csskeyword_set(scope, args) {
    let Some(slot) = csskeyword_slot(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to set the 'value' property on 'CSSKeywordValue'";
    let Some(next) = usv_string(scope, args.get(0), CTX) else {
        return;
    };
    let ns = v8::String::new(scope, &next).unwrap();
    let vk = istr(scope, b"value");
    let sk = istr(scope, b"src");
    let _ = slot.set(scope, vk.into(), ns.into());
    let _ = slot.set(scope, sk.into(), ns.into());
});

webidl_cb!(fn cb_phrase_ctor(scope, args) {
    const CTX: &str = "Failed to construct 'SpeechRecognitionPhrase'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return;
    }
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
    priv_set(scope, args.this(), PRIV_SPEECH_PHRASE, vals.into());
});

const UNDERLINE_STYLES: &[&str] = &["none", "solid", "dotted", "dashed", "wavy"];
const UNDERLINE_THICK: &[&str] = &["none", "thin", "thick"];

webidl_cb!(fn cb_textformat_ctor(scope, args) {
    const CTX: &str = "Failed to construct 'TextFormat'";
    if !require_new(scope, &args, CTX) {
        return;
    }
    let Some(init_opt) = parse_optional_dict(scope, args.get(0), "TextFormatInit", CTX) else {
        return;
    };
    // Exact WebIDL alphabetical read order: rangeEnd, rangeStart, underlineStyle, underlineThickness.
    let mut range_end = 0.0_f64;
    let mut range_start = 0.0_f64;
    let mut style: &str = "none";
    let mut thick: &str = "none";

    if let Some(o) = init_opt {
        let k_end = istr(scope, b"rangeEnd");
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
        let k_start = istr(scope, b"rangeStart");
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
        let k_st = istr(scope, b"underlineStyle");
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
        let k_th = istr(scope, b"underlineThickness");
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
    priv_set(scope, args.this(), PRIV_TEXT_FORMAT, vals.into());
});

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

webidl_cb!(fn cb_cssunit_ctor(scope, args) {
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
    let kv = istr(scope, b"_v");
    let ku = istr(scope, b"_u");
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
});

webidl_cb!(fn cb_cssunit_get(scope, args, mut rv) {
    let this = args.this();
    let ku = istr(scope, b"_u");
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
        let kv = istr(scope, b"_v");
        if let Some(v_val) = this.get(scope, kv.into()) {
            rv.set(v_val);
        }
    }
});

webidl_cb!(fn cb_cssunit_set(scope, args) {
    let this = args.this();
    let ku = istr(scope, b"_u");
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
    let kv = istr(scope, b"_v");
    let _ = this.set(scope, kv.into(), v8::Number::new(scope, next).into());
});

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
    if let Some((ctor_obj, proto)) = build_iface(
        scope,
        global,
        "InputDeviceCapabilities",
        0,
        cb_inputdevice_ctor,
        None,
    ) {
        define_priv_getter(scope, &h, proto, PRIV_ARR_INPUT_DEV, "firesTouchEvents", 0);
        seal_iface(scope, ctor_obj, proto);
    }

    // Group B2: CSSKeywordValue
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
        let vk: Local<Name> = istr(scope, b"value").into();
        define_accessor(scope, &h, proto, vk, gf, sf, true, true);
        seal_iface(scope, ctor_obj, proto);
    }

    // Group B3: SpeechRecognitionPhrase + __diting_isSpeechPhrase
    if let Some((ctor_obj, proto)) = build_iface(
        scope,
        global,
        "SpeechRecognitionPhrase",
        1,
        cb_phrase_ctor,
        None,
    ) {
        define_priv_getter(scope, &h, proto, PRIV_ARR_SPEECH_PHRASE, "phrase", 0);
        define_priv_getter(scope, &h, proto, PRIV_ARR_SPEECH_PHRASE, "boost", 1);
        seal_iface(scope, ctor_obj, proto);
    }
    let phrase_kind: Local<v8::Value> = v8::Integer::new(scope, PRIV_ARR_SPEECH_PHRASE).into();
    if let Some(fn_v) = make_native_fn(
        scope,
        cb_priv_has_fn,
        "__diting_isSpeechPhrase",
        1,
        Some(phrase_kind),
    ) {
        let k = istr(scope, b"__diting_isSpeechPhrase");
        let _ =
            global.define_own_property(scope, k.into(), fn_v.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_isSpeechPhrase");
    }

    // Group B4: TextFormat + __diting_isTextFormat
    if let Some((ctor_obj, proto)) =
        build_iface(scope, global, "TextFormat", 0, cb_textformat_ctor, None)
    {
        define_priv_getter(scope, &h, proto, PRIV_ARR_TEXT_FORMAT, "rangeStart", 0);
        define_priv_getter(scope, &h, proto, PRIV_ARR_TEXT_FORMAT, "rangeEnd", 1);
        define_priv_getter(scope, &h, proto, PRIV_ARR_TEXT_FORMAT, "underlineStyle", 2);
        define_priv_getter(
            scope,
            &h,
            proto,
            PRIV_ARR_TEXT_FORMAT,
            "underlineThickness",
            3,
        );
        seal_iface(scope, ctor_obj, proto);
    }
    let tf_kind: Local<v8::Value> = v8::Integer::new(scope, PRIV_ARR_TEXT_FORMAT).into();
    if let Some(fn_v) = make_native_fn(
        scope,
        cb_priv_has_fn,
        "__diting_isTextFormat",
        1,
        Some(tf_kind),
    ) {
        let k = istr(scope, b"__diting_isTextFormat");
        let _ =
            global.define_own_property(scope, k.into(), fn_v.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_isTextFormat");
    }

    // Group C1: CSSUnitValue
    if let Some((ctor_obj, proto)) =
        build_iface(scope, global, "CSSUnitValue", 2, cb_cssunit_ctor, None)
    {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let gv = make_native_fn(scope, cb_cssunit_get, "get value", 0, Some(zero));
        let sv = make_native_fn(scope, cb_cssunit_set, "set value", 1, None);
        let vk: Local<Name> = istr(scope, b"value").into();
        define_accessor(scope, &h, proto, vk, gv, sv, true, true);
        let gu = make_native_fn(scope, cb_cssunit_get, "get unit", 0, Some(one));
        let uk: Local<Name> = istr(scope, b"unit").into();
        define_accessor(scope, &h, proto, uk, gu, None, true, true);
        seal_iface(scope, ctor_obj, proto);
    }

    super::media_rtc_values::install_media_rtc_values(scope, global, &h);
}
