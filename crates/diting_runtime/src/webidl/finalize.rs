//! Native Rust surface-finalization passes replacing legacy JS post-script patches:
//! - `apply_mixin_fix` (replaces `mixin_fix.js`)
//! - `apply_sym_fix` (replaces `sym_fix.js` + `gen_sym_fix.py`)
//! - `apply_shape_fix` (replaces `shape_fix.js` 169KB + `gen_shape_fix.py`)
//! - `apply_version_prune` (replaces `version_prune.js`)
//! - `apply_window_order` + native `__diting_reorder_window` (replaces `window_order.js` + `gen_window_order.py`)
//!
//! All tables are generated directly from Chrome 157 truth
//! (`shape-audit-truth-157.json`, `winorder-truth-157.json`) by
//! `tools/webplatform/gen/gen_webidl_rust.py`.

use super::desc::WellKnownSymbol;
use std::collections::HashSet;
use std::sync::OnceLock;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute};

static WINDOW_ORDER: OnceLock<&'static [&'static str]> = OnceLock::new();

/// Register the Chrome 157 `Window` own-property order table (called at both
/// snapshot bake and snapshot restore alongside `register_embedder_registry`).
pub fn register_window_order(order: &'static [&'static str]) {
    let _ = WINDOW_ORDER.set(order);
}

#[derive(Clone, Copy)]
pub enum SymAddVal {
    Str(&'static str),
    ArrayValues,
    ProtoMethod(&'static str),
    Unscopables(&'static [&'static str]),
}

#[derive(Clone, Copy)]
pub struct SymAddSpec {
    pub sym: WellKnownSymbol,
    pub val: SymAddVal,
    pub flags: u8,
}

#[derive(Clone, Copy)]
pub struct SymIfaceSpec {
    pub name: &'static str,
    pub remove_to_string_tag: bool,
    pub add: &'static [SymAddSpec],
    pub order: &'static [WellKnownSymbol],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    Acc,
    Fn,
    Number,
    String,
}

#[derive(Clone, Copy)]
pub struct ShapeMemberSpec {
    pub name: &'static str,
    pub kind: ShapeKind,
    /// Expected `fn.length` when `kind == ShapeKind::Fn`, else `-1`.
    pub arity: i16,
    /// Bitmask of `attr_flags` (`DONT_ENUM`, `DONT_DELETE`, `READ_ONLY`).
    pub flags: u8,
}

#[derive(Clone, Copy)]
pub struct ShapeIfaceSpec {
    pub name: &'static str,
    pub ctor_len: i16,
    pub proto_order: &'static [&'static str],
    pub static_order: &'static [&'static str],
    pub proto_members: &'static [ShapeMemberSpec],
    pub static_members: &'static [ShapeMemberSpec],
}

pub struct SurfaceFinalize {
    pub syms: &'static [SymIfaceSpec],
    pub shapes: &'static [ShapeIfaceSpec],
    pub window_order: &'static [&'static str],
    pub internal_names: &'static [&'static str],
    pub hide_priv: &'static [super::finalize_patches::PropListSpec],
    pub lift_rw: &'static [super::finalize_patches::PropListSpec],
    pub lift_ro: &'static [super::finalize_patches::PropListSpec],
    pub method_ladders: &'static [super::finalize_ladders::MethodLadderSpec],
}

pub(super) struct ObjHelpers<'s> {
    pub(super) object: Local<'s, v8::Object>,
    pub(super) gopd: Local<'s, v8::Function>,
    pub(super) def: Local<'s, v8::Function>,
    pub(super) gopn: Local<'s, v8::Function>,
    pub(super) gops: Local<'s, v8::Function>,
}

pub(super) fn obj_helpers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<ObjHelpers<'s>> {
    let ok = v8::String::new(scope, "Object").unwrap();
    let object = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let get_fn =
        |scope: &mut v8::PinScope<'s, '_>, name: &str| -> Option<Local<'s, v8::Function>> {
            let k = v8::String::new(scope, name).unwrap();
            Local::<v8::Function>::try_from(object.get(scope, k.into())?).ok()
        };
    Some(ObjHelpers {
        object,
        gopd: get_fn(scope, "getOwnPropertyDescriptor")?,
        def: get_fn(scope, "defineProperty")?,
        gopn: get_fn(scope, "getOwnPropertyNames")?,
        gops: get_fn(scope, "getOwnPropertySymbols")?,
    })
}

fn wk_sym<'s>(scope: &mut v8::PinScope<'s, '_>, sym: WellKnownSymbol) -> Local<'s, v8::Symbol> {
    match sym {
        WellKnownSymbol::Iterator => v8::Symbol::get_iterator(scope),
        WellKnownSymbol::AsyncIterator => v8::Symbol::get_async_iterator(scope),
        WellKnownSymbol::ToStringTag => v8::Symbol::get_to_string_tag(scope),
        WellKnownSymbol::ToPrimitive => v8::Symbol::get_to_primitive(scope),
        WellKnownSymbol::Unscopables => v8::Symbol::get_unscopables(scope),
        WellKnownSymbol::Match => v8::Symbol::get_match(scope),
        WellKnownSymbol::HasInstance => v8::Symbol::get_has_instance(scope),
    }
}

pub(super) fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor_v = global.get(scope, k.into())?;
    let ctor_fn = Local::<v8::Function>::try_from(ctor_v).ok()?;
    let ctor_obj: Local<v8::Object> = ctor_fn.into();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let proto_v = ctor_obj.get(scope, pk.into())?;
    let proto_obj = Local::<v8::Object>::try_from(proto_v).ok()?;
    Some((ctor_obj, proto_obj))
}

pub(super) fn own_prop_names(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<'_, v8::Object>,
) -> Vec<String> {
    let Some(arr_v) = h.gopn.call(scope, h.object.into(), &[obj.into()]) else {
        return Vec::new();
    };
    let Ok(arr) = Local::<v8::Array>::try_from(arr_v) else {
        return Vec::new();
    };
    let len = arr.length();
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(v) = arr.get_index(scope, i) {
            if let Ok(s) = Local::<v8::String>::try_from(v) {
                out.push(s.to_rust_string_lossy(scope));
            }
        }
    }
    out
}

pub(super) fn get_own_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<'_, v8::Object>,
    key: Local<'_, Name>,
) -> Option<Local<'s, v8::Object>> {
    let v = h
        .gopd
        .call(scope, h.object.into(), &[obj.into(), key.into()])?;
    Local::<v8::Object>::try_from(v).ok()
}

pub(super) fn is_configurable(scope: &mut v8::PinScope<'_, '_>, desc: Local<v8::Object>) -> bool {
    let ck = v8::String::new(scope, "configurable").unwrap();
    desc.get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

/// Replaces `mixin_fix.js`: copy HTMLOrSVGElement / GlobalEventHandlers members
/// from `HTMLElement.prototype` onto `MathMLElement.prototype` and `SVGElement.prototype`.
pub fn apply_mixin_fix(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    const WANT: &[&str] = &[
        "onabort",
        "onbeforeinput",
        "onbeforematch",
        "onbeforetoggle",
        "onblur",
        "oncancel",
        "oncanplay",
        "oncanplaythrough",
        "onchange",
        "onclick",
        "onclose",
        "oncommand",
        "oncontentvisibilityautostatechange",
        "oncontextlost",
        "oncontextmenu",
        "oncontextrestored",
        "oncuechange",
        "ondblclick",
        "ondrag",
        "ondragend",
        "ondragenter",
        "ondragleave",
        "ondragover",
        "ondragstart",
        "ondrop",
        "ondurationchange",
        "onemptied",
        "onended",
        "onerror",
        "onfocus",
        "onformdata",
        "oninput",
        "oninvalid",
        "onkeydown",
        "onkeypress",
        "onkeyup",
        "onload",
        "onloadeddata",
        "onloadedmetadata",
        "onloadstart",
        "onmousedown",
        "onmouseenter",
        "onmouseleave",
        "onmousemove",
        "onmouseout",
        "onmouseover",
        "onmouseup",
        "onmousewheel",
        "onpause",
        "onplay",
        "onplaying",
        "onprogress",
        "onratechange",
        "onreset",
        "onresize",
        "onscroll",
        "onscrollend",
        "onsecuritypolicyviolation",
        "onseeked",
        "onseeking",
        "onselect",
        "onslotchange",
        "onstalled",
        "onsubmit",
        "onsuspend",
        "ontimeupdate",
        "ontoggle",
        "onvolumechange",
        "onwaiting",
        "onwebkitanimationend",
        "onwebkitanimationiteration",
        "onwebkitanimationstart",
        "onwebkittransitionend",
        "onwheel",
        "onauxclick",
        "ongotpointercapture",
        "onlostpointercapture",
        "onpointerdown",
        "onpointermove",
        "onpointerup",
        "onpointercancel",
        "onpointerover",
        "onpointerout",
        "onpointerenter",
        "onpointerleave",
        "onselectstart",
        "onselectionchange",
        "onanimationcancel",
        "onanimationend",
        "onanimationiteration",
        "onanimationstart",
        "ontransitionrun",
        "ontransitionstart",
        "ontransitionend",
        "ontransitioncancel",
        "onbeforexrselect",
        "oncopy",
        "oncut",
        "onpaste",
        "dataset",
        "nonce",
        "autofocus",
        "tabIndex",
        "style",
        "attributeStyleMap",
        "blur",
        "focus",
        "onscrollsnapchange",
        "onscrollsnapchanging",
        "focusGroup",
        "focusGroupStart",
        "onpointerrawupdate",
    ];
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((_, src_proto)) = get_proto(scope, global, "HTMLElement") else {
        return;
    };
    for target_name in ["MathMLElement", "SVGElement"] {
        let Some((_, dst_proto)) = get_proto(scope, global, target_name) else {
            continue;
        };
        for &m in WANT {
            let k: Local<Name> = v8::String::new(scope, m).unwrap().into();
            if dst_proto.has_own_property(scope, k).unwrap_or(true) {
                continue;
            }
            if let Some(d) = get_own_desc(scope, &h, src_proto, k) {
                v8::tc_scope!(let tc, scope);
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[dst_proto.into(), k.into(), d.into()]);
            }
        }
    }
}

/// Replaces `version_prune.js`: remove Chrome-155 SharedStorage names dropped in Chrome 157.
pub fn apply_version_prune(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    const GONE: &[&str] = &[
        "SharedStorage",
        "SharedStorageAppendMethod",
        "SharedStorageClearMethod",
        "SharedStorageDeleteMethod",
        "SharedStorageModifierMethod",
        "SharedStorageSetMethod",
        "SharedStorageWorklet",
        "sharedStorage",
    ];
    for &n in GONE {
        let k = v8::String::new(scope, n).unwrap();
        let _ = global.delete(scope, k.into());
    }
}

/// Replaces `sym_fix.js`: align well-known symbols on prototypes to Chrome 157.
pub fn apply_sym_fix(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    specs: &[SymIfaceSpec],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let array_values = get_proto(scope, global, "Array").and_then(|(_, ap)| {
        let vk = v8::String::new(scope, "values").unwrap();
        ap.get(scope, vk.into())
    });
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let tag_sym = v8::Symbol::get_to_string_tag(scope);

    for spec in specs {
        let Some((_, proto)) = get_proto(scope, global, spec.name) else {
            continue;
        };
        if spec.remove_to_string_tag {
            let tk: Local<Name> = tag_sym.into();
            if let Some(d) = get_own_desc(scope, &h, proto, tk) {
                if is_configurable(scope, d) {
                    let _ = proto.delete(scope, tk.into());
                }
            }
        }
        for add in spec.add {
            let sk: Local<Name> = wk_sym(scope, add.sym).into();
            if proto.has_own_property(scope, sk).unwrap_or(true) {
                continue;
            }
            let val: Option<Local<v8::Value>> = match add.val {
                SymAddVal::Str(s) => Some(v8::String::new(scope, s).unwrap().into()),
                SymAddVal::ArrayValues => array_values,
                SymAddVal::ProtoMethod(m) => {
                    let mk = v8::String::new(scope, m).unwrap();
                    proto.get(scope, mk.into()).filter(|v| !v.is_undefined())
                }
                SymAddVal::Unscopables(keys) => {
                    let null_v: Local<v8::Value> = v8::null(scope).into();
                    let obj = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
                    for &uk in keys {
                        let k = v8::String::new(scope, uk).unwrap();
                        obj.set(scope, k.into(), v_true);
                    }
                    Some(obj.into())
                }
            };
            let Some(val) = val else {
                continue;
            };
            let is_enum = (add.flags & super::desc::attr_flags::DONT_ENUM) == 0;
            let is_conf = (add.flags & super::desc::attr_flags::DONT_DELETE) == 0;
            let is_writ = (add.flags & super::desc::attr_flags::READ_ONLY) == 0;
            let desc = v8::Object::new(scope);
            desc.set(scope, k_val.into(), val);
            desc.set(scope, k_enum.into(), if is_enum { v_true } else { v_false });
            desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            desc.set(scope, k_writ.into(), if is_writ { v_true } else { v_false });
            v8::tc_scope!(let tc, scope);
            let _ = h
                .def
                .call(tc, h.object.into(), &[proto.into(), sk.into(), desc.into()]);
        }
        if spec.order.len() > 1 {
            let mut have: Vec<Local<Name>> = Vec::with_capacity(spec.order.len());
            for &s in spec.order {
                let k: Local<Name> = wk_sym(scope, s).into();
                if proto.has_own_property(scope, k).unwrap_or(false) {
                    have.push(k);
                }
            }
            if have.len() > 1 {
                let cur_syms = h
                    .gops
                    .call(scope, h.object.into(), &[proto.into()])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok());
                let needs_reorder = if let Some(arr) = cur_syms {
                    let mut filtered = Vec::new();
                    for i in 0..arr.length() {
                        if let Some(sv) = arr.get_index(scope, i) {
                            if have.iter().any(|&hk| sv.strict_equals(hk.into())) {
                                filtered.push(sv);
                            }
                        }
                    }
                    filtered.len() == have.len()
                        && have
                            .iter()
                            .zip(filtered.iter())
                            .any(|(&hk, &cv)| !cv.strict_equals(hk.into()))
                } else {
                    false
                };
                if needs_reorder {
                    for &k in &have {
                        if let Some(d) = get_own_desc(scope, &h, proto, k) {
                            if is_configurable(scope, d) {
                                v8::tc_scope!(let tc, scope);
                                let _ = proto.delete(tc, k.into());
                                let _ = h.def.call(
                                    tc,
                                    h.object.into(),
                                    &[proto.into(), k.into(), d.into()],
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn reorder_own_keys(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<v8::Object>,
    want: &[&str],
    skip_ctor_meta: bool,
) {
    if want.is_empty() {
        return;
    }
    let mut names = own_prop_names(scope, h, obj);
    if skip_ctor_meta {
        names.retain(|k| k != "length" && k != "name" && k != "prototype");
    }
    let wset: HashSet<&str> = want.iter().copied().collect();
    let nset: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut seq: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|k| !wset.contains(k))
        .collect();
    for &w in want {
        if nset.contains(w) {
            seq.push(w);
        }
    }
    if seq.len() == names.len() && seq.iter().zip(names.iter()).all(|(&a, b)| a == b) {
        return;
    }
    for k_str in seq {
        let k: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
        if let Some(d) = get_own_desc(scope, h, obj, k) {
            if is_configurable(scope, d) {
                v8::tc_scope!(let tc, scope);
                let _ = obj.delete(tc, k.into());
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[obj.into(), k.into(), d.into()]);
            }
        }
    }
}

fn apply_member_flags(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<v8::Object>,
    members: &[ShapeMemberSpec],
) {
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_get = v8::String::new(scope, "get").unwrap();
    let k_set = v8::String::new(scope, "set").unwrap();
    let k_len = v8::String::new(scope, "length").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    for m in members {
        let k: Local<Name> = v8::String::new(scope, m.name).unwrap().into();
        let Some(d) = get_own_desc(scope, h, obj, k) else {
            continue;
        };
        let has_val = d.has_own_property(scope, k_val.into()).unwrap_or(false);
        let has_acc = d.has_own_property(scope, k_get.into()).unwrap_or(false)
            || d.has_own_property(scope, k_set.into()).unwrap_or(false);

        let cur_val = if has_val {
            d.get(scope, k_val.into())
        } else {
            None
        };
        let kind_matches = match m.kind {
            ShapeKind::Acc => has_acc && !has_val,
            ShapeKind::Fn => cur_val.map(|v| v.is_function()).unwrap_or(false),
            ShapeKind::Number => cur_val.map(|v| v.is_number()).unwrap_or(false),
            ShapeKind::String => cur_val.map(|v| v.is_string()).unwrap_or(false),
        };
        if !kind_matches {
            continue;
        }

        if m.kind == ShapeKind::Fn && m.arity >= 0 {
            if let Some(fn_v) = cur_val {
                if let Ok(fn_obj) = Local::<v8::Object>::try_from(fn_v) {
                    let cur_len = fn_obj
                        .get(scope, k_len.into())
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(-1);
                    if cur_len != i32::from(m.arity) {
                        let ld = v8::Object::new(scope);
                        ld.set(
                            scope,
                            k_val.into(),
                            v8::Integer::new(scope, i32::from(m.arity)).into(),
                        );
                        ld.set(scope, k_conf.into(), v_true);
                        v8::tc_scope!(let tc, scope);
                        let _ = h.def.call(
                            tc,
                            h.object.into(),
                            &[fn_obj.into(), k_len.into(), ld.into()],
                        );
                    }
                }
            }
        }

        let want_enum = (m.flags & super::desc::attr_flags::DONT_ENUM) == 0;
        let want_conf = (m.flags & super::desc::attr_flags::DONT_DELETE) == 0;
        let want_writ = (m.flags & super::desc::attr_flags::READ_ONLY) == 0;

        let cur_enum = d
            .get(scope, k_enum.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let cur_conf = d
            .get(scope, k_conf.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let cur_writ = if has_val {
            d.get(scope, k_writ.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        } else {
            want_writ
        };
        if cur_enum == want_enum && cur_conf == want_conf && cur_writ == want_writ {
            continue;
        }
        let nd = v8::Object::new(scope);
        nd.set(
            scope,
            k_enum.into(),
            if want_enum { v_true } else { v_false },
        );
        nd.set(
            scope,
            k_conf.into(),
            if want_conf { v_true } else { v_false },
        );
        if has_val {
            nd.set(
                scope,
                k_writ.into(),
                if want_writ { v_true } else { v_false },
            );
        }
        v8::tc_scope!(let tc, scope);
        let _ = h
            .def
            .call(tc, h.object.into(), &[obj.into(), k.into(), nd.into()]);
    }
}

/// Replaces `shape_fix.js`: reorder prototype & static own keys to Chrome 157
/// order, then seal function `.length` and `{enumerable, configurable, writable}`.
pub fn apply_shape_fix(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    specs: &[ShapeIfaceSpec],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_len = v8::String::new(scope, "length").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();

    // Pass 1: own-key order BEFORE sealing non-configurable flags.
    for spec in specs {
        let Some((ctor_obj, proto_obj)) = get_proto(scope, global, spec.name) else {
            continue;
        };
        reorder_own_keys(scope, &h, proto_obj, spec.proto_order, false);
        reorder_own_keys(scope, &h, ctor_obj, spec.static_order, true);
    }

    // Pass 2: flags & lengths on prototype, statics, and constructors.
    for spec in specs {
        let Some((ctor_obj, proto_obj)) = get_proto(scope, global, spec.name) else {
            continue;
        };
        apply_member_flags(scope, &h, proto_obj, spec.proto_members);
        apply_member_flags(scope, &h, ctor_obj, spec.static_members);
        if spec.ctor_len >= 0 {
            let cur_len = ctor_obj
                .get(scope, k_len.into())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if cur_len != i32::from(spec.ctor_len) {
                let ld = v8::Object::new(scope);
                ld.set(
                    scope,
                    k_val.into(),
                    v8::Integer::new(scope, i32::from(spec.ctor_len)).into(),
                );
                ld.set(scope, k_conf.into(), v_true);
                v8::tc_scope!(let tc, scope);
                let _ = h.def.call(
                    tc,
                    h.object.into(),
                    &[ctor_obj.into(), k_len.into(), ld.into()],
                );
            }
        }
    }
}

/// Replaces `window_order.js`: declare hidden runtime globals, hide non-Chrome
/// own globals from enumeration, suffix-reorder `globalThis` to Chrome 157 order,
/// and (when `freeze == true`) freeze `[LegacyUnforgeable]` window/document/location/top.
pub fn apply_window_order(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    order: &[&str],
    freeze: bool,
) {
    const HIDDEN_RUNTIME_GLOBALS: &[&str] = &[
        "__diting_objects",
        "__diting_oid",
        "__diting_hw",
        "__diting_mem",
        "__diting_hw_plat",
        "__diting_gopn_patched",
        "__diting_ua",
        "__diting_lang",
        "__documentReadyState__",
        "__diting_popups",
        "__diting_iso_worlds",
        "__parserScriptOrder",
        "__parserScriptIdx",
        "__parserScriptCeiling",
        "__diting_click_target",
    ];
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();

    for &n in HIDDEN_RUNTIME_GLOBALS {
        let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
        if !global.has_own_property(scope, k).unwrap_or(true) {
            let desc = v8::Object::new(scope);
            desc.set(scope, k_val.into(), v_undef);
            desc.set(scope, k_writ.into(), v_true);
            desc.set(scope, k_enum.into(), v_false);
            desc.set(scope, k_conf.into(), v_true);
            v8::tc_scope!(let tc, scope);
            let _ = h
                .def
                .call(tc, h.object.into(), &[global.into(), k.into(), desc.into()]);
        }
    }

    let want: HashSet<&str> = order.iter().copied().collect();
    let have = own_prop_names(scope, &h, global);
    let have_set: HashSet<&str> = have.iter().map(String::as_str).collect();

    for n in &have {
        if want.contains(n.as_str()) {
            continue;
        }
        let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
        if let Some(d) = get_own_desc(scope, &h, global, k) {
            let cur_enum = d
                .get(scope, k_enum.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if cur_enum && is_configurable(scope, d) {
                let nd = v8::Object::new(scope);
                nd.set(scope, k_enum.into(), v_false);
                v8::tc_scope!(let tc, scope);
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[global.into(), k.into(), nd.into()]);
            }
        }
    }

    let mut seq: Vec<&str> = order
        .iter()
        .copied()
        .filter(|k| have_set.contains(k))
        .collect();
    for n in &have {
        if !want.contains(n.as_str()) {
            seq.push(n.as_str());
        }
    }
    let mut prefix = 0usize;
    while prefix < seq.len() && prefix < have.len() && seq[prefix] == have[prefix] {
        prefix += 1;
    }
    for &n in &seq[prefix..] {
        let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
        if let Some(d) = get_own_desc(scope, &h, global, k) {
            if is_configurable(scope, d) {
                v8::tc_scope!(let tc, scope);
                let _ = global.delete(tc, k.into());
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[global.into(), k.into(), d.into()]);
            }
        }
    }

    if freeze {
        for &n in &["window", "document", "location", "top"] {
            let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
            if let Some(d) = get_own_desc(scope, &h, global, k) {
                if is_configurable(scope, d) {
                    d.set(scope, k_conf.into(), v_false);
                    v8::tc_scope!(let tc, scope);
                    let _ = h
                        .def
                        .call(tc, h.object.into(), &[global.into(), k.into(), d.into()]);
                }
            }
        }
    }
}

/// Fixed raw V8 callback exposed as `globalThis.__diting_reorder_window` so
/// per-page init (`diting_init.js`) invokes the Rust window-order pass directly.
pub(crate) unsafe extern "C" fn cb_reorder_window(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let freeze = args.get(0).boolean_value(scope);
    if let Some(order) = WINDOW_ORDER.get().copied() {
        let global = scope.get_current_context().global(scope);
        apply_window_order(scope, global, order, freeze);
    }
}

/// Install `globalThis.__diting_reorder_window` (non-enumerable, native callback).
pub fn install_reorder_window_fn(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let f = v8::Function::new_raw(scope, cb_reorder_window)
        .expect("__diting_reorder_window instantiates");
    let k = v8::String::new(scope, "__diting_reorder_window").unwrap();
    f.set_name(k);
    global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
}
