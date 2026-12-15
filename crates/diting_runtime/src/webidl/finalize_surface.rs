//! Native Rust global surface minting & prototype-chain wiring (Phase B3b-2),
//! replacing `global_surface.js` (91 KB / 1,494 lines) and `gen_globals_surface.py`.
//!
//! All callbacks follow the V8 152 snapshot invariant: `CallHandlerInfo::data`
//! carries only Smi indices (into `globalThis.__diting_patch_slots`) or primitives.

use super::convert::throw_type_error;
use super::finalize::{get_own_desc, get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, cb_const_getter, define_accessor, make_native_fn, new_weak_map,
    read_patch_slot, wm_set, RawCb,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

#[derive(Clone, Copy)]
pub struct ThrowCtorSpec {
    pub name: &'static str,
    pub len: u8,
    pub msg: &'static str,
}

#[derive(Clone, Copy)]
pub struct NamedLenSpec {
    pub name: &'static str,
    pub len: u8,
}

pub struct GlobalSurfaceSpec {
    pub throw_ctors: &'static [ThrowCtorSpec],
    pub ok_ctors: &'static [NamedLenSpec],
    pub methods: &'static [NamedLenSpec],
    pub const_tables: &'static [&'static str],
    pub obj_getters: &'static [(&'static str, &'static str)],
    pub et_chain: &'static [(&'static str, &'static str)],
    pub audit_chain: &'static [(&'static str, &'static str)],
    pub et_alias: &'static [(&'static str, &'static str)],
    pub et_singleton: &'static [(&'static str, &'static str)],
}

pub(crate) fn surface_external_refs() -> [RawCb; 7] {
    [
        cb_throw_ctor,
        cb_ok_ctor,
        cb_css_math_ctor,
        cb_client_info_get,
        cb_window_event_get,
        cb_window_event_set,
        cb_noop_setter,
    ]
}

fn new_weak_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakSet").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn ws_add(scope: &mut v8::PinScope<'_, '_>, ws: Local<'_, v8::Object>, val: Local<'_, v8::Value>) {
    let ak = v8::String::new(scope, "add").unwrap();
    if let Some(afn) = ws
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = afn.call(tc, ws.into(), &[val]);
    }
}

fn has_in_global(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = v8::String::new(scope, name).unwrap();
    v8::tc_scope!(let tc, scope);
    global.has(tc, k.into()).unwrap_or(true)
}

fn make_tagged_obj<'s>(scope: &mut v8::PinScope<'s, '_>, tag: &str) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let val: Local<v8::Value> = v8::String::new(scope, tag).unwrap().into();
    let _ = obj.define_own_property(
        scope,
        sym,
        val,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    obj
}

fn define_global_non_enum(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8::String::new(scope, name).unwrap();
    let _ = global.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

unsafe extern "C" fn cb_throw_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal constructor");
        return;
    };
    let name = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let min_args = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let msg = data
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "Illegal constructor".to_string());
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return;
    }
    if min_args <= 0 {
        throw_type_error(scope, &msg);
        return;
    }
    let argc = args.length();
    if argc < min_args {
        if argc == 0 {
            throw_type_error(scope, &msg);
        } else {
            let plural = if min_args > 1 { "s" } else { "" };
            throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{name}': {min_args} argument{plural} required, but only {argc} present."
                ),
            );
        }
        return;
    }
    if let Some(ctor_obj) = data
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = v8::String::new(scope, "prototype").unwrap();
        if let Some(proto) = ctor_obj.get(scope, pk.into()) {
            let obj = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
            rv.set(obj.into());
        }
    }
}

unsafe extern "C" fn cb_ok_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctor_obj) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor_obj.get(scope, pk.into()) {
        let obj = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
        rv.set(obj.into());
    }
}

unsafe extern "C" fn cb_css_math_ctor(info: *const FunctionCallbackInfo) {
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
    let name = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let min_args = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(1);
    let variadic = data
        .get_index(scope, 2)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let op_val = data
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::String::empty(scope).into());
    let Some(ctor_obj) = data
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let argc = args.length();
    if argc < min_args {
        if variadic {
            let msg = v8::String::new(
                scope,
                &format!("Failed to construct '{name}': Arguments can't be empty"),
            )
            .unwrap();
            let err = v8::Exception::syntax_error(scope, msg);
            scope.throw_exception(err);
        } else {
            let plural = if min_args > 1 { "s" } else { "" };
            throw_type_error(
                scope,
                &format!(
                    "Failed to construct '{name}': {min_args} argument{plural} required, but only {argc} present."
                ),
            );
        }
        return;
    }

    let global = scope.get_current_context().global(scope);
    let cnv_k = v8::String::new(scope, "CSSNumericValue").unwrap();
    let cnv_ctor = global
        .get(scope, cnv_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let cuv_k = v8::String::new(scope, "CSSUnitValue").unwrap();
    let cuv_ctor = global
        .get(scope, cuv_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let num_str: Local<v8::Value> = v8::String::new(scope, "number").unwrap().into();

    let kids = v8::Array::new(scope, argc);
    for i in 0..argc {
        let v = args.get(i);
        let is_cnv = if let (Ok(obj), Some(cnv)) = (Local::<v8::Object>::try_from(v), cnv_ctor) {
            obj.instance_of(scope, cnv).unwrap_or(false)
        } else {
            false
        };
        if is_cnv {
            kids.set_index(scope, i as u32, v);
            continue;
        }
        let Some(num) = v.number_value(scope) else {
            return;
        };
        if !num.is_finite() {
            throw_type_error(
                scope,
                &format!("Failed to construct '{name}': The provided double value is non-finite."),
            );
            return;
        }
        if let Some(cuv) = cuv_ctor {
            let n_v: Local<v8::Value> = v8::Number::new(scope, num).into();
            if let Some(inst) = cuv.new_instance(scope, &[n_v, num_str]) {
                kids.set_index(scope, i as u32, inst.into());
            } else {
                return;
            }
        }
    }

    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(proto) = ctor_obj.get(scope, pk.into()) else {
        return;
    };
    let o = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);

    let tom_k = v8::String::new(scope, "__ditingTOM").unwrap();
    let wm = match global
        .get(scope, tom_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(w) => w,
        None => {
            let Some(w) = new_weak_map(scope, global) else {
                rv.set(o.into());
                return;
            };
            let _ = global.set(scope, tom_k.into(), w.into());
            w
        }
    };
    let bag = v8::Object::new(scope);
    let kk = v8::String::new(scope, "kids").unwrap();
    let ok = v8::String::new(scope, "op").unwrap();
    bag.set(scope, kk.into(), kids.into());
    bag.set(scope, ok.into(), op_val);
    wm_set(scope, wm, o.into(), bag.into());
    rv.set(o.into());
}

unsafe extern "C" fn cb_client_info_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nk = v8::String::new(scope, "navigator").unwrap();
    if let Some(val) = global.get(scope, nk.into()) {
        rv.set(val);
    }
}

unsafe extern "C" fn cb_window_event_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(box_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(val) = box_arr.get_index(scope, 0) {
            rv.set(val);
            return;
        }
    }
    rv.set_undefined();
}

unsafe extern "C" fn cb_window_event_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(box_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        box_arr.set_index(scope, 0, args.get(0));
    }
}

unsafe extern "C" fn cb_noop_setter(_info: *const FunctionCallbackInfo) {}

fn relocate_window_proto_members(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &super::finalize::ObjHelpers<'_>,
) {
    let Some(p1_v) = global.get_prototype(scope) else {
        return;
    };
    let Ok(p1) = Local::<v8::Object>::try_from(p1_v) else {
        return;
    };
    let k_val = v8::String::new(scope, "value").unwrap();
    for k_str in ["addEventListener", "removeEventListener", "dispatchEvent"] {
        let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
        if let Some(d) = get_own_desc(scope, h, global, kn) {
            if let Some(fv) = d.get(scope, k_val.into()).filter(|v| v.is_function()) {
                let _ = global.delete(scope, kn.into());
                let _ = p1.define_own_property(scope, kn, fv, PropertyAttribute::NONE);
            }
        }
    }
    let ck: Local<Name> = v8::String::new(scope, "constructor").unwrap().into();
    let wk = v8::String::new(scope, "Window").unwrap();
    if let Some(win_ctor) = global.get(scope, wk.into()) {
        if has_in_global(scope, global, "constructor") {
            let _ = global.delete(scope, ck.into());
        }
        let _ = p1.define_own_property(scope, ck, win_ctor, PropertyAttribute::DONT_ENUM);
    }

    // Copy EventTarget trio onto _IframeWindow.prototype if not already present.
    if let Some((_, ip)) = get_proto(scope, global, "_IframeWindow") {
        let ael_k = v8::String::new(scope, "addEventListener").unwrap();
        let has_ael = ip
            .get(scope, ael_k.into())
            .map(|v| v.is_function())
            .unwrap_or(false);
        if !has_ael {
            for k_str in ["addEventListener", "removeEventListener", "dispatchEvent"] {
                let kn: Local<Name> = v8::String::new(scope, k_str).unwrap().into();
                if let Some(d) = get_own_desc(scope, h, p1, kn) {
                    if let Some(fv) = d.get(scope, k_val.into()) {
                        let _ = ip.define_own_property(scope, kn, fv, PropertyAttribute::NONE);
                    }
                }
            }
        }
    }
}

/// Replaces `global_surface.js`: relocates EventTarget trio, mints Chrome 157 stub
/// constructors/methods/singletons/CSSMath* ladders, and wires all prototype chains
/// and `[LegacyAlias]` pairs.
pub fn apply_global_surface(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    spec: &GlobalSurfaceSpec,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    relocate_window_proto_members(scope, global, &h);

    let stubs_ws = new_weak_set(scope, global);
    if let Some(ws) = stubs_ws {
        define_global_non_enum(scope, global, "__diting_stubs", ws.into());
    }

    // 1. Non-constructible (arity 0) and arity-checked constructible stub constructors.
    for row in spec.throw_ctors {
        if has_in_global(scope, global, row.name) {
            continue;
        }
        let name_s = v8::String::new(scope, row.name).unwrap();
        let msg_s: Local<v8::Value> = v8::String::new(scope, row.msg).unwrap().into();
        let data = v8::Array::new(scope, 4);
        data.set_index(scope, 0, name_s.into());
        data.set_index(scope, 1, v8::Integer::new(scope, i32::from(row.len)).into());
        data.set_index(scope, 2, msg_s);
        let slot_idx = alloc_patch_slot(scope, global, data.into());
        let tmpl = v8::FunctionTemplate::builder_raw(cb_throw_ctor)
            .data(slot_idx)
            .length(i32::from(row.len))
            .build(scope);
        tmpl.set_class_name(name_s);
        tmpl.read_only_prototype();
        if let Some(c) = tmpl.get_function(scope) {
            c.set_name(name_s);
            data.set_index(scope, 3, c.into());
            if let Some(ws) = stubs_ws {
                ws_add(scope, ws, c.into());
            }
            define_global_non_enum(scope, global, row.name, c.into());
        }
    }

    // 2. CSSMath* typed-om constructors (刀87/刀89).
    const CSSMATH: &[(&str, i32, i32, bool, &str)] = &[
        ("CSSMathClamp", 3, 3, false, "clamp"),
        ("CSSMathInvert", 1, 1, false, "invert"),
        ("CSSMathMax", 0, 1, true, "max"),
        ("CSSMathMin", 0, 1, true, "min"),
        ("CSSMathNegate", 1, 1, false, "negate"),
        ("CSSMathProduct", 0, 1, true, "product"),
        ("CSSMathSum", 0, 1, true, "sum"),
    ];
    for &(name, len, min_args, variadic, op) in CSSMATH {
        if has_in_global(scope, global, name) {
            continue;
        }
        let name_s = v8::String::new(scope, name).unwrap();
        let data = v8::Array::new(scope, 5);
        data.set_index(scope, 0, name_s.into());
        data.set_index(scope, 1, v8::Integer::new(scope, min_args).into());
        data.set_index(scope, 2, v8::Boolean::new(scope, variadic).into());
        data.set_index(scope, 3, v8::String::new(scope, op).unwrap().into());
        let slot_idx = alloc_patch_slot(scope, global, data.into());
        let tmpl = v8::FunctionTemplate::builder_raw(cb_css_math_ctor)
            .data(slot_idx)
            .length(len)
            .build(scope);
        tmpl.set_class_name(name_s);
        tmpl.read_only_prototype();
        if let Some(c) = tmpl.get_function(scope) {
            c.set_name(name_s);
            data.set_index(scope, 4, c.into());
            if let Some(ws) = stubs_ws {
                ws_add(scope, ws, c.into());
            }
            define_global_non_enum(scope, global, name, c.into());
        }
    }

    // 3. Constructible stub interfaces (`new X()` returns a branded instance).
    for row in spec.ok_ctors {
        if has_in_global(scope, global, row.name) {
            continue;
        }
        let slot_box = v8::Object::new(scope);
        let slot_idx = alloc_patch_slot(scope, global, slot_box.into());
        let tmpl = v8::FunctionTemplate::builder_raw(cb_ok_ctor)
            .data(slot_idx)
            .length(i32::from(row.len))
            .build(scope);
        let name_s = v8::String::new(scope, row.name).unwrap();
        tmpl.set_class_name(name_s);
        tmpl.read_only_prototype();
        if let Some(c) = tmpl.get_function(scope) {
            c.set_name(name_s);
            // Replace the placeholder box with the constructor itself in __diting_patch_slots.
            let pk = v8::String::new(scope, "__diting_patch_slots").unwrap();
            if let Some(arr) = global
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let Some(idx) = slot_idx.uint32_value(scope) {
                    arr.set_index(scope, idx, c.into());
                }
            }
            if let Some(ws) = stubs_ws {
                ws_add(scope, ws, c.into());
            }
            define_global_non_enum(scope, global, row.name, c.into());
        }
    }

    // 4. Non-constructible window methods (enumerable).
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();
    for row in spec.methods {
        if has_in_global(scope, global, row.name) {
            continue;
        }
        if let Some(f) = make_native_fn(
            scope,
            cb_const_getter,
            row.name,
            i32::from(row.len),
            Some(v_undef),
        ) {
            let k = v8::String::new(scope, row.name).unwrap();
            let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }

    // 5. Non-enumerable data objects (WebGPU flag-usage tables).
    for &name in spec.const_tables {
        if has_in_global(scope, global, name) {
            continue;
        }
        let obj = make_tagged_obj(scope, name);
        define_global_non_enum(scope, global, name, obj.into());
    }

    // 6. Enumerable getter singletons.
    let obj_proto = get_proto(scope, global, "Object").map(|(_, p)| p);
    for &(name, tag) in spec.obj_getters {
        if has_in_global(scope, global, name) {
            continue;
        }
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        let gname = format!("get {name}");
        if name == "clientInformation" {
            if let Some(gf) = make_native_fn(scope, cb_client_info_get, &gname, 0, None) {
                define_accessor(scope, &h, global, k, Some(gf), None, true, true);
            }
            continue;
        }
        let cls = if tag == "[object Navigator]" {
            name
        } else if tag.starts_with("[object ") && tag.ends_with(']') && tag.len() > 9 {
            &tag[8..tag.len() - 1]
        } else {
            name
        };
        let single = make_tagged_obj(scope, cls);
        if let Some((_, c_proto)) =
            get_proto(scope, global, cls).or_else(|| get_proto(scope, global, name))
        {
            let is_obj_proto = obj_proto
                .map(|op| c_proto.strict_equals(op.into()))
                .unwrap_or(false);
            if !is_obj_proto {
                v8::tc_scope!(let tc, scope);
                let _ = single.set_prototype(tc, c_proto.into());
            }
        }
        let slot_idx = alloc_patch_slot(scope, global, single.into());
        if let Some(gf) = make_native_fn(scope, cb_const_getter, &gname, 0, Some(slot_idx)) {
            define_accessor(scope, &h, global, k, Some(gf), None, true, true);
        }
    }

    // 7. Scalar window faces.
    if !has_in_global(scope, global, "credentialless") {
        let vf: Local<v8::Value> = v8::Boolean::new(scope, false).into();
        if let Some(gf) = make_native_fn(scope, cb_const_getter, "get credentialless", 0, Some(vf))
        {
            let k: Local<Name> = v8::String::new(scope, "credentialless").unwrap().into();
            define_accessor(scope, &h, global, k, Some(gf), None, true, true);
        }
    }
    if !has_in_global(scope, global, "originAgentCluster") {
        let vt: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        if let Some(gf) = make_native_fn(
            scope,
            cb_const_getter,
            "get originAgentCluster",
            0,
            Some(vt),
        ) {
            let k: Local<Name> = v8::String::new(scope, "originAgentCluster").unwrap().into();
            define_accessor(scope, &h, global, k, Some(gf), None, true, true);
        }
    }
    if !has_in_global(scope, global, "offscreenBuffering") {
        let vt: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        let gf = make_native_fn(
            scope,
            cb_const_getter,
            "get offscreenBuffering",
            0,
            Some(vt),
        );
        let sf = make_native_fn(scope, cb_noop_setter, "set offscreenBuffering", 1, None);
        if gf.is_some() && sf.is_some() {
            let k: Local<Name> = v8::String::new(scope, "offscreenBuffering").unwrap().into();
            define_accessor(scope, &h, global, k, gf, sf, false, true);
        }
    }
    if !has_in_global(scope, global, "event") {
        let box_arr = v8::Array::new(scope, 1);
        box_arr.set_index(scope, 0, v_undef);
        let slot_idx = alloc_patch_slot(scope, global, box_arr.into());
        let gf = make_native_fn(scope, cb_window_event_get, "get event", 0, Some(slot_idx));
        let sf = make_native_fn(scope, cb_window_event_set, "set event", 1, Some(slot_idx));
        if gf.is_some() && sf.is_some() {
            let k: Local<Name> = v8::String::new(scope, "event").unwrap().into();
            define_accessor(scope, &h, global, k, gf, sf, true, true);
        }
    }

    // 8. Prototype chains: EventTarget family + remaining shape-audit chains.
    for &(name, parent) in spec.et_chain.iter().chain(spec.audit_chain.iter()) {
        if let (Some((_, cp)), Some((_, pp))) = (
            get_proto(scope, global, name),
            get_proto(scope, global, parent),
        ) {
            v8::tc_scope!(let tc, scope);
            let _ = cp.set_prototype(tc, pp.into());
        }
    }

    // 9. [LegacyAlias] identical constructor twins.
    for &(alias, target) in spec.et_alias {
        let tk = v8::String::new(scope, target).unwrap();
        if let Some(c) = global.get(scope, tk.into()).filter(|v| v.is_function()) {
            define_global_non_enum(scope, global, alias, c);
        }
    }

    // 10. Singleton prototype links.
    for &(path, cls) in spec.et_singleton {
        let Some((_, c_proto)) = get_proto(scope, global, cls) else {
            continue;
        };
        let mut cur: Local<v8::Value> = global.into();
        let mut ok = true;
        for seg in path.split('.') {
            let Ok(obj) = Local::<v8::Object>::try_from(cur) else {
                ok = false;
                break;
            };
            let sk = v8::String::new(scope, seg).unwrap();
            v8::tc_scope!(let tc, scope);
            match obj.get(tc, sk.into()) {
                Some(v) if !v.is_null_or_undefined() => cur = v,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            if let Ok(obj) = Local::<v8::Object>::try_from(cur) {
                v8::tc_scope!(let tc, scope);
                let _ = obj.set_prototype(tc, c_proto.into());
            }
        }
    }
}
