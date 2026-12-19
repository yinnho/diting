//! Native Rust window surface & final sweep passes (Phase B3b Batch 1),
//! replacing 6 legacy JS files:
//! - `window_flags.js`, `window_identity.js`, `window_faces.js`
//! - `window_extras.js`, `window_accessors.js`, `native_final_sweep.js`

use super::convert::throw_type_error;
use super::finalize::{
    get_own_desc, get_proto, is_configurable, obj_helpers, own_prop_names, ObjHelpers,
};
use super::v8_util::{as_arr, as_fn, as_obj, as_str, idx_bool, istr, webidl_cb};
use v8::{FunctionCallbackInfo, Local, Name, PropertyAttribute};

pub(super) type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

pub(crate) fn window_external_refs() -> Vec<RawCb> {
    let mut refs: Vec<RawCb> = vec![
        cb_const_getter,
        cb_window_origin_get,
        cb_console_memory_get,
        cb_console_memory_set,
        cb_window_accessors,
        cb_win_acc_forward,
        cb_win_replaceable_set,
        super::event_subclasses::cb_post_click_activation_v2,
        super::finalize_sweeps::cb_win_slot_doc_get,
        super::finalize_sweeps::cb_win_slot_doc_set,
        super::trusted_types_sinks_d2::ext::cb_tt_node_text_content_set,
        super::trusted_types_sinks_d2::ext::cb_tt_node_append_child,
    ];
    refs.extend(super::domcore_node_d2::nodelevel_fast_external_refs());
    for cf in super::domcore_node_d2::nodelevel_fast_cfuncs() {
        push_fast_cfunc_refs(&mut refs, cf);
    }
    push_fast_cfunc_refs(&mut refs, &super::collections_static_nl::FAST_NL_LEN_GET);
    push_fast_cfunc_refs(&mut refs, &super::domcore_elem_d2::FAST_EL_CLASS_NAME_SET);
    push_fast_cfunc_refs(&mut refs, &super::domcore_elem_attr_d2::FAST_EL_SET_ATTR);
    push_fast_cfunc_refs(&mut refs, &super::domcore_elem_attr_d2::FAST_EL_HAS_ATTR);
    push_fast_cfunc_refs(
        &mut refs,
        &super::trusted_types_sinks_d2::ext::FAST_TT_NODE_TEXT_CONTENT_SET,
    );
    refs.extend(super::observable_d2::observable_d2_external_refs());
    refs
}

pub(super) fn alloc_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"__diting_patch_slots",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let arr = match global.get(scope, k.into()).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ =
                global.define_own_property(scope, k.into(), a.into(), PropertyAttribute::DONT_ENUM);
            a
        }
    };
    let idx = arr.length();
    arr.set_index(scope, idx, val);
    v8::Integer::new(scope, idx as i32).into()
}

pub(super) fn read_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if !idx_val.is_int32() {
        return Some(v8::Local::new(scope, idx_val));
    }
    let idx = idx_val.uint32_value(scope)?;
    if let Some(hit) = crate::dom_wrapper::cached_patch_slot(scope, idx as usize) {
        return Some(hit);
    }
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new_from_one_byte(
        scope,
        b"__diting_patch_slots",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let arr = as_arr(global.get(scope, k.into())?)?;
    let val = arr.get_index(scope, idx)?;
    if crate::dom_host::with_dom_host_ref(scope, |_| ()).is_some() {
        crate::dom_wrapper::store_patch_slot(scope, idx as usize, val);
    }
    Some(val)
}

pub(super) fn make_native_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let mut b = v8::Function::builder_raw(cb)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw);
    if let Some(d) = data {
        b = b.data(d);
    }
    let f = b.build(scope)?;
    let ns = v8::String::new(scope, name).unwrap();
    f.set_name(ns);
    Some(f)
}

/// `Sync` wrapper around immutable static `v8::fast_api::CFunctionInfo` so a
/// single process-wide address is shared between `build_fast` and snapshot
/// `external_references` (avoiding `const` rvalue promotion creating distinct
/// addresses per call site).
#[repr(transparent)]
pub(crate) struct SyncCFunctionInfo(pub(crate) v8::fast_api::CFunctionInfo);
// SAFETY: `CFunctionInfo` is immutable metadata read only by V8.
unsafe impl Sync for SyncCFunctionInfo {}

/// `Sync` wrapper around a 1-element static `[v8::fast_api::CFunction; 1]`.
#[repr(transparent)]
pub(crate) struct SyncCFunction(pub(crate) [v8::fast_api::CFunction; 1]);
// SAFETY: `CFunction` holds immutable static code & metadata pointers.
unsafe impl Sync for SyncCFunction {}

impl SyncCFunction {
    pub(crate) const fn new(
        address: *const std::ffi::c_void,
        info: &'static SyncCFunctionInfo,
    ) -> Self {
        Self([v8::fast_api::CFunction::new(address, &info.0)])
    }

    #[inline]
    pub(crate) fn as_slice(&'static self) -> &'static [v8::fast_api::CFunction] {
        &self.0
    }
}

/// Build a non-constructible native JS function with V8 Fast API overload(s).
/// Every `CFunction` in `overloads` MUST also have its `address()` and
/// `type_info()` registered in `window_external_refs()` for V8 snapshots.
pub(super) fn make_native_fn_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    overloads: &'static [v8::fast_api::CFunction],
    name: &str,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let mut b = v8::FunctionTemplate::builder_raw(cb)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tmpl = b.build_fast(scope, overloads);
    let f = tmpl.get_function(scope)?;
    let ns = v8::String::new(scope, name).unwrap();
    f.set_name(ns);
    Some(f)
}

/// Register all external-reference pointers of a static [`SyncCFunction`]
/// (`&CFunction`, `address()`, and `type_info()`) into the `RawCb` list
/// consumed by `dispatch::external_refs` (where `v8::ExternalReference` is a
/// pointer-sized C union overlapping `function`, `pointer`, and `type_info`).
/// V8 152 (crrev.com/c/7828135) stores the raw `v8::CFunction*` directly inside
/// `FunctionTemplateInfo`, so the `CFunction` pointer itself must also be listed.
pub(super) fn push_fast_cfunc_refs(refs: &mut Vec<RawCb>, cf: &'static SyncCFunction) {
    let cfunc = &cf.0[0];
    // SAFETY: `v8::ExternalReference` is a C union of single pointer-sized
    // fields (`function`, `pointer`, `type_info`). Storing these static
    // pointers through `RawCb` produces identical entries in V8's table.
    unsafe {
        refs.push(
            std::mem::transmute::<*const v8::fast_api::CFunction, RawCb>(
                cfunc as *const v8::fast_api::CFunction,
            ),
        );
        refs.push(std::mem::transmute::<*const std::ffi::c_void, RawCb>(
            cfunc.address(),
        ));
        refs.push(std::mem::transmute::<
            *const v8::fast_api::CFunctionInfo,
            RawCb,
        >(
            cfunc.type_info() as *const v8::fast_api::CFunctionInfo
        ));
    }
}

pub(super) fn new_weak_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k =
        v8::String::new_from_one_byte(scope, b"WeakMap", v8::NewStringType::Internalized).unwrap();
    let ctor = as_fn(global.get(scope, k.into())?)?;
    ctor.new_instance(scope, &[])
}

pub(super) fn wm_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let gk = v8::String::new_from_one_byte(scope, b"get", v8::NewStringType::Internalized).unwrap();
    let gfn = as_fn(wm.get(scope, gk.into())?)?;
    v8::tc_scope!(let tc, scope);
    gfn.call(tc, wm.into(), &[key])
}

pub(super) fn wm_set(
    scope: &mut v8::PinScope<'_, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    let sk = v8::String::new_from_one_byte(scope, b"set", v8::NewStringType::Internalized).unwrap();
    if let Some(sfn) = wm.get(scope, sk.into()).and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let _ = sfn.call(tc, wm.into(), &[key, val]);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn define_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<'_, v8::Object>,
    key: Local<'_, Name>,
    get: Option<Local<'_, v8::Function>>,
    set: Option<Local<'_, v8::Function>>,
    enumerable: bool,
    configurable: bool,
) {
    let desc = v8::Object::new(scope);
    let kg = istr(scope, b"get");
    let ks = istr(scope, b"set");
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();
    desc.set(scope, kg.into(), get.map(Into::into).unwrap_or(v_undef));
    desc.set(scope, ks.into(), set.map(Into::into).unwrap_or(v_undef));
    let ke = istr(scope, b"enumerable");
    let kc = istr(scope, b"configurable");
    desc.set(scope, ke.into(), v8::Boolean::new(scope, enumerable).into());
    desc.set(
        scope,
        kc.into(),
        v8::Boolean::new(scope, configurable).into(),
    );
    v8::tc_scope!(let tc, scope);
    let _ = h
        .def
        .call(tc, h.object.into(), &[obj.into(), key.into(), desc.into()]);
}

pub(crate) fn mark_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: Local<'_, v8::Function>,
) {
    let mk = istr(scope, b"__diting_markNative");
    if let Some(mfn) = global.get(scope, mk.into()).and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let _ = mfn.call(tc, global.into(), &[f.into()]);
    }
}

webidl_cb!(pub(super) fn cb_const_getter(scope, args, mut rv) {
    let d = args.data();
    if d.is_int32() {
        if let Some(v) = read_patch_slot(scope, d) {
            rv.set(v);
            return;
        }
    }
    rv.set(d);
});

/// Replaces `window_flags.js`: `crossOriginIsolated = false` + screen/scroll 0 constants.
pub fn apply_window_flags(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let coi = istr(scope, b"crossOriginIsolated");
    if !global.has(scope, coi.into()).unwrap_or(true) {
        let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
        let _ = global.define_own_property(
            scope,
            coi.into(),
            v_false,
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
    }
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    for name in [
        "screenX",
        "screenY",
        "screenLeft",
        "screenTop",
        "pageXOffset",
        "pageYOffset",
        "scrollX",
        "scrollY",
    ] {
        let k = v8::String::new(scope, name).unwrap();
        let _ = global.set(scope, k.into(), zero);
    }
}

/// Replaces `window_identity.js`: window/self/top/parent/frames aliases + frameElement/length.
pub fn apply_window_identity(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for name in ["window", "self", "top", "parent", "frames"] {
        let k = v8::String::new(scope, name).unwrap();
        let _ = global.set(scope, k.into(), global.into());
    }
    let fe = istr(scope, b"frameElement");
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let _ = global.set(scope, fe.into(), null_v);
    let len_k = istr(scope, b"length");
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let _ = global.set(scope, len_k.into(), zero);
}

/// Replaces `window_faces.js`: name/status writable strings + live origin/closed getters.
pub fn apply_window_faces(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let empty_s: Local<v8::Value> = v8::String::empty(scope).into();
    for name in ["name", "status"] {
        let k = v8::String::new(scope, name).unwrap();
        let _ = global.define_own_property(scope, k.into(), empty_s, PropertyAttribute::NONE);
    }
    if let Some(og) = make_native_fn(scope, cb_window_origin_get, "get origin", 0, None) {
        let ok: Local<Name> = istr(scope, b"origin").into();
        define_accessor(scope, &h, global, ok, Some(og), None, true, true);
    }
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    if let Some(cg) = make_native_fn(scope, cb_const_getter, "get closed", 0, Some(v_false)) {
        let ck: Local<Name> = istr(scope, b"closed").into();
        define_accessor(scope, &h, global, ck, Some(cg), None, true, true);
    }
}

webidl_cb!(fn cb_window_origin_get(scope, global, _, mut rv) {
    let lk = istr(scope, b"location");
    let ok = istr(scope, b"origin");
    let result = {
        v8::tc_scope!(let tc, scope);
        global
            .get(tc, lk.into())
            .and_then(as_obj)
            .and_then(|loc| loc.get(tc, ok.into()))
    };
    if let Some(val) = result {
        rv.set(val);
    } else {
        rv.set(istr(scope, b"null").into());
    }
});

/// Replaces `window_extras.js`: Window prototype chain, `location` own layout,
/// `globalThis[@@toStringTag]` cleanup, and `console` Chrome own layout.
pub fn apply_window_extras(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = istr(scope, b"value");
    let k_writ = istr(scope, b"writable");
    let k_enum = istr(scope, b"enumerable");
    let k_conf = istr(scope, b"configurable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();
    let tag_sym = v8::Symbol::get_to_string_tag(scope);

    // 1. Re-point __diting_namedHolder prototype to Window.prototype.
    let hk = istr(scope, b"__diting_namedHolder");
    if let (Some(holder), Some((_, win_proto))) = (
        global.get(scope, hk.into()).and_then(as_obj),
        get_proto(scope, global, "Window"),
    ) {
        if !holder.strict_equals(global.into()) && !win_proto.strict_equals(holder.into()) {
            v8::tc_scope!(let tc, scope);
            let _ = holder.set_prototype(tc, win_proto.into());
        }
    }

    // 2. `location` own layout.
    let lk = istr(scope, b"location");
    if let (Some(loc), Some((_, lp))) = (
        global.get(scope, lk.into()).and_then(as_obj),
        get_proto(scope, global, "Location"),
    ) {
        let already = loc
            .get_prototype(scope)
            .map(|p| p.strict_equals(lp.into()))
            .unwrap_or(false);
        if !already {
            const ORDER: &[&str] = &[
                "valueOf",
                "ancestorOrigins",
                "href",
                "origin",
                "protocol",
                "host",
                "hostname",
                "port",
                "pathname",
                "search",
                "hash",
                "assign",
                "reload",
                "replace",
                "toString",
            ];
            let own = own_prop_names(scope, &h, loc);
            let mut saved: std::collections::HashMap<String, Local<v8::Object>> =
                std::collections::HashMap::new();
            for k_str in &own {
                if k_str == "fragmentDirective" {
                    continue;
                }
                let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
                if let Some(d) = get_own_desc(scope, &h, loc, kn) {
                    saved.insert(k_str.clone(), d);
                }
            }
            if !saved.contains_key("valueOf") {
                if let Some((_, obj_proto)) = get_proto(scope, global, "Object") {
                    let vk = istr(scope, b"valueOf");
                    if let Some(vof) = obj_proto.get(scope, vk.into()) {
                        let d = v8::Object::new(scope);
                        d.set(scope, k_val.into(), vof);
                        d.set(scope, k_writ.into(), v_false);
                        d.set(scope, k_enum.into(), v_false);
                        d.set(scope, k_conf.into(), v_false);
                        saved.insert("valueOf".to_string(), d);
                    }
                }
            }
            if !saved.contains_key("ancestorOrigins") {
                let empty: Local<v8::Value> =
                    if let Some((_, dsl_proto)) = get_proto(scope, global, "DOMStringList") {
                        v8::Object::with_prototype_and_properties(scope, dsl_proto.into(), &[], &[])
                            .into()
                    } else {
                        let arr = v8::Array::new(scope, 0);
                        let _ = arr.set_integrity_level(scope, v8::IntegrityLevel::Frozen);
                        arr.into()
                    };
                let slot_idx = alloc_patch_slot(scope, global, empty);
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_const_getter,
                    "get ancestorOrigins",
                    0,
                    Some(slot_idx),
                ) {
                    let d = v8::Object::new(scope);
                    let kg = istr(scope, b"get");
                    let ks = istr(scope, b"set");
                    d.set(scope, kg.into(), gf.into());
                    d.set(scope, ks.into(), v_undef);
                    d.set(scope, k_enum.into(), v_true);
                    d.set(scope, k_conf.into(), v_false);
                    saved.insert("ancestorOrigins".to_string(), d);
                }
            }
            let tk: Local<Name> = tag_sym.into();
            if get_own_desc(scope, &h, loc, tk).is_some() {
                v8::tc_scope!(let tc, scope);
                let _ = loc.delete(tc, tk.into());
            }
            let mut deleted_all = true;
            for k_str in &own {
                let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
                v8::tc_scope!(let tc, scope);
                if loc.delete(tc, kn.into()).is_none() {
                    deleted_all = false;
                    break;
                }
            }
            if deleted_all {
                let _ = loc.set_prototype(scope, lp.into());
                for &k_str in ORDER {
                    if let Some(&d) = saved.get(k_str) {
                        d.set(scope, k_conf.into(), v_false);
                        if d.has_own_property(scope, k_writ.into()) == Some(true) {
                            d.set(scope, k_writ.into(), v_false);
                        }
                        let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
                        v8::tc_scope!(let tc, scope);
                        let _ = h
                            .def
                            .call(tc, h.object.into(), &[loc.into(), kn.into(), d.into()]);
                    }
                }
                let tp_sym: Local<Name> = v8::Symbol::get_to_primitive(scope).into();
                let tp_d = v8::Object::new(scope);
                tp_d.set(scope, k_val.into(), v_undef);
                tp_d.set(scope, k_writ.into(), v_false);
                tp_d.set(scope, k_enum.into(), v_false);
                tp_d.set(scope, k_conf.into(), v_false);
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = h.def.call(
                        tc,
                        h.object.into(),
                        &[loc.into(), tp_sym.into(), tp_d.into()],
                    );
                }
                if get_own_desc(scope, &h, lp, tk).is_none() {
                    let ld = v8::Object::new(scope);
                    ld.set(scope, k_val.into(), istr(scope, b"Location").into());
                    ld.set(scope, k_writ.into(), v_false);
                    ld.set(scope, k_enum.into(), v_false);
                    ld.set(scope, k_conf.into(), v_true);
                    v8::tc_scope!(let tc, scope);
                    let _ = h
                        .def
                        .call(tc, h.object.into(), &[lp.into(), tk.into(), ld.into()]);
                }
            }
        }
    }

    // 3. Delete own globalThis[Symbol.toStringTag] when Window.prototype carries it.
    let tk: Local<Name> = tag_sym.into();
    if let Some((_, win_proto)) = get_proto(scope, global, "Window") {
        if get_own_desc(scope, &h, global, tk).is_some()
            && get_own_desc(scope, &h, win_proto, tk).is_some()
        {
            v8::tc_scope!(let tc, scope);
            let _ = global.delete(tc, tk.into());
        }
    }

    // 4. `console` Chrome own layout.
    let ck = istr(scope, b"console");
    if let Some(cons) = global.get(scope, ck.into()).and_then(as_obj) {
        const ORDER: &[&str] = &[
            "debug",
            "error",
            "info",
            "log",
            "warn",
            "dir",
            "dirxml",
            "table",
            "trace",
            "group",
            "groupCollapsed",
            "groupEnd",
            "clear",
            "count",
            "countReset",
            "assert",
            "profile",
            "profileEnd",
            "time",
            "timeLog",
            "timeEnd",
            "timeStamp",
            "context",
            "createTask",
            "memory",
        ];
        let mut keep: std::collections::HashMap<&str, Local<v8::Object>> =
            std::collections::HashMap::new();
        for &k_str in ORDER {
            let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
            if let Some(d) = get_own_desc(scope, &h, cons, kn) {
                keep.insert(k_str, d);
            }
        }
        for &k_str in ORDER {
            if k_str == "memory" || keep.contains_key(k_str) {
                continue;
            }
            if let Some(nf) = make_native_fn(scope, cb_const_getter, k_str, 0, Some(v_undef)) {
                let d = v8::Object::new(scope);
                d.set(scope, k_val.into(), nf.into());
                d.set(scope, k_writ.into(), v_true);
                d.set(scope, k_enum.into(), v_true);
                d.set(scope, k_conf.into(), v_true);
                keep.insert(k_str, d);
            }
        }
        if let (Some(mf), Some(ms)) = (
            make_native_fn(scope, cb_console_memory_get, "get memory", 0, None),
            make_native_fn(scope, cb_console_memory_set, "set memory", 1, None),
        ) {
            let d = v8::Object::new(scope);
            let kg = istr(scope, b"get");
            let ks = istr(scope, b"set");
            d.set(scope, kg.into(), mf.into());
            d.set(scope, ks.into(), ms.into());
            d.set(scope, k_enum.into(), v_true);
            d.set(scope, k_conf.into(), v_true);
            keep.insert("memory", d);
        }
        for &k_str in ORDER {
            let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
            if get_own_desc(scope, &h, cons, kn).is_some() {
                v8::tc_scope!(let tc, scope);
                let _ = cons.delete(tc, kn.into());
            }
        }
        for &k_str in ORDER {
            if let Some(&d) = keep.get(k_str) {
                let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
                v8::tc_scope!(let tc, scope);
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[cons.into(), kn.into(), d.into()]);
            }
        }
        let td = v8::Object::new(scope);
        td.set(scope, k_val.into(), istr(scope, b"console").into());
        td.set(scope, k_writ.into(), v_false);
        td.set(scope, k_enum.into(), v_false);
        td.set(scope, k_conf.into(), v_true);
        v8::tc_scope!(let tc, scope);
        let _ = h
            .def
            .call(tc, h.object.into(), &[cons.into(), tk.into(), td.into()]);
    }

    // 5. WICG Observable API (`Observable`, `Subscriber`, `EventTarget.prototype.when`).
    super::observable_d2::install_observable(scope, global);
}

unsafe extern "C" fn cb_console_memory_set(_info: *const v8::FunctionCallbackInfo) {}

webidl_cb!(fn cb_console_memory_get(scope, global, _, mut rv) {
    let pk = istr(scope, b"performance");
    let mk = istr(scope, b"memory");
    if let Some(val) = global
        .get(scope, pk.into())
        .and_then(as_obj)
        .and_then(|perf| perf.get(scope, mk.into()))
    {
        rv.set(val);
    } else {
        rv.set_undefined();
    }
});

#[allow(clippy::too_many_arguments)]
fn apply_accessor_face<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
    given: Local<'_, v8::Object>,
    mut f: Local<'s, v8::Function>,
    want: &str,
    len: i32,
    can_swap: bool,
) -> Local<'s, v8::Function> {
    let want_s = v8::String::new(scope, want).unwrap();
    if let Some(had) = wm_get(scope, given, f.into()) {
        if !had.is_undefined() {
            if had.strict_equals(want_s.into()) || !can_swap {
                return f;
            }
            let slot_idx = alloc_patch_slot(scope, global, f.into());
            if let Some(wrapped) =
                make_native_fn(scope, cb_win_acc_forward, want, len, Some(slot_idx))
            {
                f = wrapped;
            }
        }
    }
    let k_name = istr(scope, b"name");
    let k_len = istr(scope, b"length");
    let k_val = istr(scope, b"value");
    let k_conf = istr(scope, b"configurable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let nd = v8::Object::new(scope);
    nd.set(scope, k_val.into(), want_s.into());
    nd.set(scope, k_conf.into(), v_true);
    {
        v8::tc_scope!(let tc, scope);
        let _ = h
            .def
            .call(tc, h.object.into(), &[f.into(), k_name.into(), nd.into()]);
    }
    let ld = v8::Object::new(scope);
    ld.set(scope, k_val.into(), v8::Integer::new(scope, len).into());
    ld.set(scope, k_conf.into(), v_true);
    {
        v8::tc_scope!(let tc, scope);
        let _ = h
            .def
            .call(tc, h.object.into(), &[f.into(), k_len.into(), ld.into()]);
    }
    mark_native(scope, global, f);
    wm_set(scope, given, f.into(), want_s.into());
    f
}

fn run_window_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    given: Local<v8::Object>,
) {
    const REPLACEABLE: &[&str] = &[
        "navigation",
        "locationbar",
        "menubar",
        "personalbar",
        "scrollbars",
        "statusbar",
        "toolbar",
        "origin",
        "external",
        "innerWidth",
        "innerHeight",
        "scrollX",
        "pageXOffset",
        "scrollY",
        "pageYOffset",
        "outerWidth",
        "outerHeight",
        "clientInformation",
        "scheduler",
        "viewport",
    ];
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_get = istr(scope, b"get");
    let k_set = istr(scope, b"set");
    let k_enum = istr(scope, b"enumerable");

    let names = own_prop_names(scope, &h, global);
    for n in names {
        if n.starts_with("__") {
            continue;
        }
        let k_str = v8::String::new(scope, &n).unwrap();
        let kn: Local<Name> = k_str.into();
        let Some(d) = get_own_desc(scope, &h, global, kn) else {
            continue;
        };
        let orig_get = d.get(scope, k_get.into()).and_then(as_fn);
        let orig_set = d.get(scope, k_set.into()).and_then(as_fn);
        if orig_get.is_none() && orig_set.is_none() {
            continue;
        }
        let conf = is_configurable(scope, d);
        let en = d
            .get(scope, k_enum.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);

        let mut set_fn = orig_set;
        if set_fn.is_none() && conf && REPLACEABLE.contains(&n.as_str()) {
            let keep_size = matches!(
                n.as_str(),
                "innerWidth" | "innerHeight" | "outerWidth" | "outerHeight"
            );
            let sdata = v8::Array::new(scope, 2);
            sdata.set_index(scope, 0, k_str.into());
            sdata.set_index(scope, 1, v8::Boolean::new(scope, keep_size).into());
            let slot_idx = alloc_patch_slot(scope, global, sdata.into());
            let sname = format!("set {n}");
            set_fn = make_native_fn(scope, cb_win_replaceable_set, &sname, 1, Some(slot_idx));
        }

        let nget = orig_get.map(|f| {
            apply_accessor_face(scope, global, &h, given, f, &format!("get {n}"), 0, conf)
        });
        let nset = set_fn.map(|f| {
            apply_accessor_face(scope, global, &h, given, f, &format!("set {n}"), 1, conf)
        });

        let get_changed = match (nget, orig_get) {
            (Some(a), Some(b)) => !a.strict_equals(b.into()),
            (None, None) => false,
            _ => true,
        };
        let set_changed = match (nset, orig_set) {
            (Some(a), Some(b)) => !a.strict_equals(b.into()),
            (None, None) => false,
            _ => true,
        };
        if (get_changed || set_changed) && conf {
            define_accessor(scope, &h, global, kn, nget, nset, en, true);
        }
    }
}

webidl_cb!(fn cb_window_accessors(scope, args) {
    let Some(given) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    run_window_accessors(scope, global, given);
});

webidl_cb!(fn cb_win_acc_forward(scope, args, mut rv) {
    let Some(inner) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        return;
    };
    let argc = args.length();
    let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        argv.push(args.get(i));
    }
    if let Some(res) = inner.call(scope, args.this().into(), &argv) {
        rv.set(res);
    }
});

webidl_cb!(fn cb_win_replaceable_set(scope, global, args) {
    if !args.this().strict_equals(global.into()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let keep_size = idx_bool(scope, data, 1);
    if keep_size {
        return;
    }
    if let Some(name) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<Name>::try_from(v).ok())
    {
        let _ = global.define_own_property(scope, name, args.get(0), PropertyAttribute::NONE);
    }
});

/// Replaces `window_accessors.js`: runs the window accessor normalization pass and
/// exposes `globalThis.__diting_window_accessors` backed by native [`cb_window_accessors`].
pub fn install_and_run_window_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) {
    let Some(given) = new_weak_map(scope, global) else {
        return;
    };
    run_window_accessors(scope, global, given);
    let slot_idx = alloc_patch_slot(scope, global, given.into());
    if let Some(f) = make_native_fn(
        scope,
        cb_window_accessors,
        "__diting_window_accessors",
        0,
        Some(slot_idx),
    ) {
        let k = istr(scope, b"__diting_window_accessors");
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
}

/// Replaces `native_final_sweep.js`: ensures every WebIDL constructor, prototype member,
/// window member, `chrome.*`, and `Intl.*` function has its Chrome `.name` and `[native code]`.
pub fn apply_native_final_sweep(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // Late spec-hardened overrides (must run after `apply_shape_fix` & `install_and_run_window_accessors`,
    // and right before the final native-string sweep).
    super::events_handlers_d1g::install_selection_on_handlers_overrides(scope, global);
    super::event_subclasses::install_click_activation_override(scope, global);

    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let mk = istr(scope, b"__diting_markNative");
    let Some(mark_fn) = global.get(scope, mk.into()).and_then(as_fn) else {
        return;
    };
    let Some((_, fn_proto)) = get_proto(scope, global, "Function") else {
        return;
    };
    let tsk = istr(scope, b"toString");
    let Some(to_str_fn) = fn_proto.get(scope, tsk.into()).and_then(as_fn) else {
        return;
    };

    let seen = v8::Set::new(scope);
    let k_name = istr(scope, b"name");
    let k_val = istr(scope, b"value");
    let k_get = istr(scope, b"get");
    let k_set = istr(scope, b"set");
    let k_proto = istr(scope, b"prototype");
    let k_conf = istr(scope, b"configurable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();

    let fix_and_mark =
        |scope: &mut v8::PinScope<'_, '_>, fn_v: Local<'_, v8::Function>, expected: &str| {
            if !expected.is_empty() {
                let cur = fn_v
                    .get(scope, k_name.into())
                    .and_then(as_str)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if matches!(cur.as_str(), "" | "get" | "set" | "value" | "Ctor") {
                    let nd = v8::Object::new(scope);
                    nd.set(
                        scope,
                        k_val.into(),
                        v8::String::new(scope, expected).unwrap().into(),
                    );
                    nd.set(scope, k_conf.into(), v_true);
                    v8::tc_scope!(let tc, scope);
                    let _ = h.def.call(
                        tc,
                        h.object.into(),
                        &[fn_v.into(), k_name.into(), nd.into()],
                    );
                }
            }
            let s = {
                v8::tc_scope!(let tc, scope);
                to_str_fn
                    .call(tc, fn_v.into(), &[])
                    .and_then(as_str)
                    .map(|st| st.to_rust_string_lossy(tc))
            };
            if let Some(s) = s {
                if !s.contains("[native code]") {
                    v8::tc_scope!(let tc, scope);
                    let _ = mark_fn.call(tc, global.into(), &[fn_v.into()]);
                }
            }
        };

    let sweep_obj = |scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, ctor: &str| {
        if seen.has(scope, obj.into()).unwrap_or(false) {
            return;
        }
        let _ = seen.add(scope, obj.into());
        let keys = own_prop_names(scope, &h, obj);
        for p in keys {
            if p.starts_with('_') || p.contains("diting") {
                continue;
            }
            let pk: Local<Name> = v8::String::new(scope, &p).unwrap().into();
            let Some(d) = get_own_desc(scope, &h, obj, pk) else {
                continue;
            };
            if let Some(fv) = d.get(scope, k_val.into()).and_then(as_fn) {
                let exp = if p == "constructor" && !ctor.is_empty() {
                    ctor
                } else {
                    p.as_str()
                };
                fix_and_mark(scope, fv, exp);
            }
            if let Some(gf) = d.get(scope, k_get.into()).and_then(as_fn) {
                fix_and_mark(scope, gf, &format!("get {p}"));
            }
            if let Some(sf) = d.get(scope, k_set.into()).and_then(as_fn) {
                fix_and_mark(scope, sf, &format!("set {p}"));
            }
        }
    };

    let gkeys = own_prop_names(scope, &h, global);
    for k in gkeys {
        if k.starts_with('_') || k.contains("diting") {
            continue;
        }
        let kn: Local<Name> = v8::String::new(scope, &k).unwrap().into();
        let Some(d) = get_own_desc(scope, &h, global, kn) else {
            continue;
        };
        if let Some(gf) = d.get(scope, k_get.into()).and_then(as_fn) {
            fix_and_mark(scope, gf, &format!("get {k}"));
        }
        if let Some(sf) = d.get(scope, k_set.into()).and_then(as_fn) {
            fix_and_mark(scope, sf, &format!("set {k}"));
        }
        if let Some(fv) = d.get(scope, k_val.into()).and_then(as_fn) {
            fix_and_mark(scope, fv, &k);
            if k.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()) {
                if let Some(proto) = fv.get(scope, k_proto.into()).and_then(as_obj) {
                    sweep_obj(scope, proto, &k);
                }
            }
        }
    }

    if let Some((_, win_proto)) = get_proto(scope, global, "Window") {
        sweep_obj(scope, win_proto, "Window");
    }
    let ch_k = istr(scope, b"chrome");
    if let Some(ch) = global.get(scope, ch_k.into()).and_then(as_obj) {
        sweep_obj(scope, ch, "");
        let app_k = istr(scope, b"app");
        if let Some(app) = ch.get(scope, app_k.into()).and_then(as_obj) {
            sweep_obj(scope, app, "");
        }
    }
    let intl_k = istr(scope, b"Intl");
    if let Some(intl) = global.get(scope, intl_k.into()).and_then(as_obj) {
        let ikeys = own_prop_names(scope, &h, intl);
        for k in ikeys {
            let kn = v8::String::new(scope, &k).unwrap();
            if let Some(fv) = intl.get(scope, kn.into()).and_then(as_fn) {
                fix_and_mark(scope, fv, &k);
                if let Some(proto) = fv.get(scope, k_proto.into()).and_then(as_obj) {
                    sweep_obj(scope, proto, &k);
                }
            }
        }
    }
}
