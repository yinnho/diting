//! Native Rust installer for the 39-interface HTML reflected-attribute element
//! family (Phase C3c-4b, replaces `platform/gen/htmlreflect.gen.js`).
//!
//! Driven directly by `ReflectIfacePlan` generated from Chrome 157 truth
//! (`htmlreflect-truth-157.json` + `reflect_classify.py` via
//! `gen_webidl_rust.py --reflect`). Element-specific behavior legs live in
//! `htmlreflect_impl.rs`.

use super::convert::dom_string;
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, has_own, reseat_proto};
use super::htmlreflect_impl::{
    call_m, cb_hr_call, cb_hr_get, cb_hr_set, ctx_obj, htmlreflect_impl_external_refs,
    impl_call_tag, impl_get_tag, impl_set_tag,
};
use super::reflect::{
    install_host_reflector, ConstGetterVal, ReflectEntry, ReflectIfacePlan, WrapConv,
};
use super::value_families::{define_method_on, push_hide_list};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn htmlreflect_external_refs() -> Vec<RawCb> {
    let mut v: Vec<RawCb> = vec![
        cb_del_get,
        cb_del_set,
        cb_del_fn,
        cb_tok_get,
        cb_tok_set,
        cb_hr_const,
    ];
    v.extend(htmlreflect_impl_external_refs());
    v
}

fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

// ---- Delegate / Token / Const callbacks

unsafe extern "C" fn cb_del_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(f) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = f.call(scope, args.this().into(), &[]) {
            ReturnValue::from_function_callback_info(info).set(r);
        }
    }
}

// data: [orig_set, conv_tag (0=none, 1=str, 2=nte), prefix]
unsafe extern "C" fn cb_del_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_set) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let cv = arr
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let v = args.get(0);
    let converted: Local<v8::Value> = match cv {
        1 => {
            let pre = arr
                .get_index(scope, 2)
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let Some(s) = dom_string(scope, v, &pre) else {
                return;
            };
            v8::String::new(scope, &s).unwrap().into()
        }
        2 => {
            if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let pre = arr
                    .get_index(scope, 2)
                    .map(|x| x.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let Some(s) = dom_string(scope, v, &pre) else {
                    return;
                };
                v8::String::new(scope, &s).unwrap().into()
            }
        }
        _ => v,
    };
    let _ = orig_set.call(scope, args.this().into(), &[converted]);
}

unsafe extern "C" fn cb_del_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(f) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let argv: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(r) = f.call(scope, args.this().into(), &argv) {
        ReturnValue::from_function_callback_info(info).set(r);
    }
}

// data: [hrctx, attr_str, supported_arr_or_null]
unsafe extern "C" fn cb_tok_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(hrctx) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(attr_v) = arr.get_index(scope, 1) else {
        return;
    };
    let sup_v = arr
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::null(scope).into());
    let Some(wm) = ctx_obj(scope, hrctx, 0) else {
        return;
    };
    let el = args.this();
    let map = match wm_get(scope, wm, el.into()).and_then(|v| Local::<v8::Map>::try_from(v).ok()) {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            wm_set(scope, wm, el.into(), m.into());
            m
        }
    };
    if let Some(t) = map.get(scope, attr_v) {
        if !t.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(t);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "DOMTokenList").unwrap();
    let Some(ctor) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let inst = if sup_v.is_null() {
        ctor.new_instance(scope, &[el.into(), attr_v])
    } else {
        ctor.new_instance(scope, &[el.into(), attr_v, sup_v])
    };
    if let Some(t) = inst {
        let _ = map.set(scope, attr_v, t.into());
        ReturnValue::from_function_callback_info(info).set(t.into());
    }
}

// data: [attr_str, prefix]
unsafe extern "C" fn cb_tok_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(attr_v) = arr.get_index(scope, 0) else {
        return;
    };
    let pre = arr
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(s) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let sv = v8::String::new(scope, &s).unwrap();
    let this = args.this();
    if super::blob_form_d1e::get_prop(scope, this, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::set_element_attr_native(scope, global, this, attr_v, sv.into());
    } else {
        let _ = call_m(scope, this, "setAttribute", &[attr_v, sv.into()]);
    }
}

// 0=null, 1="fieldset", 2="output", 3="textarea"
unsafe extern "C" fn cb_hr_const(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        1 => v8::String::new(scope, "fieldset").unwrap().into(),
        2 => v8::String::new(scope, "output").unwrap().into(),
        3 => v8::String::new(scope, "textarea").unwrap().into(),
        _ => v8::null(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(v);
}

// ---- Plan installer helpers

fn chain_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    obj_proto: Local<v8::Value>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = proto.get_prototype(scope);
    while let Some(v) = cur {
        if v.is_null_or_undefined() || v.strict_equals(obj_proto) {
            break;
        }
        let Ok(o) = Local::<v8::Object>::try_from(v) else {
            break;
        };
        if let Some(d) = get_own_desc(scope, h, o, name) {
            return Some(d);
        }
        cur = o.get_prototype(scope);
    }
    None
}

fn wrap_conv_tag(wrap: WrapConv) -> i32 {
    match wrap {
        WrapConv::None => 0,
        WrapConv::Str => 1,
        WrapConv::Nte => 2,
    }
}

#[allow(clippy::too_many_arguments)]
fn delegate_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    obj_proto: Local<v8::Value>,
    iface: &str,
    name: &str,
    wrap: WrapConv,
) -> bool {
    let Some(d) = chain_desc(scope, h, proto, obj_proto, name) else {
        return false;
    };
    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    let dg = d
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let ds = d
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if dg.is_none() && ds.is_none() {
        return false;
    }
    let g = dg.and_then(|f| {
        let gs = alloc_patch_slot(scope, global, f.into());
        make_native_fn(scope, cb_del_get, &format!("get {name}"), 0, Some(gs))
    });
    let s = ds.and_then(|f| {
        let arr = v8::Array::new(scope, 3);
        let cv_v: Local<v8::Value> = v8::Integer::new(scope, wrap_conv_tag(wrap)).into();
        let pre = format!("Failed to set the '{name}' property on '{iface}'");
        let ps = v8::String::new(scope, &pre).unwrap();
        arr.set_index(scope, 0, f.into());
        arr.set_index(scope, 1, cv_v);
        arr.set_index(scope, 2, ps.into());
        let ss = alloc_patch_slot(scope, global, arr.into());
        make_native_fn(scope, cb_del_set, &format!("set {name}"), 1, Some(ss))
    });
    let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
    define_accessor(scope, h, proto, k, g, s, true, true);
    true
}

fn wrap_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    iface: &str,
    name: &str,
    wrap: WrapConv,
) {
    if wrap == WrapConv::None {
        return;
    }
    let Some(d) = get_own_desc(scope, h, proto, name) else {
        return;
    };
    let ck = v8::String::new(scope, "configurable").unwrap();
    if !d
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    let Some(eset) = d
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let eget = d
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let arr = v8::Array::new(scope, 3);
    let cv_v: Local<v8::Value> = v8::Integer::new(scope, wrap_conv_tag(wrap)).into();
    let pre = format!("Failed to set the '{name}' property on '{iface}'");
    let ps = v8::String::new(scope, &pre).unwrap();
    arr.set_index(scope, 0, eset.into());
    arr.set_index(scope, 1, cv_v);
    arr.set_index(scope, 2, ps.into());
    let ss = alloc_patch_slot(scope, global, arr.into());
    let new_set = make_native_fn(scope, cb_del_set, &format!("set {name}"), 1, Some(ss));
    let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
    define_accessor(scope, h, proto, k, eget, new_set, true, true);
}

fn delegate_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    obj_proto: Local<v8::Value>,
    name: &str,
    arity: u8,
) -> bool {
    let Some(d) = chain_desc(scope, h, proto, obj_proto, name) else {
        return false;
    };
    let vk = v8::String::new(scope, "value").unwrap();
    let Some(f) = d
        .get(scope, vk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let fs = alloc_patch_slot(scope, global, f.into());
    define_method_on(scope, proto, name, i32::from(arity), cb_del_fn, Some(fs));
    true
}

/// Install all 39 HTML reflected-attribute element prototypes directly from
/// the generated Chrome 157 `ReflectIfacePlan` table.
pub fn install_htmlreflect_api(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    plan: &[ReflectIfacePlan],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(obj_proto) = h.object.get(scope, pk.into()) else {
        return;
    };

    // Native coverage ledger (verified by `htmlreflect_no_measured_member_falls_back_to_js`)
    let native_list = v8::Array::new(scope, 0);
    let fallback_list = v8::Array::new(scope, 0);
    let nk = v8::String::new(scope, "__diting_reflect_native").unwrap();
    let fk = v8::String::new(scope, "__diting_reflect_fallback").unwrap();
    let _ = global.define_own_property(
        scope,
        nk.into(),
        native_list.into(),
        PropertyAttribute::DONT_ENUM | PropertyAttribute::READ_ONLY,
    );
    let _ = global.define_own_property(
        scope,
        fk.into(),
        fallback_list.into(),
        PropertyAttribute::DONT_ENUM | PropertyAttribute::READ_ONLY,
    );
    push_hide_list(scope, global, "__diting_reflect_native");
    push_hide_list(scope, global, "__diting_reflect_fallback");
    let mut native_len = 0u32;

    let (Some(wm_tok), Some(wm_ref), Some(wm_out), Some(wm_trk)) = (
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
    ) else {
        return;
    };
    let hrctx = v8::Array::new(scope, 6);
    hrctx.set_index(scope, 0, wm_tok.into());
    hrctx.set_index(scope, 1, wm_ref.into());
    hrctx.set_index(scope, 2, wm_out.into());
    hrctx.set_index(scope, 3, wm_trk.into());
    if let Some(np) = get_proto(scope, global, "Node") {
        if let Some(d) = get_own_desc(scope, &h, np, "textContent") {
            let gk = v8::String::new(scope, "get").unwrap();
            let sk = v8::String::new(scope, "set").unwrap();
            if let Some(g) = d.get(scope, gk.into()) {
                hrctx.set_index(scope, 4, g);
            }
            if let Some(s) = d.get(scope, sk.into()) {
                hrctx.set_index(scope, 5, s);
            }
        }
    }

    let ck = v8::String::new(scope, "configurable").unwrap();
    for ip in plan {
        let Some(proto) = get_proto(scope, global, ip.iface) else {
            continue;
        };
        let iface_k = v8::String::new(scope, ip.iface).unwrap();
        let ctor_obj = global
            .get(scope, iface_k.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());

        for entry in ip.entries {
            match *entry {
                ReflectEntry::Reflect {
                    member,
                    spec_idx,
                    force,
                    wrap,
                } => {
                    if force {
                        let k = v8::String::new(scope, member).unwrap();
                        let _ = proto.delete(scope, k.into());
                    }
                    let installed = if !has_own(scope, proto, member)
                        && (force
                            || !delegate_prop(
                                scope, global, &h, proto, obj_proto, ip.iface, member, wrap,
                            )) {
                        if install_host_reflector(scope, &h, proto, member, spec_idx) {
                            let label = format!("{}.{member}", ip.iface);
                            let lv = v8::String::new(scope, &label).unwrap();
                            native_list.set_index(scope, native_len, lv.into());
                            native_len += 1;
                        }
                        true
                    } else {
                        false
                    };
                    if !installed && !force && wrap != WrapConv::None {
                        wrap_set(scope, global, &h, proto, ip.iface, member, wrap);
                    }
                }
                ReflectEntry::TokenList {
                    member,
                    attr,
                    supported,
                } => {
                    let can_set = match get_own_desc(scope, &h, proto, member) {
                        None => true,
                        Some(d) => d
                            .get(scope, ck.into())
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false),
                    };
                    if can_set {
                        let gdata = v8::Array::new(scope, 3);
                        let av = v8::String::new(scope, attr).unwrap();
                        gdata.set_index(scope, 0, hrctx.into());
                        gdata.set_index(scope, 1, av.into());
                        let sup_v: Local<v8::Value> = match supported {
                            None => v8::null(scope).into(),
                            Some(list) => {
                                let sa = v8::Array::new(scope, list.len() as i32);
                                for (i, t) in list.iter().enumerate() {
                                    let tv = v8::String::new(scope, t).unwrap();
                                    sa.set_index(scope, i as u32, tv.into());
                                }
                                sa.into()
                            }
                        };
                        gdata.set_index(scope, 2, sup_v);
                        let gslot = alloc_patch_slot(scope, global, gdata.into());

                        let sdata = v8::Array::new(scope, 2);
                        let pre =
                            format!("Failed to set the '{member}' property on '{}'", ip.iface);
                        let pv = v8::String::new(scope, &pre).unwrap();
                        sdata.set_index(scope, 0, av.into());
                        sdata.set_index(scope, 1, pv.into());
                        let sslot = alloc_patch_slot(scope, global, sdata.into());

                        let g = make_native_fn(
                            scope,
                            cb_tok_get,
                            &format!("get {member}"),
                            0,
                            Some(gslot),
                        );
                        let s = make_native_fn(
                            scope,
                            cb_tok_set,
                            &format!("set {member}"),
                            1,
                            Some(sslot),
                        );
                        let k: Local<Name> = v8::String::new(scope, member).unwrap().into();
                        define_accessor(scope, &h, proto, k, g, s, true, true);
                    }
                }
                ReflectEntry::ConstGetter { member, val, force } => {
                    if force {
                        let k = v8::String::new(scope, member).unwrap();
                        let _ = proto.delete(scope, k.into());
                    }
                    if !has_own(scope, proto, member)
                        && (force
                            || !delegate_prop(
                                scope,
                                global,
                                &h,
                                proto,
                                obj_proto,
                                ip.iface,
                                member,
                                WrapConv::None,
                            ))
                    {
                        let tag = match val {
                            ConstGetterVal::Null => 0,
                            ConstGetterVal::Str("fieldset") => 1,
                            ConstGetterVal::Str("output") => 2,
                            ConstGetterVal::Str("textarea") => 3,
                            ConstGetterVal::Str(_) => 0,
                        };
                        let dv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
                        let g = make_native_fn(
                            scope,
                            cb_hr_const,
                            &format!("get {member}"),
                            0,
                            Some(dv),
                        );
                        let k: Local<Name> = v8::String::new(scope, member).unwrap().into();
                        define_accessor(scope, &h, proto, k, g, None, true, true);
                    }
                }
                ReflectEntry::ImplGetter { member, key, force } => {
                    if force {
                        let k = v8::String::new(scope, member).unwrap();
                        let _ = proto.delete(scope, k.into());
                    }
                    if !has_own(scope, proto, member)
                        && (force
                            || !delegate_prop(
                                scope,
                                global,
                                &h,
                                proto,
                                obj_proto,
                                ip.iface,
                                member,
                                WrapConv::None,
                            ))
                    {
                        let p = v8::Array::new(scope, 2);
                        let tv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_get_tag(key)).into();
                        p.set_index(scope, 0, tv);
                        p.set_index(scope, 1, hrctx.into());
                        let gslot = alloc_patch_slot(scope, global, p.into());
                        let g = make_native_fn(
                            scope,
                            cb_hr_get,
                            &format!("get {member}"),
                            0,
                            Some(gslot),
                        );
                        let k: Local<Name> = v8::String::new(scope, member).unwrap().into();
                        define_accessor(scope, &h, proto, k, g, None, true, true);
                    }
                }
                ReflectEntry::ImplAccessor {
                    member,
                    key,
                    force,
                    wrap,
                    wrap_own,
                } => {
                    if force {
                        let k = v8::String::new(scope, member).unwrap();
                        let _ = proto.delete(scope, k.into());
                    }
                    let installed = if !has_own(scope, proto, member)
                        && (force
                            || !delegate_prop(
                                scope, global, &h, proto, obj_proto, ip.iface, member, wrap,
                            )) {
                        let gp = v8::Array::new(scope, 2);
                        let gtv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_get_tag(key)).into();
                        gp.set_index(scope, 0, gtv);
                        gp.set_index(scope, 1, hrctx.into());
                        let gslot = alloc_patch_slot(scope, global, gp.into());

                        let sp = v8::Array::new(scope, 2);
                        let stv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_set_tag(key)).into();
                        sp.set_index(scope, 0, stv);
                        sp.set_index(scope, 1, hrctx.into());
                        let sslot = alloc_patch_slot(scope, global, sp.into());

                        let g = make_native_fn(
                            scope,
                            cb_hr_get,
                            &format!("get {member}"),
                            0,
                            Some(gslot),
                        );
                        let s = make_native_fn(
                            scope,
                            cb_hr_set,
                            &format!("set {member}"),
                            1,
                            Some(sslot),
                        );
                        let k: Local<Name> = v8::String::new(scope, member).unwrap().into();
                        define_accessor(scope, &h, proto, k, g, s, true, true);
                        true
                    } else {
                        false
                    };
                    if !installed && wrap_own {
                        wrap_set(scope, global, &h, proto, ip.iface, member, WrapConv::Str);
                    }
                }
                ReflectEntry::ImplMethod { member, key, arity } => {
                    if !has_own(scope, proto, member)
                        && !delegate_fn(scope, global, &h, proto, obj_proto, member, arity)
                    {
                        let tv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_call_tag(key)).into();
                        define_method_on(
                            scope,
                            proto,
                            member,
                            i32::from(arity),
                            cb_hr_call,
                            Some(tv),
                        );
                    }
                }
                ReflectEntry::Delegate {
                    member,
                    wrap,
                    wrap_own,
                } => {
                    if !has_own(scope, proto, member) {
                        delegate_prop(scope, global, &h, proto, obj_proto, ip.iface, member, wrap);
                    } else if wrap_own {
                        wrap_set(scope, global, &h, proto, ip.iface, member, WrapConv::Str);
                    }
                }
                ReflectEntry::DelegateFn { member, arity } => {
                    if !has_own(scope, proto, member) {
                        delegate_fn(scope, global, &h, proto, obj_proto, member, arity);
                    }
                }
                ReflectEntry::Constant { member, val } => {
                    if !has_own(scope, proto, member) {
                        let k = v8::String::new(scope, member).unwrap();
                        let vv: Local<v8::Value> = v8::Integer::new(scope, val).into();
                        let _ = proto.define_own_property(
                            scope,
                            k.into(),
                            vv,
                            PropertyAttribute::READ_ONLY,
                        );
                        if let Some(co) = ctor_obj {
                            let _ = co.define_own_property(
                                scope,
                                k.into(),
                                vv,
                                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                            );
                        }
                    }
                }
            }
        }
        reseat_proto(scope, &h, proto, ip.order);
    }
}
