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
use super::v8_util::{
    as_arr, as_fn, as_obj, istr, priv_get, priv_get_obj, priv_set, webidl_cb, PRIV_TOM_STATE,
};
use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::priv_get_arr;
use crate::webidl::finalize::finalize_core::{obj_helpers, ObjHelpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn, RawCb};

const PRIV_RECT_LIST: &[u8] = b"diting#dom_rect_list";
const PRIV_SHEET_LIST: &[u8] = b"diting#style_sheet_list";
const PRIV_SHEET_LIST_DOC: &[u8] = b"diting#style_sheet_list_doc";
const PRIV_MUT_REC: &[u8] = b"diting#mutation_record";
const PRIV_INPUT_DEV: &[u8] = b"diting#input_device_caps";
const PRIV_SPEECH_PHRASE: &[u8] = b"diting#speech_phrase";
const PRIV_TEXT_FORMAT: &[u8] = b"diting#text_format";
pub(crate) const PRIV_RTC_ICE: &[u8] = b"diting#rtc_ice_candidate";

pub(crate) const PRIV_ARR_MUT_REC: i32 = 0;
pub(crate) const PRIV_ARR_INPUT_DEV: i32 = 1;
pub(crate) const PRIV_ARR_SPEECH_PHRASE: i32 = 2;
pub(crate) const PRIV_ARR_TEXT_FORMAT: i32 = 3;
pub(crate) const PRIV_ARR_RTC_ICE: i32 = 4;

const PRIV_ARR_KEYS: &[&[u8]] = &[
    PRIV_MUT_REC,
    PRIV_INPUT_DEV,
    PRIV_SPEECH_PHRASE,
    PRIV_TEXT_FORMAT,
    PRIV_RTC_ICE,
];
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_list_illegal_ctor, cb_list_len_get, cb_list_item, cb_list_make, cb_mutrec_make,
    cb_priv_array_get, cb_priv_has_fn, cb_inputdevice_ctor, cb_csskeyword_ctor, cb_csskeyword_get,
    cb_csskeyword_set, cb_phrase_ctor, cb_textformat_ctor, cb_cssunit_ctor, cb_cssunit_get,
    cb_cssunit_set, cb_live_sheets_get, cb_live_sheets_has, cb_live_sheets_own_keys,
    cb_live_sheets_gopd,
);

// ---------------------------------------------------------------------------
// Shared install / callback helpers
// ---------------------------------------------------------------------------

pub(crate) fn push_hide_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    name: &str,
) {
    let Some(arr) = priv_get_arr(scope, global, b"diting#g:hide_list") else {
        return;
    };
    let len = arr.length();
    let ns: Local<v8::Value> = v8::String::new(scope, name).unwrap().into();
    arr.set_index(scope, len, ns);
}

pub(crate) fn require_new(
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

pub(crate) fn require_args(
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
pub(crate) fn parse_optional_dict<'s>(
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

pub(crate) fn build_iface<'s>(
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

pub(crate) fn seal_iface(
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

pub(crate) fn seal_iface_ro(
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

pub(crate) fn define_method_on<'s>(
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

pub(crate) fn define_priv_getter(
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

pub(crate) fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj = v8::Object::new(scope);
    obj.set_prototype(scope, proto.into())?;
    Some(obj)
}

pub(crate) use crate::webidl::fetch::blob_form::call_method;

pub(crate) fn build_sub_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    length: i32,
    parent_name: &str,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let (parent_ctor, parent_proto) =
        crate::webidl::finalize::finalize_core::get_proto(scope, global, parent_name)?;
    let (ctor_obj, proto) = build_iface(scope, global, name, length, cb, data)?;
    let _ = ctor_obj.set_prototype(scope, parent_ctor.into());
    let _ = proto.set_prototype(scope, parent_proto.into());
    Some((ctor_obj, proto))
}

pub(crate) fn reflect_construct<'s>(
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

pub(crate) fn is_instance_of_global(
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
    let Some((_, target_proto)) =
        crate::webidl::finalize::finalize_core::get_proto(scope, global, ctor_name)
    else {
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
    rv_opt(&mut rv, vals.get_index(scope, idx));
});

webidl_cb!(fn cb_priv_has_fn(scope, args, mut rv) {
    let target = args.get(0);
    if !target.is_object() || target.is_null() || target.is_function() {
        rv.set_bool(false);
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&pk) = PRIV_ARR_KEYS.get(kind) else {
        rv.set_bool(false);
        return;
    };
    let found = as_obj(target).is_some_and(|o| priv_get(scope, o, pk).is_some());
    rv.set_bool(found);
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

fn collect_live_doc_sheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    use crate::webidl::fetch::blob_form::{call_global, get_prop, v8_str};
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    // Include top-level `<?xml-stylesheet ...?>` processing instructions in tree order
    // before elements when present (e.g. XHTML documents).
    if let Some(cn) = get_prop(scope, doc, "childNodes").and_then(as_obj) {
        let clen = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..clen {
            if let Some(child) = cn.get_index(scope, i).and_then(as_obj) {
                let nt = get_prop(scope, child, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt == 7 {
                    if let Some(sh) = get_prop(scope, child, "sheet")
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    {
                        out.set_index(scope, oi, sh);
                        oi += 1;
                    }
                }
            }
        }
    }
    let sel = v8_str(scope, "style, link");
    if let Some(nl) = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj) {
        let len = get_prop(scope, nl, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = nl.get_index(scope, i) {
                if let Some(sh) = call_global(scope, global, "_elementSheet", &[el])
                    .filter(|v| v.boolean_value(scope))
                {
                    out.set_index(scope, oi, sh);
                    oi += 1;
                }
            }
        }
    }
    out
}

fn live_sheets_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    priv_get_obj(scope, raw, PRIV_SHEET_LIST_DOC)
}

fn parse_sheet_index(s: &str) -> Option<u32> {
    if s == "0" {
        return Some(0);
    }
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

webidl_cb!(fn cb_live_sheets_get(scope, global, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let recv = args.get(2);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_sheet_index(&s) {
            if let Some(doc) = priv_get_obj(scope, target, PRIV_SHEET_LIST_DOC) {
                let sheets = collect_live_doc_sheets(scope, global, doc);
                if idx < sheets.length() {
                    rv_opt(&mut rv, sheets.get_index(scope, idx));
                    return;
                }
                rv.set_undefined();
                return;
            }
        }
    }
    let rk = istr(scope, b"Reflect");
    let gk = istr(scope, b"get");
    if let Some(rf) = global.get(scope, rk.into()).and_then(as_obj) {
        if let Some(gf) = rf.get(scope, gk.into()).and_then(as_fn) {
            rv_opt(&mut rv, gf.call(scope, rf.into(), &[target.into(), prop, recv]));
        }
    }
});

webidl_cb!(fn cb_live_sheets_has(scope, global, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let prop = args.get(1);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_sheet_index(&s) {
            if let Some(doc) = priv_get_obj(scope, target, PRIV_SHEET_LIST_DOC) {
                let sheets = collect_live_doc_sheets(scope, global, doc);
                rv.set_bool(idx < sheets.length());
                return;
            }
        }
    }
    rv.set_bool(target.has(scope, prop).unwrap_or(false));
});

webidl_cb!(fn cb_live_sheets_own_keys(scope, global, args, mut rv) {
    let out = v8::Array::new(scope, 0);
    if let Some(target) = as_obj(args.get(0)) {
        if let Some(doc) = priv_get_obj(scope, target, PRIV_SHEET_LIST_DOC) {
            let sheets = collect_live_doc_sheets(scope, global, doc);
            for i in 0..sheets.length() {
                let ks = v8::String::new(scope, &i.to_string()).unwrap();
                out.set_index(scope, i, ks.into());
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_live_sheets_gopd(scope, global, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_sheet_index(&s) {
            if let Some(doc) = priv_get_obj(scope, target, PRIV_SHEET_LIST_DOC) {
                let sheets = collect_live_doc_sheets(scope, global, doc);
                if idx < sheets.length() {
                    if let Some(val) = sheets.get_index(scope, idx) {
                        let d = v8::Object::new(scope);
                        let tr = v8::Boolean::new(scope, true);
                        let fl = v8::Boolean::new(scope, false);
                        let vk = istr(scope, b"value");
                        let wk = istr(scope, b"writable");
                        let ek = istr(scope, b"enumerable");
                        let ck = istr(scope, b"configurable");
                        let _ = d.set(scope, vk.into(), val);
                        let _ = d.set(scope, wk.into(), fl.into());
                        let _ = d.set(scope, ek.into(), tr.into());
                        let _ = d.set(scope, ck.into(), tr.into());
                        rv.set(d.into());
                        return;
                    }
                }
                rv.set_undefined();
                return;
            }
        }
    }
    let rk = istr(scope, b"Reflect");
    let gk = istr(scope, b"getOwnPropertyDescriptor");
    if let Some(rf) = global.get(scope, rk.into()).and_then(as_obj) {
        if let Some(gf) = rf.get(scope, gk.into()).and_then(as_fn) {
            rv_opt(&mut rv, gf.call(scope, rf.into(), &[target.into(), prop]));
        }
    }
});

pub(crate) fn make_live_sheet_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cached) = priv_get(scope, doc, b"diting#live_sheet_list") {
        if cached.is_object() {
            return Some(cached);
        }
    }
    let proto = priv_get_obj(scope, global, b"diting#s:sheet_list_proto")?;
    let target = object_create(scope, proto)?;
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    priv_set(scope, target, PRIV_SHEET_LIST, zero);
    priv_set(scope, target, PRIV_SHEET_LIST_DOC, doc.into());
    let handler = v8::Object::new(scope);
    for (name, cb) in [
        ("get", cb_live_sheets_get as RawCb),
        ("has", cb_live_sheets_has as RawCb),
        ("ownKeys", cb_live_sheets_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_live_sheets_gopd as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, 2, None) {
            let k = v8::String::new(scope, name).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    let px = super::dispatch::new_platform_proxy(scope, target, handler)?;
    priv_set(scope, doc, b"diting#live_sheet_list", px.into());
    Some(px.into())
}

webidl_cb!(fn cb_list_len_get(scope, args, mut rv) {
    let tag = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    let Some(pk) = list_priv_key(tag) else {
        illegal_invocation(scope);
        return;
    };
    if tag == 1 {
        if let Some(doc) = live_sheets_doc(scope, args.this()) {
            let global = scope.get_current_context().global(scope);
            let sheets = collect_live_doc_sheets(scope, global, doc);
            rv.set_uint32(sheets.length());
            return;
        }
    }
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
    let live_doc = if tag == 1 {
        live_sheets_doc(scope, args.this())
    } else {
        None
    };
    let n = if let Some(doc) = live_doc {
        let global = scope.get_current_context().global(scope);
        collect_live_doc_sheets(scope, global, doc).length()
    } else {
        let Some(n_val) = priv_get(scope, args.this(), pk) else {
            illegal_invocation(scope);
            return;
        };
        n_val.uint32_value(scope).unwrap_or(0)
    };
    let ctx = format!("Failed to execute 'item' on '{iface}'");
    if !require_args(scope, args.length(), 1, &ctx) {
        return;
    }
    let Some(k_f) = unsigned_long(scope, args.get(0), &ctx) else {
        return;
    };
    let k = k_f as u32;
    if k < n {
        if let Some(doc) = live_doc {
            let global = scope.get_current_context().global(scope);
            let sheets = collect_live_doc_sheets(scope, global, doc);
            if let Some(el) = sheets.get_index(scope, k) {
                rv.set(el);
                return;
            }
        } else if let Some(el) = args.this().get_index(scope, k) {
            rv.set(el);
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_list_make(scope, args, mut rv) -> Option<()> {
    let tag = args.data().uint32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let proto_key = if tag == 0 {
        &b"diting#s:rect_list_proto"[..]
    } else {
        &b"diting#s:sheet_list_proto"[..]
    };
    let proto = priv_get_obj(scope, global, proto_key)?;
    let pk = list_priv_key(tag)?;
    let out = object_create(scope, proto)?;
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

webidl_cb!(fn cb_mutrec_make(scope, args, mut rv) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let proto = priv_get_obj(scope, global, b"diting#s:mutrec_proto")?;
    let out = object_create(scope, proto)?;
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

    let proto_key = if tag == 0 {
        &b"diting#s:rect_list_proto"[..]
    } else {
        &b"diting#s:sheet_list_proto"[..]
    };
    priv_set(scope, global, proto_key, proto.into());
    if let Some(mk_fn) = make_native_fn(scope, cb_list_make, factory_name, 1, Some(tag_v)) {
        priv_set(scope, global, factory_name.as_bytes(), mk_fn.into());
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

    priv_set(scope, global, b"diting#s:mutrec_proto", proto.into());
    priv_set_fn(
        scope,
        global,
        b"diting#g:mkMutationRecord",
        "mkMutationRecord",
        1,
        cb_mutrec_make,
    );
}

// ---------------------------------------------------------------------------
// Group B: InputDeviceCapabilities, CSSKeywordValue, SpeechRecognitionPhrase, TextFormat
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_inputdevice_ctor(scope, args) -> Option<()> {
    const CTX: &str = "Failed to construct 'InputDeviceCapabilities'";
    if !require_new(scope, &args, CTX) {
        return None;
    }
    let init_opt = parse_optional_dict(scope, args.get(0), "InputDeviceCapabilitiesInit", CTX)?;
    let fires = if let Some(io) = init_opt {
        let fk = istr(scope, b"firesTouchEvents");
        let v = io.get(scope, fk.into())?;
        boolean(scope, v)
    } else {
        false
    };
    let vals = v8::Array::new(scope, 1);
    vals.set_index(scope, 0, v8::Boolean::new(scope, fires).into());
    priv_set(scope, args.this(), PRIV_INPUT_DEV, vals.into());
});

webidl_cb!(fn cb_csskeyword_ctor(scope, args) -> Option<()> {
    const CTX: &str = "Failed to construct 'CSSKeywordValue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return None;
    }
    let value = usv_string(scope, args.get(0), CTX)?;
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
    rv_opt(&mut rv, slot.get(scope, vk.into()));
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

webidl_cb!(fn cb_phrase_ctor(scope, args) -> Option<()> {
    const CTX: &str = "Failed to construct 'SpeechRecognitionPhrase'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return None;
    }
    let text = dom_string(scope, args.get(0), CTX)?;
    let boost = if args.length() < 2 || args.get(1).is_undefined() {
        1.0_f32
    } else {
        let b = float(scope, args.get(1), CTX)?;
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
        return None;
    }
    let vals = v8::Array::new(scope, 2);
    vals.set_index(scope, 0, v8::String::new(scope, &text).unwrap().into());
    vals.set_index(scope, 1, v8::Number::new(scope, f64::from(boost)).into());
    priv_set(scope, args.this(), PRIV_SPEECH_PHRASE, vals.into());
});

const UNDERLINE_STYLES: &[&str] = &["none", "solid", "dotted", "dashed", "wavy"];
const UNDERLINE_THICK: &[&str] = &["none", "thin", "thick"];

webidl_cb!(fn cb_textformat_ctor(scope, args) -> Option<()> {
    const CTX: &str = "Failed to construct 'TextFormat'";
    if !require_new(scope, &args, CTX) {
        return None;
    }
    let init_opt = parse_optional_dict(scope, args.get(0), "TextFormatInit", CTX)?;
    // Exact WebIDL alphabetical read order: rangeEnd, rangeStart, underlineStyle, underlineThickness.
    let mut range_end = 0.0_f64;
    let mut range_start = 0.0_f64;
    let mut style: &str = "none";
    let mut thick: &str = "none";

    if let Some(o) = init_opt {
        let k_end = istr(scope, b"rangeEnd");
        let v_end = o.get(scope, k_end.into())?;
        if !v_end.is_undefined() {
            let p = format!("{CTX}: Failed to read the 'rangeEnd' property from 'TextFormatInit'");
            let n = unsigned_long(scope, v_end, &p)?;
            range_end = n;
        }
        let k_start = istr(scope, b"rangeStart");
        let v_start = o.get(scope, k_start.into())?;
        if !v_start.is_undefined() {
            let p =
                format!("{CTX}: Failed to read the 'rangeStart' property from 'TextFormatInit'");
            let n = unsigned_long(scope, v_start, &p)?;
            range_start = n;
        }
        let k_st = istr(scope, b"underlineStyle");
        let v_st = o.get(scope, k_st.into())?;
        if !v_st.is_undefined() {
            let p = format!(
                "{CTX}: Failed to read the 'underlineStyle' property from 'TextFormatInit'"
            );
            let s = enum_str(scope, v_st, "UnderlineStyle", UNDERLINE_STYLES, &p)?;
            style = s;
        }
        let k_th = istr(scope, b"underlineThickness");
        let v_th = o.get(scope, k_th.into())?;
        if !v_th.is_undefined() {
            let p = format!(
                "{CTX}: Failed to read the 'underlineThickness' property from 'TextFormatInit'"
            );
            let s = enum_str(scope, v_th, "UnderlineThickness", UNDERLINE_THICK, &p)?;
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

webidl_cb!(fn cb_cssunit_ctor(scope, args) -> Option<()> {
    const CTX: &str = "Failed to construct 'CSSUnitValue'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 2, CTX) {
        return None;
    }
    let val = double(scope, args.get(0), CTX)?;
    let raw_unit = usv_string(scope, args.get(1), CTX)?;
    let lower = raw_unit.to_ascii_lowercase();
    if CSS_UNITS.binary_search(&lower.as_str()).is_err() {
        fail(scope, &format!("Invalid unit: {raw_unit}"), Some(CTX));
        return None;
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
        rv_opt(&mut rv, this.get(scope, kv.into()));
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
    install_indexed_list(scope, global, &h, 0, "DOMRectList", "diting#g:mkRectList");
    install_indexed_list(
        scope,
        global,
        &h,
        1,
        "StyleSheetList",
        "diting#g:mkSheetList",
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
        "isSpeechPhrase",
        1,
        Some(phrase_kind),
    ) {
        priv_set(scope, global, b"diting#g:isSpeechPhrase", fn_v.into());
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
    if let Some(fn_v) = make_native_fn(scope, cb_priv_has_fn, "isTextFormat", 1, Some(tf_kind)) {
        priv_set(scope, global, b"diting#g:isTextFormat", fn_v.into());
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

    crate::webidl::media::media_rtc_values::install_media_rtc_values(scope, global, &h);
}
