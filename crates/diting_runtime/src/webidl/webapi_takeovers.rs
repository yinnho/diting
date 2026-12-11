//! Native Rust implementations of post-surface Web API takeovers (Phase D1a).
//!
//! Retires 6 top-level JS files:
//! - `range_lift.js` (`AbstractRange` / `NodeRange` property lift)
//! - `native_clone.js` (`__diting_clone_hooks` for `DOMRect*`/`DOMPoint*`/`DOMException`)
//! - `videoframe_gaps.js` (`VideoColorSpace`)
//! - `idb_gaps.js` (`IDBVersionChangeEvent`)
//! - `interest_for.js` (`interestForElement` on 4 interfaces)
//! - `text_cue.js` (`TextTrackCue.prototype` accessors over `__diting_cueState`)

use super::convert::{fail, illegal_invocation as illegal};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, has_own};
use super::value_families::{
    define_method_on, is_instance_of_global, reflect_construct, require_args, require_new,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn webapi_takeovers_external_refs() -> [RawCb; 12] {
    [
        cb_range_lift_get,
        cb_native_clone_hook,
        cb_vcs_ctor,
        cb_vcs_get,
        cb_vcs_to_json,
        cb_idb_ev_ctor,
        cb_idb_ev_get,
        cb_interest_get,
        cb_interest_set,
        cb_ttc_get,
        cb_ttc_set,
        cb_ttc_track_get,
    ]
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

fn make_ctor_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let b = v8::Function::builder_raw(cb)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Allow);
    let b = match data {
        Some(d) => b.data(d),
        None => b,
    };
    let f = b.build(scope)?;
    let nk = v8::String::new(scope, "name").unwrap();
    let nv = v8::String::new(scope, name).unwrap();
    let _ = f.define_own_property(
        scope,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    Some(f)
}

// ---------------------------------------------------------------------------
// 1. range_lift.js
// ---------------------------------------------------------------------------

// 0=startContainer, 1=startOffset, 2=endContainer, 3=endOffset, 4=collapsed
unsafe extern "C" fn cb_range_lift_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0..=3 => {
            let prop = match tag {
                0 => "_sc",
                1 => "_so",
                2 => "_ec",
                _ => "_eo",
            };
            let k = v8::String::new(scope, prop).unwrap();
            if let Some(v) = this.get(scope, k.into()) {
                rv.set(v);
            }
        }
        4 => {
            let sck = v8::String::new(scope, "_sc").unwrap();
            let eck = v8::String::new(scope, "_ec").unwrap();
            let sok = v8::String::new(scope, "_so").unwrap();
            let eok = v8::String::new(scope, "_eo").unwrap();
            let a = this
                .get(scope, sck.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let b = this
                .get(scope, eck.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let so = this
                .get(scope, sok.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let eo = this
                .get(scope, eok.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let same_node = if a.strict_equals(b) {
                true
            } else if let (Ok(ao), Ok(bo)) = (
                Local::<v8::Object>::try_from(a),
                Local::<v8::Object>::try_from(b),
            ) {
                let nk = v8::String::new(scope, "_nid").unwrap();
                match (ao.get(scope, nk.into()), bo.get(scope, nk.into())) {
                    (Some(x), Some(y)) => x.strict_equals(y),
                    _ => false,
                }
            } else {
                false
            };
            let res = same_node && so.strict_equals(eo);
            rv.set(v8::Boolean::new(scope, res).into());
        }
        _ => {}
    }
}

pub fn install_range_lift(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(ar) = get_proto(scope, global, "AbstractRange") else {
        return;
    };
    for (name, tag) in [("startOffset", 1), ("endOffset", 3), ("collapsed", 4)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let g = make_native_fn(scope, cb_range_lift_get, name, 0, Some(d));
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, ar, k, g, None, true, true);
    }
    for name in ["startContainer", "endContainer"] {
        let k = v8::String::new(scope, name).unwrap();
        let _ = ar.delete(scope, k.into());
    }
    if let Some(nr) = get_proto(scope, global, "NodeRange") {
        for (name, tag) in [("startContainer", 0), ("endContainer", 2)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
            let g = make_native_fn(scope, cb_range_lift_get, name, 0, Some(d));
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, nr, k, g, None, true, true);
        }
    }
    for cname in ["Range", "StaticRange"] {
        if let Some(p) = get_proto(scope, global, cname) {
            for kname in [
                "startContainer",
                "startOffset",
                "endContainer",
                "endOffset",
                "collapsed",
            ] {
                let k = v8::String::new(scope, kname).unwrap();
                let _ = p.delete(scope, k.into());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. native_clone.js
// ---------------------------------------------------------------------------

// data: [kind (0=rect, 1=point, 2=domexc), ctor]
unsafe extern "C" fn cb_native_clone_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let kind = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctor) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let src_v = args.get(0);
    let seen = Local::<v8::Map>::try_from(args.get(1)).ok();
    if let Some(m) = seen {
        if m.has(scope, src_v) == Some(true) {
            if let Some(v) = m.get(scope, src_v) {
                ReturnValue::from_function_callback_info(info).set(v);
                return;
            }
        }
    }
    let Ok(src) = Local::<v8::Object>::try_from(src_v) else {
        return;
    };
    fn getp<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        src: Local<v8::Object>,
        k: &str,
    ) -> Local<'s, v8::Value> {
        let ks = v8::String::new(sc, k).unwrap();
        src.get(sc, ks.into())
            .unwrap_or_else(|| v8::undefined(sc).into())
    }
    let copy = match kind {
        0 => {
            let x = getp(scope, src, "x");
            let y = getp(scope, src, "y");
            let w = getp(scope, src, "width");
            let h = getp(scope, src, "height");
            ctor.new_instance(scope, &[x, y, w, h])
        }
        1 => {
            let x = getp(scope, src, "x");
            let y = getp(scope, src, "y");
            let z = getp(scope, src, "z");
            let w = getp(scope, src, "w");
            ctor.new_instance(scope, &[x, y, z, w])
        }
        2 => {
            let m = getp(scope, src, "message");
            let n = getp(scope, src, "name");
            ctor.new_instance(scope, &[m, n])
        }
        _ => None,
    };
    if let Some(c) = copy {
        if let Some(m) = seen {
            let _ = m.set(scope, src_v, c.into());
        }
        ReturnValue::from_function_callback_info(info).set(c.into());
    }
}

pub fn install_native_clone_hooks(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let hk = v8::String::new(scope, "__diting_clone_hooks").unwrap();
    let hooks = match global
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            global.set(scope, hk.into(), o.into());
            o
        }
    };
    for (name, kind) in [
        ("DOMRect", 0),
        ("DOMRectReadOnly", 0),
        ("DOMPoint", 1),
        ("DOMPointReadOnly", 1),
        ("DOMException", 2),
    ] {
        let k = v8::String::new(scope, name).unwrap();
        let Some(ctor) = global
            .get(scope, k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        let pair = v8::Array::new(scope, 2);
        let kv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
        pair.set_index(scope, 0, kv);
        pair.set_index(scope, 1, ctor.into());
        let slot = alloc_patch_slot(scope, global, pair.into());
        if let Some(f) = make_native_fn(scope, cb_native_clone_hook, "", 2, Some(slot)) {
            hooks.set(scope, k.into(), f.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 3. videoframe_gaps.js (VideoColorSpace)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_vcs_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(store) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let d = v8::Object::new(scope);
    let nul: Local<v8::Value> = v8::null(scope).into();
    for k in ["fullRange", "matrix", "primaries", "transfer"] {
        let ks = v8::String::new(scope, k).unwrap();
        d.set(scope, ks.into(), nul);
    }
    if let Ok(init) = Local::<v8::Object>::try_from(args.get(0)) {
        let fk = v8::String::new(scope, "fullRange").unwrap();
        if let Some(v) = init.get(scope, fk.into()) {
            if !v.is_null_or_undefined() {
                let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
                d.set(scope, fk.into(), bv);
            }
        }
        for k in ["matrix", "primaries", "transfer"] {
            let ks = v8::String::new(scope, k).unwrap();
            if let Some(v) = init.get(scope, ks.into()) {
                if !v.is_null_or_undefined() {
                    d.set(scope, ks.into(), v);
                }
            }
        }
    }
    let this = args.this();
    wm_set(scope, store, this.into(), d.into());
}

unsafe extern "C" fn cb_vcs_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(prop) = pair.get_index(scope, 0) else {
        return;
    };
    let Some(store) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(d) = wm_get(scope, store, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    if let Some(v) = d.get(scope, prop) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_vcs_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(store) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(d) = wm_get(scope, store, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let out = v8::Object::new(scope);
    for k in ["fullRange", "matrix", "primaries", "transfer"] {
        let ks = v8::String::new(scope, k).unwrap();
        if let Some(v) = d.get(scope, ks.into()) {
            out.set(scope, ks.into(), v);
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

pub fn install_video_color_space(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(proto) = get_proto(scope, global, "VideoColorSpace") else {
        return;
    };
    let Some(store) = new_wm(scope, global) else {
        return;
    };
    let sslot = alloc_patch_slot(scope, global, store.into());
    let Some(ctor) = make_ctor_fn(scope, cb_vcs_ctor, "VideoColorSpace", 0, Some(sslot)) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    ctor.set(scope, pk.into(), proto.into());
    for k in ["primaries", "transfer", "matrix", "fullRange"] {
        let pair = v8::Array::new(scope, 2);
        let ks = v8::String::new(scope, k).unwrap();
        pair.set_index(scope, 0, ks.into());
        pair.set_index(scope, 1, store.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        let g = make_native_fn(scope, cb_vcs_get, &format!("get {k}"), 0, Some(pslot));
        let kn: Local<Name> = ks.into();
        define_accessor(scope, &h, proto, kn, g, None, true, true);
    }
    define_method_on(scope, proto, "toJSON", 0, cb_vcs_to_json, Some(sslot));
    let ck = v8::String::new(scope, "VideoColorSpace").unwrap();
    let _ = global.define_own_property(scope, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
}

// ---------------------------------------------------------------------------
// 4. idb_gaps.js (IDBVersionChangeEvent)
// ---------------------------------------------------------------------------

fn idb_u64(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, m: &str) -> Option<f64> {
    let n = v.number_value(scope)?.trunc();
    if n.is_nan() || !(0.0..=18446744073709551615.0).contains(&n) {
        fail(
            scope,
            &format!("Failed to read the '{m}' property from 'IDBVersionChangeEventInit': Value is outside the 'unsigned long long' value range."),
            Some("Failed to construct 'IDBVersionChangeEvent'"),
        );
        return None;
    }
    Some(n)
}

unsafe extern "C" fn cb_idb_ev_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = "Failed to construct 'IDBVersionChangeEvent'";
    if !require_new(scope, &args, pre) {
        return;
    }
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(store) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ev) = reflect_construct(
        scope,
        global,
        "Event",
        &[args.get(0), args.get(1)],
        args.new_target(),
    ) else {
        return;
    };
    let init_arg = args.get(1);
    if !init_arg.is_null_or_undefined() && !init_arg.is_object() {
        fail(
            scope,
            "parameter 2 ('eventInitDict') is not an object.",
            Some(pre),
        );
        return;
    }
    let mut old_v = 0.0f64;
    let mut new_v: Option<f64> = None;
    if let Ok(init) = Local::<v8::Object>::try_from(init_arg) {
        let nk = v8::String::new(scope, "newVersion").unwrap();
        let Some(v) = init.get(scope, nk.into()) else {
            return;
        };
        if !v.is_null_or_undefined() {
            let Some(n) = idb_u64(scope, v, "newVersion") else {
                return;
            };
            new_v = Some(n);
        }
        let ok = v8::String::new(scope, "oldVersion").unwrap();
        let Some(v) = init.get(scope, ok.into()) else {
            return;
        };
        if !v.is_undefined() {
            let Some(n) = idb_u64(scope, v, "oldVersion") else {
                return;
            };
            old_v = n;
        }
    }
    let slot = v8::Object::new(scope);
    let ok = v8::String::new(scope, "oldV").unwrap();
    let nk = v8::String::new(scope, "newV").unwrap();
    let ov: Local<v8::Value> = v8::Number::new(scope, old_v).into();
    let nv: Local<v8::Value> = match new_v {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    slot.set(scope, ok.into(), ov);
    slot.set(scope, nk.into(), nv);
    wm_set(scope, store, ev, slot.into());
    ReturnValue::from_function_callback_info(info).set(ev);
}

// 0=oldVersion, 1=newVersion, 2=dataLoss, 3=dataLossMessage
unsafe extern "C" fn cb_idb_ev_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(store) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = wm_get(scope, store, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => {
            let k = v8::String::new(scope, "oldV").unwrap();
            if let Some(v) = s.get(scope, k.into()) {
                rv.set(v);
            }
        }
        1 => {
            let k = v8::String::new(scope, "newV").unwrap();
            if let Some(v) = s.get(scope, k.into()) {
                rv.set(v);
            }
        }
        2 => rv.set(v8::String::new(scope, "none").unwrap().into()),
        3 => rv.set(v8::String::empty(scope).into()),
        _ => {}
    }
}

pub fn install_idb_version_change_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(proto) = get_proto(scope, global, "IDBVersionChangeEvent") else {
        return;
    };
    let ek = v8::String::new(scope, "Event").unwrap();
    let Some(ev_ctor) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(store) = new_wm(scope, global) else {
        return;
    };
    let sslot = alloc_patch_slot(scope, global, store.into());
    let Some(ctor) = make_ctor_fn(
        scope,
        cb_idb_ev_ctor,
        "IDBVersionChangeEvent",
        1,
        Some(sslot),
    ) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    ctor.set(scope, pk.into(), proto.into());
    let ck = v8::String::new(scope, "constructor").unwrap();
    let _ = proto.define_own_property(scope, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    let _ = ctor.set_prototype(scope, ev_ctor.into());
    for (name, tag) in [
        ("oldVersion", 0),
        ("newVersion", 1),
        ("dataLoss", 2),
        ("dataLossMessage", 3),
    ] {
        let pair = v8::Array::new(scope, 2);
        let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        pair.set_index(scope, 0, tv);
        pair.set_index(scope, 1, store.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        let g = make_native_fn(scope, cb_idb_ev_get, &format!("get {name}"), 0, Some(pslot));
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, proto, k, g, None, true, true);
    }
    let ik = v8::String::new(scope, "IDBVersionChangeEvent").unwrap();
    let _ = global.define_own_property(scope, ik.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
}

// ---------------------------------------------------------------------------
// 5. interest_for.js (interestForElement)
// ---------------------------------------------------------------------------

// data: [iname_str, assoc_wm]
unsafe extern "C" fn cb_interest_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let iname = pair
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(assoc) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), &iname) {
        illegal(scope);
        return;
    }
    let mut rv = ReturnValue::from_function_callback_info(info);
    let gak = v8::String::new(scope, "getAttribute").unwrap();
    let attr_v = this
        .get(scope, gak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| {
            let ak = v8::String::new(scope, "interestfor").unwrap();
            f.call(scope, this.into(), &[ak.into()])
        });
    let Some(av) = attr_v else {
        rv.set(v8::null(scope).into());
        return;
    };
    if av.is_null() {
        rv.set(v8::null(scope).into());
        return;
    }
    let id = av.to_rust_string_lossy(scope);
    if id.is_empty() {
        if let Some(a) = wm_get(scope, assoc, this.into()) {
            if !a.is_null_or_undefined() {
                rv.set(a);
                return;
            }
        }
        rv.set(v8::null(scope).into());
        return;
    }
    let grk = v8::String::new(scope, "getRootNode").unwrap();
    let root = this
        .get(scope, grk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, this.into(), &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(r) = root {
        let gebi_k = v8::String::new(scope, "getElementById").unwrap();
        if let Some(gebi) = r
            .get(scope, gebi_k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let idv = v8::String::new(scope, &id).unwrap();
            if let Some(hit) = gebi.call(scope, r.into(), &[idv.into()]) {
                if !hit.is_null_or_undefined() {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_interest_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let iname = pair
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(assoc) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), &iname) {
        illegal(scope);
        return;
    }
    let v = args.get(0);
    let ak = v8::String::new(scope, "interestfor").unwrap();
    if v.is_null_or_undefined() {
        let dk = v8::String::new(scope, "delete").unwrap();
        if let Some(df) = assoc
            .get(scope, dk.into())
            .and_then(|x| Local::<v8::Function>::try_from(x).ok())
        {
            let _ = df.call(scope, assoc.into(), &[this.into()]);
        }
        let rak = v8::String::new(scope, "removeAttribute").unwrap();
        if let Some(rf) = this
            .get(scope, rak.into())
            .and_then(|x| Local::<v8::Function>::try_from(x).ok())
        {
            let _ = rf.call(scope, this.into(), &[ak.into()]);
        }
        return;
    }
    if !is_instance_of_global(scope, global, v, "Element") {
        fail(
            scope,
            "Failed to convert value to 'Element'.",
            Some(&format!(
                "Failed to set the 'interestForElement' property on '{iname}'"
            )),
        );
        return;
    }
    wm_set(scope, assoc, this.into(), v);
    let sak = v8::String::new(scope, "setAttribute").unwrap();
    if let Some(sf) = this
        .get(scope, sak.into())
        .and_then(|x| Local::<v8::Function>::try_from(x).ok())
    {
        let ev = v8::String::empty(scope);
        let _ = sf.call(scope, this.into(), &[ak.into(), ev.into()]);
    }
}

pub fn install_interest_for(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(assoc) = new_wm(scope, global) else {
        return;
    };
    for iname in [
        "HTMLAnchorElement",
        "HTMLAreaElement",
        "HTMLButtonElement",
        "SVGAElement",
    ] {
        let Some(proto) = get_proto(scope, global, iname) else {
            continue;
        };
        if has_own(scope, proto, "interestForElement") {
            continue;
        }
        let pair = v8::Array::new(scope, 2);
        let ns = v8::String::new(scope, iname).unwrap();
        pair.set_index(scope, 0, ns.into());
        pair.set_index(scope, 1, assoc.into());
        let slot = alloc_patch_slot(scope, global, pair.into());
        let g = make_native_fn(
            scope,
            cb_interest_get,
            "get interestForElement",
            0,
            Some(slot),
        );
        let s = make_native_fn(
            scope,
            cb_interest_set,
            "set interestForElement",
            1,
            Some(slot),
        );
        let k: Local<Name> = v8::String::new(scope, "interestForElement").unwrap().into();
        define_accessor(scope, &h, proto, k, g, s, true, true);
    }
}

// ---------------------------------------------------------------------------
// 6. text_cue.js (TextTrackCue)
// ---------------------------------------------------------------------------

fn cue_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if !this.is_object() {
        illegal(scope);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new(scope, "__diting_cueState").unwrap();
    let wm = global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let s = wm
        .and_then(|w| wm_get(scope, w, this))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if s.is_none() {
        illegal(scope);
    }
    s
}

unsafe extern "C" fn cb_ttc_track_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if cue_slot(scope, args.this().into()).is_none() {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

// 0=id, 1=startTime, 2=endTime, 3=pauseOnExit
unsafe extern "C" fn cb_ttc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s) = cue_slot(scope, args.this().into()) else {
        return;
    };
    let prop = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => "id",
        1 => "startTime",
        2 => "endTime",
        3 => "pauseOnExit",
        _ => return,
    };
    let k = v8::String::new(scope, prop).unwrap();
    if let Some(v) = s.get(scope, k.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_ttc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s) = cue_slot(scope, args.this().into()) else {
        return;
    };
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let v = args.get(0);
    match tag {
        0 => {
            let Some(sv) = v.to_string(scope) else {
                return;
            };
            let k = v8::String::new(scope, "id").unwrap();
            s.set(scope, k.into(), sv.into());
        }
        1 => {
            let Some(n) = v.number_value(scope) else {
                return;
            };
            if !n.is_finite() {
                fail(
                    scope,
                    "The provided double value is non-finite.",
                    Some("Failed to set the 'startTime' property on 'TextTrackCue'"),
                );
                return;
            }
            let k = v8::String::new(scope, "startTime").unwrap();
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            s.set(scope, k.into(), nv);
        }
        2 => {
            let Some(n) = v.number_value(scope) else {
                return;
            };
            if n.is_nan() {
                fail(
                    scope,
                    "The provided double value is non-finite.",
                    Some("Failed to set the 'endTime' property on 'TextTrackCue'"),
                );
                return;
            }
            let k = v8::String::new(scope, "endTime").unwrap();
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            s.set(scope, k.into(), nv);
        }
        3 => {
            let k = v8::String::new(scope, "pauseOnExit").unwrap();
            let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
            s.set(scope, k.into(), bv);
        }
        _ => {}
    }
}

pub fn install_text_cue(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(tp) = get_proto(scope, global, "TextTrackCue") else {
        return;
    };
    let ek = v8::String::new(scope, "enumerable").unwrap();
    let ck = v8::String::new(scope, "configurable").unwrap();
    let flags = |sc: &mut v8::PinScope<'_, '_>, name: &str| {
        if let Some(d) = get_own_desc(sc, &h, tp, name) {
            let e = d
                .get(sc, ek.into())
                .map(|v| v.boolean_value(sc))
                .unwrap_or(true);
            let c = d
                .get(sc, ck.into())
                .map(|v| v.boolean_value(sc))
                .unwrap_or(true);
            (e, c)
        } else {
            (true, true)
        }
    };
    let (e, c) = flags(scope, "track");
    let g = make_native_fn(scope, cb_ttc_track_get, "get track", 0, None);
    let tk: Local<Name> = v8::String::new(scope, "track").unwrap().into();
    define_accessor(scope, &h, tp, tk, g, None, e, c);

    for (name, tag) in [
        ("id", 0),
        ("startTime", 1),
        ("endTime", 2),
        ("pauseOnExit", 3),
    ] {
        let (e, c) = flags(scope, name);
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let g = make_native_fn(scope, cb_ttc_get, &format!("get {name}"), 0, Some(d));
        let s = make_native_fn(scope, cb_ttc_set, &format!("set {name}"), 1, Some(d));
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, tp, k, g, s, e, c);
    }
}
