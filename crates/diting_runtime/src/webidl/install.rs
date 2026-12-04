//! Multi-realm V8 template installer for [`WebIdlRegistry`] segments.
//!
//! Installs interfaces in topological order, placing prototype & static
//! members in their exact Chrome 157 mixed declaration order so no post-hoc
//! `shape_fix` pass is ever required. Calling [`install_segment`] on any new
//! `v8::Context` (such as an `iframe`) produces an independent, fully isolated
//! realm from the exact same static table.

use super::desc::{
    attr_flags, CtorKind, IfaceFlags, MemberDesc, MemberHandler, MemberKey, WebIdlRegistry,
    WellKnownSymbol, WindowEntry,
};
use super::dispatch::{
    cb_ctor, cb_getter, cb_illegal_ctor, cb_method, cb_setter, cb_static_get, cb_static_method,
    cb_static_set, cb_stub_promise, cb_stub_sync,
};
use super::registry::{encode_ref, iter_segments};
use std::collections::HashMap;
use v8::{FunctionCallbackInfo, FunctionTemplate, Local, Name, PropertyAttribute};

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

fn to_v8_attr(flags: u8) -> PropertyAttribute {
    let mut a = PropertyAttribute::NONE;
    if (flags & attr_flags::READ_ONLY) != 0 {
        a = a | PropertyAttribute::READ_ONLY;
    }
    if (flags & attr_flags::DONT_ENUM) != 0 {
        a = a | PropertyAttribute::DONT_ENUM;
    }
    if (flags & attr_flags::DONT_DELETE) != 0 {
        a = a | PropertyAttribute::DONT_DELETE;
    }
    a
}

fn key_name<'s>(scope: &mut v8::PinScope<'s, '_, ()>, key: MemberKey) -> Local<'s, Name> {
    match key {
        MemberKey::Str(s) => v8::String::new(scope, s).unwrap().into(),
        MemberKey::Symbol(sym) => match sym {
            WellKnownSymbol::Iterator => v8::Symbol::get_iterator(scope).into(),
            WellKnownSymbol::AsyncIterator => v8::Symbol::get_async_iterator(scope).into(),
            WellKnownSymbol::ToStringTag => v8::Symbol::get_to_string_tag(scope).into(),
            WellKnownSymbol::ToPrimitive => v8::Symbol::get_to_primitive(scope).into(),
            WellKnownSymbol::Unscopables => v8::Symbol::get_unscopables(scope).into(),
            WellKnownSymbol::Match => v8::Symbol::get_match(scope).into(),
            WellKnownSymbol::HasInstance => v8::Symbol::get_has_instance(scope).into(),
        },
    }
}

fn fn_tmpl<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    cb: RawCb,
    data: i32,
    len: i32,
) -> Local<'s, FunctionTemplate> {
    let d = v8::Integer::new(scope, data);
    FunctionTemplate::builder_raw(cb)
        .data(d.into())
        .length(len)
        .build(scope)
}

fn fn_label(prefix: &str, key: MemberKey) -> String {
    match key {
        MemberKey::Str(s) => {
            if prefix.is_empty() {
                s.to_string()
            } else {
                format!("{prefix} {s}")
            }
        }
        MemberKey::Symbol(sym) => {
            let sym_name = match sym {
                WellKnownSymbol::Iterator => "[Symbol.iterator]",
                WellKnownSymbol::AsyncIterator => "[Symbol.asyncIterator]",
                WellKnownSymbol::ToStringTag => "[Symbol.toStringTag]",
                WellKnownSymbol::ToPrimitive => "[Symbol.toPrimitive]",
                WellKnownSymbol::Unscopables => "[Symbol.unscopables]",
                WellKnownSymbol::Match => "[Symbol.match]",
                WellKnownSymbol::HasInstance => "[Symbol.hasInstance]",
            };
            if prefix.is_empty() {
                sym_name.to_string()
            } else {
                format!("{prefix} {sym_name}")
            }
        }
    }
}

fn install_proto_member<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    proto: Local<'s, v8::ObjectTemplate>,
    segment: u8,
    member_idx: u32,
    m: &MemberDesc,
    fn_cache: &mut HashMap<u32, Local<'s, FunctionTemplate>>,
) {
    let key = key_name(scope, m.key);
    let attr = to_v8_attr(m.attrs);
    let data = encode_ref(segment, member_idx);
    match m.handler {
        MemberHandler::NativeGet(_)
        | MemberHandler::DerivedSlot(_)
        | MemberHandler::StubGetter(_)
        | MemberHandler::ValueSlot {
            writable: false, ..
        } => {
            let g = fn_tmpl(scope, cb_getter, data, 0);
            let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
            g.set_class_name(gn);
            proto.set_accessor_property(key, Some(g), None, attr);
        }
        MemberHandler::NativeGetSet(_, _)
        | MemberHandler::StubGetSet(_)
        | MemberHandler::ValueSlot { writable: true, .. } => {
            let g = fn_tmpl(scope, cb_getter, data, 0);
            let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
            g.set_class_name(gn);
            let s = fn_tmpl(scope, cb_setter, data, 1);
            let sn = v8::String::new(scope, &fn_label("set", m.key)).unwrap();
            s.set_class_name(sn);
            proto.set_accessor_property(key, Some(g), Some(s), attr);
        }
        MemberHandler::NativeMethod(_) | MemberHandler::ToJson => {
            let mt = fn_tmpl(scope, cb_method, data, i32::from(m.arity));
            let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
            mt.set_class_name(mn);
            proto.set_with_attr(key, mt.into(), attr);
            fn_cache.insert(member_idx, mt);
        }
        MemberHandler::StubSync(_) => {
            let mt = fn_tmpl(scope, cb_stub_sync, data, i32::from(m.arity));
            let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
            mt.set_class_name(mn);
            proto.set_with_attr(key, mt.into(), attr);
            fn_cache.insert(member_idx, mt);
        }
        MemberHandler::StubPromise(_) => {
            let mt = fn_tmpl(scope, cb_stub_promise, data, i32::from(m.arity));
            let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
            mt.set_class_name(mn);
            proto.set_with_attr(key, mt.into(), attr);
            fn_cache.insert(member_idx, mt);
        }
        MemberHandler::ConstI32(v) => {
            let val = v8::Integer::new(scope, v);
            proto.set_with_attr(key, val.into(), attr);
        }
        MemberHandler::ConstF64(v) => {
            let val = v8::Number::new(scope, v);
            proto.set_with_attr(key, val.into(), attr);
        }
        MemberHandler::ConstStr(s) => {
            let val = v8::String::new(scope, s).unwrap();
            proto.set_with_attr(key, val.into(), attr);
        }
        MemberHandler::Alias(target_idx) => {
            // Alias sharing the exact same Function object is wired post-instantiation
            // on the materialized prototype object (two FunctionTemplate sets produce
            // distinct JS Function closures unless copied at object level).
            let _ = (target_idx, fn_cache);
        }
        MemberHandler::StaticGet(_)
        | MemberHandler::StaticGetSet(_, _)
        | MemberHandler::StaticMethod(_)
        | MemberHandler::StaticFactory { .. }
        | MemberHandler::StaticStubSync(_)
        | MemberHandler::StaticStubPromise(_) => {}
    }
}

fn install_static_member<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    ctor_tmpl: Local<'s, FunctionTemplate>,
    segment: u8,
    member_idx: u32,
    m: &MemberDesc,
) {
    let key = key_name(scope, m.key);
    let attr = to_v8_attr(m.attrs);
    let data = encode_ref(segment, member_idx);
    match m.handler {
        MemberHandler::StaticGet(_) => {
            let g = fn_tmpl(scope, cb_static_get, data, 0);
            let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
            g.set_class_name(gn);
            ctor_tmpl.set_accessor_property(key, Some(g), None, attr);
        }
        MemberHandler::StaticGetSet(_, _) => {
            let g = fn_tmpl(scope, cb_static_get, data, 0);
            let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
            g.set_class_name(gn);
            let s = fn_tmpl(scope, cb_static_set, data, 1);
            let sn = v8::String::new(scope, &fn_label("set", m.key)).unwrap();
            s.set_class_name(sn);
            ctor_tmpl.set_accessor_property(key, Some(g), Some(s), attr);
        }
        MemberHandler::StaticMethod(_)
        | MemberHandler::StaticFactory { .. }
        | MemberHandler::StaticStubSync(_)
        | MemberHandler::StaticStubPromise(_) => {
            let mt = fn_tmpl(scope, cb_static_method, data, i32::from(m.arity));
            let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
            mt.set_class_name(mn);
            ctor_tmpl.set_with_attr(key, mt.into(), attr);
        }
        MemberHandler::ConstI32(v) => {
            let val = v8::Integer::new(scope, v);
            ctor_tmpl.set_with_attr(key, val.into(), attr);
        }
        MemberHandler::ConstF64(v) => {
            let val = v8::Number::new(scope, v);
            ctor_tmpl.set_with_attr(key, val.into(), attr);
        }
        MemberHandler::ConstStr(s) => {
            let val = v8::String::new(scope, s).unwrap();
            ctor_tmpl.set_with_attr(key, val.into(), attr);
        }
        _ => {}
    }
}

/// Install a single [`WebIdlRegistry`] segment onto `global` in the current context.
pub fn install_segment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    segment: u8,
    reg: &'static WebIdlRegistry,
) {
    let tag_key = v8::Symbol::get_to_string_tag(scope);
    let mut templates: Vec<Local<FunctionTemplate>> = Vec::with_capacity(reg.ifaces.len());
    let mut fn_cache: HashMap<u32, Local<FunctionTemplate>> = HashMap::new();

    // Pass 1: build templates & attach members in exact declared order.
    for (ii, it) in reg.ifaces.iter().enumerate() {
        let (ctor_cb, ctor_arity) = match it.ctor {
            CtorKind::Illegal => (cb_illegal_ctor as RawCb, 0),
            CtorKind::ValueSlots { arity, .. } | CtorKind::Custom { arity, .. } => {
                (cb_ctor as RawCb, i32::from(arity))
            }
        };
        let t = fn_tmpl(scope, ctor_cb, encode_ref(segment, ii as u32), ctor_arity);
        let nm = v8::String::new(scope, it.name).unwrap();
        t.set_class_name(nm);
        if let Some(p) = it.parent {
            t.inherit(templates[p as usize]);
        }
        t.instance_template(scope)
            .set_internal_field_count(usize::from(it.internal_fields.max(1)));
        t.read_only_prototype();

        let proto = t.prototype_template(scope);
        let (p_start, p_len) = it.proto_members;
        for offset in 0..p_len {
            let midx = p_start + offset;
            install_proto_member(
                scope,
                proto,
                segment,
                midx,
                &reg.members[midx as usize],
                &mut fn_cache,
            );
        }
        if !it.flags.contains(IfaceFlags::NO_DEFAULT_TO_STRING_TAG) {
            proto.set_with_attr(
                tag_key.into(),
                nm.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
        }

        let (s_start, s_len) = it.static_members;
        for offset in 0..s_len {
            let midx = s_start + offset;
            install_static_member(scope, t, segment, midx, &reg.members[midx as usize]);
        }

        templates.push(t);
    }

    // Pass 2: materialize constructor functions, chain inheritance, wire aliases.
    let mut fns: Vec<Local<v8::Function>> = Vec::with_capacity(reg.ifaces.len());
    let proto_key = v8::String::new(scope, "prototype").unwrap();
    for (ii, it) in reg.ifaces.iter().enumerate() {
        let f = templates[ii]
            .get_function(scope)
            .expect("webidl template instantiates");
        if let Some(p) = it.parent {
            f.set_prototype(scope, fns[p as usize].into());
        }
        if let Some(proto_obj) = f
            .get(scope, proto_key.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if it.flags.contains(IfaceFlags::ERROR_LIKE) {
                let ek = v8::String::new(scope, "Error").unwrap();
                if let Some(err) = global
                    .get(scope, ek.into())
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                {
                    if let Some(ep) = err.get(scope, proto_key.into()) {
                        proto_obj.set_prototype(scope, ep);
                    }
                }
            }
            // Wire prototype aliases so alias === target (exact same Function object).
            let (p_start, p_len) = it.proto_members;
            for offset in 0..p_len {
                let m = &reg.members[(p_start + offset) as usize];
                if let MemberHandler::Alias(target_idx) = m.handler {
                    let target_key = key_name(scope, reg.members[target_idx as usize].key);
                    if let Some(target_val) = proto_obj.get(scope, target_key.into()) {
                        let alias_key = key_name(scope, m.key);
                        proto_obj.define_own_property(
                            scope,
                            alias_key,
                            target_val,
                            to_v8_attr(m.attrs),
                        );
                    }
                }
            }
        }
        fns.push(f);
    }

    // Pass 3: expose on globalThis in window_order (if provided) or declaration order.
    if !reg.window_order.is_empty() {
        for entry in reg.window_order {
            match *entry {
                WindowEntry::Interface(ii) => {
                    let it = &reg.ifaces[ii as usize];
                    let k = v8::String::new(scope, it.name).unwrap();
                    global.define_own_property(
                        scope,
                        k.into(),
                        fns[ii as usize].into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
                WindowEntry::Alias { name, iface_id } => {
                    let k = v8::String::new(scope, name).unwrap();
                    global.define_own_property(
                        scope,
                        k.into(),
                        fns[iface_id as usize].into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
    } else {
        for (it, f) in reg.ifaces.iter().zip(fns) {
            if !it.flags.contains(IfaceFlags::WINDOW_EXPOSED) {
                continue;
            }
            let k = v8::String::new(scope, it.name).unwrap();
            global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            for alias in it.aliases {
                let ak = v8::String::new(scope, alias).unwrap();
                global.define_own_property(
                    scope,
                    ak.into(),
                    f.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
}

/// Install all currently registered [`WebIdlRegistry`] segments onto `global`.
/// Used identically for main realm snapshot bake, fresh VMs, and iframe realms.
pub fn install_all(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (seg, reg) in iter_segments() {
        install_segment(scope, global, seg, reg);
    }
}
