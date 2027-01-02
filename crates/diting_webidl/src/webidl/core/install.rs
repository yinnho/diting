//! Multi-realm V8 template installer for [`WebIdlRegistry`] segments.
//!
//! Installs interfaces in topological order, placing prototype & static
//! members in their exact Chrome 157 mixed declaration order so no post-hoc
//! `shape_fix` pass is ever required. Calling [`install_segment`] on any new
//! `v8::Context` (such as an `iframe`) produces an independent, fully isolated
//! realm from the exact same static table.

use super::desc::{
    CtorKind, IfaceFlags, MemberDesc, MemberHandler, MemberKey, WellKnownSymbol, WindowEntry,
    attr_flags,
};
use super::dispatch::{
    cb_ctor, cb_getter, cb_illegal_ctor, cb_method, cb_setter, cb_static_get, cb_static_method,
    cb_static_set, cb_stub_promise, cb_stub_sync,
};
use super::registry::{SegmentReg, encode_ref, iter_segments};
use super::v8_util::{as_fn, as_obj, istr};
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

fn ctor_tmpl<'s>(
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

fn fn_tmpl<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    cb: RawCb,
    data: i32,
    len: i32,
) -> Local<'s, FunctionTemplate> {
    let d = v8::Integer::new(scope, data);
    let t = FunctionTemplate::builder_raw(cb)
        .data(d.into())
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    t.remove_prototype();
    t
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
        | MemberHandler::StaticStubGetter(_)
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
        MemberHandler::StaticGet(_) | MemberHandler::StaticStubGetter(_) => {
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

/// All V8 internal-field counts reserved exclusively for native packed wrappers
/// that store raw aligned-pointer payloads (`DOM_PTR_TAG`) and identify their
/// layout via `internal_field_count()`.
pub(crate) const RESERVED_PACKED_FIELD_COUNTS: [(&str, usize); 4] = [
    (
        "DOM_PACKED_FIELD_COUNT",
        crate::dom_wrapper::DOM_PACKED_FIELD_COUNT,
    ),
    (
        "C2D_PACKED_FIELD_COUNT",
        crate::webidl::canvas::canvas2d_raster::C2D_PACKED_FIELD_COUNT,
    ),
    (
        "NL_PACKED_FIELD_COUNT",
        crate::dom_wrapper::NL_PACKED_FIELD_COUNT,
    ),
    (
        "HC_PACKED_FIELD_COUNT",
        crate::dom_wrapper::HC_PACKED_FIELD_COUNT,
    ),
];

/// True when `n` matches any reserved native packed internal-field count.
#[inline]
pub(crate) fn is_reserved_packed_field_count(n: usize) -> bool {
    RESERVED_PACKED_FIELD_COUNTS
        .iter()
        .any(|&(_, count)| count == n)
}

/// Return the smallest valid internal-field count `>= requested.max(1)` that
/// does not collide with any reserved native packed internal-field count.
#[inline]
pub(crate) fn safe_non_packed_field_count(requested: usize) -> usize {
    let mut safe = requested.max(1);
    while is_reserved_packed_field_count(safe) {
        safe += 1;
    }
    safe
}

/// Install a single registry segment onto `global` in the current context.
pub fn install_segment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    segment: u8,
    reg: impl Into<SegmentReg>,
) {
    let reg = reg.into();
    let tag_key = v8::Symbol::get_to_string_tag(scope);
    let iface_len = reg.ifaces_len();
    let mut templates: Vec<Option<Local<FunctionTemplate>>> = Vec::with_capacity(iface_len);
    let mut fn_cache: HashMap<u32, Local<FunctionTemplate>> = HashMap::new();

    // Pass 1: build templates & attach members in exact declared order.
    for ii in 0..iface_len {
        let Some(it) = reg.iface_at(ii) else {
            templates.push(None);
            continue;
        };
        if it.flags.contains(IfaceFlags::PATCH_MISSING_ONLY) {
            templates.push(None);
            continue;
        }
        let (ctor_cb, ctor_arity) = match it.ctor {
            CtorKind::Illegal => (cb_illegal_ctor as RawCb, 0),
            CtorKind::ValueSlots { arity, .. } | CtorKind::Custom { arity, .. } => {
                (cb_ctor as RawCb, i32::from(arity))
            }
        };
        let t = ctor_tmpl(scope, ctor_cb, encode_ref(segment, ii as u32), ctor_arity);
        let nm = v8::String::new(scope, it.name).unwrap();
        t.set_class_name(nm);
        if let Some(p) = it.parent
            && let Some(pt) = templates[p as usize]
        {
            t.inherit(pt);
        }
        let field_count = usize::from(it.internal_fields.max(1));
        debug_assert!(
            !is_reserved_packed_field_count(field_count),
            "non-DOM WebIDL interface '{}' must not collide with reserved packed internal-field count ({})",
            it.name,
            field_count
        );
        let safe_field_count = safe_non_packed_field_count(field_count);
        t.instance_template(scope)
            .set_internal_field_count(safe_field_count);
        t.read_only_prototype();

        let proto = t.prototype_template(scope);
        let (p_start, p_len) = it.proto_members;
        for offset in 0..p_len {
            let midx = p_start + offset;
            if let Some(m) = reg.member_at(midx as usize) {
                install_proto_member(scope, proto, segment, midx, &m, &mut fn_cache);
            }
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
            if let Some(m) = reg.member_at(midx as usize) {
                install_static_member(scope, t, segment, midx, &m);
            }
        }

        templates.push(Some(t));
    }

    // Pass 2: materialize constructor functions, chain inheritance, wire aliases.
    let mut fns: Vec<Option<Local<v8::Function>>> = Vec::with_capacity(iface_len);
    let proto_key = istr(scope, b"prototype");
    for (ii, tmpl_opt) in templates.into_iter().enumerate() {
        let Some(it) = reg.iface_at(ii) else {
            fns.push(None);
            continue;
        };
        let Some(tmpl) = tmpl_opt else {
            fns.push(None);
            continue;
        };
        let f = tmpl
            .get_function(scope)
            .expect("webidl template instantiates");
        if let Some(p) = it.parent
            && let Some(pf) = fns[p as usize]
        {
            f.set_prototype(scope, pf.into());
        }
        if let Some(proto_obj) = f.get(scope, proto_key.into()).and_then(as_obj) {
            if it.flags.contains(IfaceFlags::ERROR_LIKE) {
                let ek = istr(scope, b"Error");
                if let Some(err) = global.get(scope, ek.into()).and_then(as_obj)
                    && let Some(ep) = err.get(scope, proto_key.into())
                {
                    proto_obj.set_prototype(scope, ep);
                }
            }
            // Wire prototype aliases so alias === target (exact same Function object).
            let (p_start, p_len) = it.proto_members;
            for offset in 0..p_len {
                let Some(m) = reg.member_at((p_start + offset) as usize) else {
                    continue;
                };
                if let MemberHandler::Alias(target_idx) = m.handler
                    && let Some(tm) = reg.member_at(target_idx as usize)
                {
                    let target_key = key_name(scope, tm.key);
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
        fns.push(Some(f));
    }

    // Pass 3: expose on globalThis in window_order (if provided) or declaration order.
    let window_order = reg.window_order();
    if !window_order.is_empty() {
        for entry in window_order {
            match *entry {
                WindowEntry::Interface(ii) => {
                    let Some(f) = fns[ii as usize] else {
                        continue;
                    };
                    let Some(it) = reg.iface_at(ii as usize) else {
                        continue;
                    };
                    let k = v8::String::new(scope, it.name).unwrap();
                    global.define_own_property(
                        scope,
                        k.into(),
                        f.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
                WindowEntry::Alias { name, iface_id } => {
                    let Some(f) = fns[iface_id as usize] else {
                        continue;
                    };
                    let k = v8::String::new(scope, name).unwrap();
                    global.define_own_property(
                        scope,
                        k.into(),
                        f.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
    } else {
        for (ii, f_opt) in fns.into_iter().enumerate() {
            let Some(f) = f_opt else {
                continue;
            };
            let Some(it) = reg.iface_at(ii) else {
                continue;
            };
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

/// Transitional Phase B filler: for each `PATCH_MISSING_ONLY` interface in `reg`
/// whose constructor already exists on `global`, install any missing prototype
/// and static members natively via V8 `FunctionTemplate`s.
///
/// Replaces `stub_members.js` + `stub_defaults.js` with zero JS closures.
pub fn patch_missing_segment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    segment: u8,
    reg: impl Into<SegmentReg>,
) {
    let reg = reg.into();
    let obj_k = istr(scope, b"Object");
    let dp_k = istr(scope, b"defineProperty");
    let Some(define_prop) = global
        .get(scope, obj_k.into())
        .and_then(as_obj)
        .and_then(|o| o.get(scope, dp_k.into()))
        .and_then(as_fn)
    else {
        return;
    };

    let proto_k = istr(scope, b"prototype");
    let k_get = istr(scope, b"get");
    let k_set = istr(scope, b"set");
    let k_val = istr(scope, b"value");
    let k_enum = istr(scope, b"enumerable");
    let k_conf = istr(scope, b"configurable");
    let k_writ = istr(scope, b"writable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();

    let patch_one = |scope: &mut v8::PinScope<'_, '_>,
                     target: Local<v8::Object>,
                     iface_name: &str,
                     midx: u32,
                     m: &MemberDesc,
                     is_static: bool| {
        let key = key_name(scope, m.key);
        if target.has_own_property(scope, key).unwrap_or(true) {
            return;
        }
        let data = encode_ref(segment, midx);
        let is_enum = (m.attrs & attr_flags::DONT_ENUM) == 0;
        let is_conf = (m.attrs & attr_flags::DONT_DELETE) == 0;
        let is_writ = (m.attrs & attr_flags::READ_ONLY) == 0;

        let desc = v8::Object::new(scope);
        desc.set(scope, k_enum.into(), if is_enum { v_true } else { v_false });

        match m.handler {
            MemberHandler::ConstI32(v) => {
                let val = v8::Integer::new(scope, v);
                desc.set(scope, k_val.into(), val.into());
                desc.set(scope, k_writ.into(), v_false);
                // Keep configurable temporarily so shape_fix.js can reorder and seal until B4.
                desc.set(scope, k_conf.into(), v_true);
            }
            MemberHandler::ConstF64(v) => {
                let val = v8::Number::new(scope, v);
                desc.set(scope, k_val.into(), val.into());
                desc.set(scope, k_writ.into(), v_false);
                desc.set(scope, k_conf.into(), v_true);
            }
            MemberHandler::ConstStr(s) => {
                let val = v8::String::new(scope, s).unwrap();
                desc.set(scope, k_val.into(), val.into());
                desc.set(scope, k_writ.into(), v_false);
                desc.set(scope, k_conf.into(), v_true);
            }
            MemberHandler::StubGetter(_) | MemberHandler::NativeGet(_) if !is_static => {
                let g_t = fn_tmpl(scope, cb_getter, data, 0);
                let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
                g_t.set_class_name(gn);
                let Some(g) = g_t.get_function(scope) else {
                    return;
                };
                desc.set(scope, k_get.into(), g.into());
                desc.set(scope, k_set.into(), v_undef);
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            MemberHandler::StubGetSet(_) | MemberHandler::NativeGetSet(_, _) if !is_static => {
                let g_t = fn_tmpl(scope, cb_getter, data, 0);
                let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
                g_t.set_class_name(gn);
                let s_t = fn_tmpl(scope, cb_setter, data, 1);
                let sn = v8::String::new(scope, &fn_label("set", m.key)).unwrap();
                s_t.set_class_name(sn);
                let (Some(g), Some(s)) = (g_t.get_function(scope), s_t.get_function(scope)) else {
                    return;
                };
                desc.set(scope, k_get.into(), g.into());
                desc.set(scope, k_set.into(), s.into());
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            MemberHandler::StubSync(_) if !is_static => {
                let f = if let MemberKey::Str(mname) = m.key {
                    if super::dispatch::stub_ladder_spec(iface_name, mname).is_some() {
                        let dv: Local<v8::Value> = v8::Integer::new(scope, data).into();
                        let Some(f) = crate::webidl::finalize::finalize_window::make_native_fn(
                            scope,
                            cb_stub_sync,
                            mname,
                            i32::from(m.arity),
                            Some(dv),
                        ) else {
                            return;
                        };
                        f
                    } else {
                        let mt = fn_tmpl(scope, cb_stub_sync, data, i32::from(m.arity));
                        let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
                        mt.set_class_name(mn);
                        let Some(f) = mt.get_function(scope) else {
                            return;
                        };
                        f
                    }
                } else {
                    let mt = fn_tmpl(scope, cb_stub_sync, data, i32::from(m.arity));
                    let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
                    mt.set_class_name(mn);
                    let Some(f) = mt.get_function(scope) else {
                        return;
                    };
                    f
                };
                desc.set(scope, k_val.into(), f.into());
                desc.set(scope, k_writ.into(), if is_writ { v_true } else { v_false });
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            MemberHandler::StubPromise(_) if !is_static => {
                let f = if let MemberKey::Str(mname) = m.key {
                    if super::dispatch::stub_ladder_spec(iface_name, mname).is_some() {
                        let dv: Local<v8::Value> = v8::Integer::new(scope, data).into();
                        let Some(f) = crate::webidl::finalize::finalize_window::make_native_fn(
                            scope,
                            cb_stub_promise,
                            mname,
                            i32::from(m.arity),
                            Some(dv),
                        ) else {
                            return;
                        };
                        f
                    } else {
                        let mt = fn_tmpl(scope, cb_stub_promise, data, i32::from(m.arity));
                        let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
                        mt.set_class_name(mn);
                        let Some(f) = mt.get_function(scope) else {
                            return;
                        };
                        f
                    }
                } else {
                    let mt = fn_tmpl(scope, cb_stub_promise, data, i32::from(m.arity));
                    let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
                    mt.set_class_name(mn);
                    let Some(f) = mt.get_function(scope) else {
                        return;
                    };
                    f
                };
                desc.set(scope, k_val.into(), f.into());
                desc.set(scope, k_writ.into(), if is_writ { v_true } else { v_false });
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            MemberHandler::StaticStubSync(_) | MemberHandler::StaticStubPromise(_) if is_static => {
                let mt = fn_tmpl(scope, cb_static_method, data, i32::from(m.arity));
                let mn = v8::String::new(scope, &fn_label("", m.key)).unwrap();
                mt.set_class_name(mn);
                let Some(f) = mt.get_function(scope) else {
                    return;
                };
                desc.set(scope, k_val.into(), f.into());
                desc.set(scope, k_writ.into(), if is_writ { v_true } else { v_false });
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            MemberHandler::StaticGet(_) | MemberHandler::StaticStubGetter(_) if is_static => {
                let g_t = fn_tmpl(scope, cb_static_get, data, 0);
                let gn = v8::String::new(scope, &fn_label("get", m.key)).unwrap();
                g_t.set_class_name(gn);
                let Some(g) = g_t.get_function(scope) else {
                    return;
                };
                desc.set(scope, k_get.into(), g.into());
                desc.set(scope, k_set.into(), v_undef);
                desc.set(scope, k_conf.into(), if is_conf { v_true } else { v_false });
            }
            _ => return,
        }

        let argv = [target.into(), key.into(), desc.into()];
        let _ = define_prop.call(scope, global.into(), &argv);
    };

    for ii in 0..reg.ifaces_len() {
        let Some(it) = reg.iface_at(ii) else {
            continue;
        };
        if !it.flags.contains(IfaceFlags::PATCH_MISSING_ONLY) {
            continue;
        }
        let cname = v8::String::new(scope, it.name).unwrap();
        let Some(ctor_v) = global.get(scope, cname.into()) else {
            continue;
        };
        let Some(ctor_fn) = as_fn(ctor_v) else {
            continue;
        };
        let ctor_obj: Local<v8::Object> = ctor_fn.into();
        if let Some(proto_obj) = ctor_obj.get(scope, proto_k.into()).and_then(as_obj) {
            let (p_start, p_len) = it.proto_members;
            for offset in 0..p_len {
                let midx = p_start + offset;
                if let Some(m) = reg.member_at(midx as usize) {
                    patch_one(scope, proto_obj, it.name, midx, &m, false);
                }
            }
        }
        let (s_start, s_len) = it.static_members;
        for offset in 0..s_len {
            let midx = s_start + offset;
            if let Some(m) = reg.member_at(midx as usize) {
                patch_one(scope, ctor_obj, it.name, midx, &m, true);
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
