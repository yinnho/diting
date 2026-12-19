//! Native Rust installer for the 39-interface HTML reflected-attribute element
//! family (Phase C3c-4b, replaces `platform/gen/htmlreflect.gen.js`).
//!
//! Driven directly by `ReflectIfacePlan` generated from Chrome 157 truth
//! (`htmlreflect-truth-157.json` + `reflect_classify.py` via
//! `gen_webidl_rust.py --reflect`). Element-specific behavior legs live in
//! `htmlreflect_impl.rs`.

use super::convert::dom_string;
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{define_accessor, make_native_fn};
use super::htmlelement_api::{get_own_desc, has_own, reseat_proto};
use super::htmlreflect_impl::{
    call_m, cb_hr_call, cb_hr_get, cb_hr_set, hr_priv, impl_call_tag, impl_get_tag, impl_set_tag,
    PRIV_HR_TC_GET, PRIV_HR_TC_SET, PRIV_HR_TOK,
};
use super::reflect::{
    install_host_reflector, ConstGetterVal, ReflectEntry, ReflectIfacePlan, WrapConv,
};
use super::value_families::define_method_on;
use v8::{Local, Name, PropertyAttribute};

crate::webidl::v8_util::ext_refs!(=>
    cb_del_get, cb_del_set, cb_del_fn, cb_tok_get, cb_tok_set, cb_hr_const,
);

use super::v8_util::{as_fn, as_map, as_obj, idx_fn, istr, webidl_cb};

use super::v8_util::get_proto;

const PRIV_HR_DELS: &[u8] = b"diting#s:hr_dels";

fn push_hr_del(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: Local<'_, v8::Function>,
) -> u32 {
    let arr = match super::v8_util::priv_get_arr(scope, global, PRIV_HR_DELS) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            super::v8_util::priv_set(scope, global, PRIV_HR_DELS, a.into());
            a
        }
    };
    let idx = arr.length();
    arr.set_index(scope, idx, f.into());
    idx
}

fn get_hr_del<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    let arr = super::v8_util::priv_get_arr(scope, global, PRIV_HR_DELS)?;
    idx_fn(scope, arr, idx)
}

// ---- Delegate / Token / Const callbacks

webidl_cb!(fn cb_del_get(scope, global, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    if let Some(f) = get_hr_del(scope, global, idx) {
        if let Some(r) = f.call(scope, args.this().into(), &[]) {
            rv.set(r);
        }
    }
});

// data: "idx\x1fconv_tag\x1fprefix"
webidl_cb!(fn cb_del_set(scope, global, args) {
    let raw = args.data().to_rust_string_lossy(scope);
    let mut parts = raw.splitn(3, '\x1f');
    let Some(idx) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return;
    };
    let Some(orig_set) = get_hr_del(scope, global, idx) else {
        return;
    };
    let cv: i32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let pre = parts.next().unwrap_or_default();
    let v = args.get(0);
    let converted: Local<v8::Value> = match cv {
        1 => {
            let Some(s) = dom_string(scope, v, pre) else {
                return;
            };
            v8::String::new(scope, &s).unwrap().into()
        }
        2 => {
            if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = dom_string(scope, v, pre) else {
                    return;
                };
                v8::String::new(scope, &s).unwrap().into()
            }
        }
        _ => v,
    };
    let _ = orig_set.call(scope, args.this().into(), &[converted]);
});

webidl_cb!(fn cb_del_fn(scope, global, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    let Some(f) = get_hr_del(scope, global, idx) else {
        return;
    };
    let argv: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(r) = f.call(scope, args.this().into(), &argv) {
        rv.set(r);
    }
});

// data: "0\x1fattr" (no supported table) or "1\x1fattr[\x1ftok1\x1ftok2...]" (supported list, possibly empty)
webidl_cb!(fn cb_tok_get(scope, global, args, mut rv) {
    let raw = args.data().to_rust_string_lossy(scope);
    let mut parts = raw.split('\x1f');
    let has_sup = parts.next() == Some("1");
    let Some(attr) = parts.next() else {
        return;
    };
    let attr_v: Local<v8::Value> = v8::String::new(scope, attr).unwrap().into();
    let el = args.this();
    let el_raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let pk = hr_priv(scope, PRIV_HR_TOK);
    let map = match el_raw.get_private(scope, pk).and_then(as_map) {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let _ = el_raw.set_private(scope, pk, m.into());
            m
        }
    };
    if let Some(t) = map.get(scope, attr_v) {
        if !t.is_undefined() {
            rv.set(t);
            return;
        }
    }
    let dk = istr(scope, b"DOMTokenList");
    let Some(ctor) = global.get(scope, dk.into()).and_then(as_fn) else {
        return;
    };
    let inst = if !has_sup {
        ctor.new_instance(scope, &[el.into(), attr_v])
    } else {
        let rest: Vec<&str> = parts.collect();
        let sa = v8::Array::new(scope, rest.len() as i32);
        for (i, t) in rest.iter().enumerate() {
            let tv = v8::String::new(scope, t).unwrap();
            sa.set_index(scope, i as u32, tv.into());
        }
        ctor.new_instance(scope, &[el.into(), attr_v, sa.into()])
    };
    if let Some(t) = inst {
        let _ = map.set(scope, attr_v, t.into());
        rv.set(t.into());
    }
});

// data: "attr\x1fprefix"
webidl_cb!(fn cb_tok_set(scope, global, args) {
    let raw = args.data().to_rust_string_lossy(scope);
    let mut parts = raw.splitn(2, '\x1f');
    let Some(attr) = parts.next() else {
        return;
    };
    let pre = parts.next().unwrap_or_default();
    let attr_v: Local<v8::Value> = v8::String::new(scope, attr).unwrap().into();
    let Some(s) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let sv = v8::String::new(scope, &s).unwrap();
    let this = args.this();
    if crate::dom_wrapper::dom_node_nid(scope, this).is_some() {
        super::domcore_elem_d2::set_element_attr_native(scope, global, this, attr_v, sv.into());
    } else {
        let _ = call_m(scope, this, "setAttribute", &[attr_v, sv.into()]);
    }
});

// 0=null, 1="fieldset", 2="output", 3="textarea"
webidl_cb!(fn cb_hr_const(scope, args, mut rv) {
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        1 => istr(scope, b"fieldset").into(),
        2 => istr(scope, b"output").into(),
        3 => istr(scope, b"textarea").into(),
        _ => v8::null(scope).into(),
    };
    rv.set(v);
});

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
        let Some(o) = as_obj(v) else {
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
    let gk = istr(scope, b"get");
    let sk = istr(scope, b"set");
    let dg = d.get(scope, gk.into()).and_then(as_fn);
    let ds = d.get(scope, sk.into()).and_then(as_fn);
    if dg.is_none() && ds.is_none() {
        return false;
    }
    let g = dg.and_then(|f| {
        let idx = push_hr_del(scope, global, f);
        let gs: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, idx).into();
        make_native_fn(scope, cb_del_get, &format!("get {name}"), 0, Some(gs))
    });
    let s = ds.and_then(|f| {
        let idx = push_hr_del(scope, global, f);
        let packed = format!(
            "{idx}\x1f{}\x1fFailed to set the '{name}' property on '{iface}'",
            wrap_conv_tag(wrap)
        );
        let ss: Local<v8::Value> = v8::String::new(scope, &packed).unwrap().into();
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
    let ck = istr(scope, b"configurable");
    if !d
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let gk = istr(scope, b"get");
    let sk = istr(scope, b"set");
    let Some(eset) = d.get(scope, sk.into()).and_then(as_fn) else {
        return;
    };
    let eget = d.get(scope, gk.into()).and_then(as_fn);
    let idx = push_hr_del(scope, global, eset);
    let packed = format!(
        "{idx}\x1f{}\x1fFailed to set the '{name}' property on '{iface}'",
        wrap_conv_tag(wrap)
    );
    let ss: Local<v8::Value> = v8::String::new(scope, &packed).unwrap().into();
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
    let vk = istr(scope, b"value");
    let Some(f) = d.get(scope, vk.into()).and_then(as_fn) else {
        return false;
    };
    let idx = push_hr_del(scope, global, f);
    let fs: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, idx).into();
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
    let pk = istr(scope, b"prototype");
    let Some(obj_proto) = h.object.get(scope, pk.into()) else {
        return;
    };

    // Native coverage ledger (verified by `htmlreflect_no_measured_member_falls_back_to_js`)
    let native_list = v8::Array::new(scope, 0);
    let fallback_list = v8::Array::new(scope, 0);
    crate::webidl::v8_util::priv_set(
        scope,
        global,
        b"diting#g:reflect_native",
        native_list.into(),
    );
    crate::webidl::v8_util::priv_set(
        scope,
        global,
        b"diting#g:reflect_fallback",
        fallback_list.into(),
    );
    let mut native_len = 0u32;

    if let Some(np) = get_proto(scope, global, "Node") {
        if let Some(d) = get_own_desc(scope, &h, np, "textContent") {
            let gk = istr(scope, b"get");
            let sk = istr(scope, b"set");
            if let Some(g) = d.get(scope, gk.into()) {
                let pk = hr_priv(scope, PRIV_HR_TC_GET);
                let _ = global.set_private(scope, pk, g);
            }
            if let Some(s) = d.get(scope, sk.into()) {
                let pk = hr_priv(scope, PRIV_HR_TC_SET);
                let _ = global.set_private(scope, pk, s);
            }
        }
    }

    let ck = istr(scope, b"configurable");
    for ip in plan {
        let Some(proto) = get_proto(scope, global, ip.iface) else {
            continue;
        };
        let iface_k = v8::String::new(scope, ip.iface).unwrap();
        let ctor_obj = global.get(scope, iface_k.into()).and_then(as_obj);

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
                        let gstr = match supported {
                            None => format!("0\x1f{attr}"),
                            Some(list) => {
                                let mut s = format!("1\x1f{attr}");
                                for t in list {
                                    s.push('\x1f');
                                    s.push_str(t);
                                }
                                s
                            }
                        };
                        let gslot: Local<v8::Value> = v8::String::new(scope, &gstr).unwrap().into();
                        let sstr = format!(
                            "{attr}\x1fFailed to set the '{member}' property on '{}'",
                            ip.iface
                        );
                        let sslot: Local<v8::Value> = v8::String::new(scope, &sstr).unwrap().into();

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
                        let tv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_get_tag(key)).into();
                        let g =
                            make_native_fn(scope, cb_hr_get, &format!("get {member}"), 0, Some(tv));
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
                        let gtv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_get_tag(key)).into();
                        let stv: Local<v8::Value> =
                            v8::Integer::new(scope, impl_set_tag(key)).into();

                        let g = make_native_fn(
                            scope,
                            cb_hr_get,
                            &format!("get {member}"),
                            0,
                            Some(gtv),
                        );
                        let s = make_native_fn(
                            scope,
                            cb_hr_set,
                            &format!("set {member}"),
                            1,
                            Some(stv),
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
