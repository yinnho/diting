//! Per-world WebIDL wrapper membrane for CDP isolated worlds (`Page.createIsolatedWorld`)
//! plus constructible `NavigateEvent`.
//!
//! Keeps main-world and isolated-world wrappers for `Navigation`,
//! `NavigationHistoryEntry`, `History`, `Document`, `Element`, `AbortSignal`,
//! `FormData`, `File`, and cross-world `Event` views strictly isolated from
//! author expandos and own-property method overrides while sharing live native
//! backing state. Zero cost when no isolated world is created (initialized
//! lazily on first read of `globalThis.__diting_iso_worlds`) with zero
//! `v8::Script::compile` calls.

#[path = "world_membrane_ops.rs"]
mod ops;

use v8::{self, Local, Name, PropertyAttribute, PropertyDescriptor};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{make_native_fn, RawCb};
use super::v8_util::{
    as_arr, as_fn, as_obj, cb_noop, cb_ret_data, get_proto, idx_arr, idx_bool, idx_fn, idx_i32,
    idx_obj, prop_bool, prop_fn, prop_obj, webidl_cb,
};
use crate::native::event;

crate::webidl::v8_util::ext_refs!(=>
    cb_nav_ev_ctor, cb_nav_ev_prop_get, cb_iso_worlds_get, cb_iso_worlds_set,
    cb_wm_entry_get_state, cb_entry_prop_get, cb_sig_op, cb_hist_proxy_get, cb_hist_proxy_set,
    cb_hist_method_call, cb_doc_proxy_get, cb_doc_proxy_set, cb_doc_method_call,
    cb_backing_proxy_set, ops::cb_file_op, ops::cb_fd_op, ops::cb_fd_iter_next,
    ops::cb_fd_foreach_cb, ops::cb_el_proxy_get, ops::cb_el_proxy_set, ops::cb_el_proxy_get_proto,
    ops::cb_el_method_call, ops::cb_el_listener_wrap, ops::cb_ev_view_op, ops::cb_wrapped_listener,
    ops::cb_nav_op,
);

// MembraneState (`ms`) V8 Array slot layout.
const MS_REAL_NAV: u32 = 0;
const MS_REAL_HIST: u32 = 1;
const MS_REAL_DOC: u32 = 2;
const MS_UNWRAP_MAP: u32 = 3;
const MS_WORLDS: u32 = 4;
const MS_DISPATCH_STACK: u32 = 5;
const MS_ORIG_ET_ADD: u32 = 6;
const MS_ORIG_ET_REM: u32 = 7;
const MS_ORIG_ET_DISP: u32 = 8;
const MS_ORIG_EV_PREVENT: u32 = 9;
const MS_ORIG_EV_STOP: u32 = 10;
const MS_ORIG_EV_STOP_IMM: u32 = 11;
const MS_ORIG_NAV_ADD: u32 = 12;
const MS_ORIG_NAV_REM: u32 = 13;
const MS_ORIG_NAV_DISP: u32 = 14;
const MS_ORIG_NAV_ENTRIES: u32 = 15;
const MS_ORIG_NAV_CUR_GET: u32 = 16;
const MS_ORIG_NAV_UPD: u32 = 17;
const MS_ORIG_NAV_NAVIGATE: u32 = 18;
const MS_ORIG_NAV_RELOAD: u32 = 19;
const MS_ORIG_NAV_TRAVERSE: u32 = 20;
const MS_ORIG_NAV_BACK: u32 = 21;
const MS_ORIG_NAV_FWD: u32 = 22;
const MS_ORIG_FD_GET: u32 = 23;
const MS_ORIG_FD_GET_ALL: u32 = 24;
const MS_ORIG_FD_SET: u32 = 25;
const MS_ORIG_FD_APPEND: u32 = 26;
const MS_ORIG_FD_DELETE: u32 = 27;
const MS_ORIG_FD_HAS: u32 = 28;
const MS_ORIG_FD_ENTRIES: u32 = 29;
const MS_ORIG_FD_KEYS: u32 = 30;
const MS_ORIG_FD_VALUES: u32 = 31;
const MS_ORIG_FD_FOR_EACH: u32 = 32;
const MS_ORIG_FILE_NAME_GET: u32 = 33;
const MS_ORIG_FILE_LM_GET: u32 = 34;
const MS_ORIG_FILE_WRP_GET: u32 = 35;
const MS_ORIG_BLOB_SIZE_GET: u32 = 36;
const MS_ORIG_BLOB_TYPE_GET: u32 = 37;
const MS_ORIG_BLOB_TEXT: u32 = 38;
const MS_ORIG_BLOB_AB: u32 = 39;
const MS_ORIG_BLOB_SLICE: u32 = 40;
const MS_ORIG_SIG_ABORTED_GET: u32 = 41;
const MS_ORIG_SIG_REASON_GET: u32 = 42;
const MS_ORIG_SIG_THROW: u32 = 43;
const MS_WM_CTOR: u32 = 44;
const MS_OBJ_CTOR: u32 = 45;
const MS_OBJ_GOPD: u32 = 46;
const MS_STRUCTURED_CLONE: u32 = 47;
const MS_ITER_PROTO: u32 = 48;
const MS_LEN: u32 = 49;

// Per-world state (`w`) V8 Array slot layout.
const W_ID: u32 = 0;
const W_WRAPPERS: u32 = 1;
const W_LISTENER_WRAPS: u32 = 2;
const W_NAV: u32 = 3;
const W_DOC: u32 = 4;
const W_HIST: u32 = 5;
const W_CACHED_HIST_ENTRY: u32 = 6;
const W_CACHED_HIST_STATE: u32 = 7;
const W_HAS_CACHED_HIST: u32 = 8;

fn priv_sym<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn nav_ev_fields_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_sym(scope, "diting:nav_ev_fields")
}

pub(crate) fn store_nav_ev_slot(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    fields: Local<'_, v8::Object>,
) {
    let sym = nav_ev_fields_priv(scope);
    let _ = ev.set_private(scope, sym, fields.into());
}

const NAV_EV_PROPS: &[&str] = &[
    "navigationType",
    "destination",
    "canIntercept",
    "userInitiated",
    "hashChange",
    "signal",
    "formData",
    "downloadRequest",
    "info",
    "sourceElement",
    "hasUAVisualTransition",
];

webidl_cb!(fn cb_nav_ev_ctor(scope, global, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct 'NavigateEvent': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let type_v = args.get(0);
    let init_raw = args.get(1);
    let Some(init) = as_obj(init_raw) else {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': The provided value is not of type 'NavigateEventInit'.",
        );
        return;
    };
    let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
        return;
    };
    let Some(ev) = ev_ctor.new_instance(scope, &[type_v, init.into()]) else {
        return;
    };
    if let Some(proto) =
        prop_obj(scope, global, "NavigateEvent").and_then(|c| get_prop(scope, c, "prototype"))
    {
        ev.set_prototype(scope, proto);
    }
    let fields = v8::Object::new(scope);
    let nav_type = get_prop(scope, init, "navigationType")
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, "push"));
    set_prop(scope, fields, "navigationType", nav_type.into());
    for (k, is_bool) in [
        ("destination", false),
        ("canIntercept", true),
        ("userInitiated", true),
        ("hashChange", true),
        ("signal", false),
        ("formData", false),
        ("downloadRequest", false),
    ] {
        let v: Local<v8::Value> = if is_bool {
            let b = prop_bool(scope, init, k);
            v8::Boolean::new(scope, b).into()
        } else {
            get_prop(scope, init, k)
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into())
        };
        set_prop(scope, fields, k, v);
    }
    let info_v = get_prop(scope, init, "info").unwrap_or_else(|| v8::undefined(scope).into());
    set_prop(scope, fields, "info", info_v);
    let src_el = get_prop(scope, init, "sourceElement")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, fields, "sourceElement", src_el);
    let ua_vis_b = prop_bool(scope, init, "hasUAVisualTransition");
    let ua_vis = v8::Boolean::new(scope, ua_vis_b);
    set_prop(scope, fields, "hasUAVisualTransition", ua_vis.into());
    store_nav_ev_slot(scope, global, ev, fields);
    rv.set(ev.into());
});

webidl_cb!(fn cb_nav_ev_prop_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(&prop) = NAV_EV_PROPS.get(idx as usize) else {
        rv.set_undefined();
        return;
    };
    let this = args.this();
    let sym = nav_ev_fields_priv(scope);
    if let Some(fields) = this.get_private(scope, sym).and_then(as_obj) {
        if let Some(val) = get_prop(scope, fields, prop) {
            rv.set(val);
            return;
        }
    }
    throw_type_error(scope, "Illegal invocation");
});

pub(crate) fn install_navigate_event_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(old_ctor) = prop_obj(scope, global, "NavigateEvent") else {
        return;
    };
    let Some(proto) = prop_obj(scope, old_ctor, "prototype") else {
        return;
    };
    let tmpl = v8::FunctionTemplate::builder_raw(cb_nav_ev_ctor)
        .length(2)
        .build(scope);
    let nm = v8_str(scope, "NavigateEvent");
    tmpl.set_class_name(nm);
    let Some(ctor) = tmpl.get_function(scope) else {
        return;
    };
    ctor.set_name(nm);
    let ctor_obj: Local<v8::Object> = ctor.into();
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = ctor_obj.define_own_property(
        scope,
        pk,
        proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_own_property(scope, ck, ctor_obj.into(), PropertyAttribute::DONT_ENUM);
    if let Some(ev_ctor) = get_prop(scope, global, "Event") {
        let _ = ctor_obj.set_prototype(scope, ev_ctor);
    }
    for (idx, &prop) in NAV_EV_PROPS.iter().enumerate() {
        let d = v8::Integer::new(scope, idx as i32);
        let gn = format!("get {prop}");
        if let Some(gf) = make_native_fn(scope, cb_nav_ev_prop_get, &gn, 0, Some(d.into())) {
            def_getter(scope, proto, prop, gf);
        }
    }
    for m in ["intercept", "scroll"] {
        if let Some(f) = make_native_fn(scope, cb_noop, m, 0, None) {
            let k: Local<Name> = v8_str(scope, m).into();
            let _ = proto.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
    }
    let _ = call_global(scope, global, "__diting_markNative", &[ctor_obj.into()]);
    let nk: Local<Name> = v8_str(scope, "NavigateEvent").into();
    let _ = global.define_own_property(scope, nk, ctor_obj.into(), PropertyAttribute::DONT_ENUM);
}

// ============================================================================
// Shared V8 & Membrane helpers
// ============================================================================

#[inline]
fn is_non_fn_obj(val: Local<'_, v8::Value>) -> bool {
    val.is_object() && !val.is_function()
}

fn proto_chain_matches(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    ctor_name: &str,
) -> bool {
    let Some(target_proto) =
        prop_obj(scope, global, ctor_name).and_then(|c| get_prop(scope, c, "prototype"))
    else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    for _ in 0..16 {
        let Some(pv) = cur else {
            return false;
        };
        if pv.strict_equals(target_proto) {
            return true;
        }
        let Some(po) = as_obj(pv) else {
            return false;
        };
        if po.is_null() {
            return false;
        }
        cur = po.get_prototype(scope);
    }
    false
}

fn own_data_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let oc = prop_obj(scope, global, "Object")?;
    let k = v8_str(scope, name);
    let desc = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), k.into()],
    )
    .and_then(as_obj)?;
    let vk = v8_str(scope, "value");
    if desc.has(scope, vk.into()) == Some(true) {
        desc.get(scope, vk.into())
    } else {
        None
    }
}

fn obj_with_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    let _ = obj.set_prototype(scope, proto);
    obj
}

fn obj_with_global_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
) -> Local<'s, v8::Object> {
    match get_proto(scope, global, ctor_name) {
        Some(p) => obj_with_proto(scope, p.into()),
        None => v8::Object::new(scope),
    }
}

fn def_getter(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    getter: Local<'_, v8::Function>,
) {
    let undef = v8::undefined(scope);
    let mut desc = PropertyDescriptor::new_from_get_set(getter.into(), undef.into());
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let k: Local<Name> = v8_str(scope, name).into();
    let _ = obj.define_property(scope, k, &desc);
}

fn def_const_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'s, v8::Value>,
) {
    if let Some(gf) = make_native_fn(scope, cb_ret_data, "", 0, Some(val)) {
        def_getter(scope, obj, name, gf);
    }
}

fn def_method(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let mut desc = PropertyDescriptor::new_from_value_writable(val, true);
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let k: Local<Name> = v8_str(scope, name).into();
    let _ = obj.define_property(scope, k, &desc);
}

fn def_sym_method(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    sym: Local<'_, v8::Symbol>,
    val: Local<'_, v8::Value>,
) {
    let mut desc = PropertyDescriptor::new_from_value_writable(val, true);
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let _ = obj.define_property(scope, sym.into(), &desc);
}

fn def_orig_listener(
    scope: &mut v8::PinScope<'_, '_>,
    wrapped: Local<'_, v8::Function>,
    orig: Local<'_, v8::Value>,
) {
    let obj: Local<v8::Object> = wrapped.into();
    let k: Local<Name> = v8_str(scope, "__diting_orig_listener").into();
    let _ = obj.define_own_property(
        scope,
        k,
        orig,
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
}

fn has_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> bool {
    Local::<Name>::try_from(prop)
        .ok()
        .and_then(|name| obj.has_own_property(scope, name))
        .unwrap_or(false)
}

fn collect_args<'s>(args: &v8::FunctionCallbackArguments<'s>) -> Vec<Local<'s, v8::Value>> {
    let argc = args.length();
    let mut out = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        out.push(args.get(i));
    }
    out
}

fn mk_op_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    elems: &[Local<'s, v8::Value>],
    op: i32,
) -> Local<'s, v8::Value> {
    let mut v = Vec::with_capacity(elems.len() + 1);
    v.extend_from_slice(elems);
    v.push(v8::Integer::new(scope, op).into());
    v8::Array::new_with_elements(scope, &v).into()
}

fn def_op_getters<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    cb: RawCb,
    base: &[Local<'s, v8::Value>],
    specs: &[(&str, i32)],
) {
    for &(name, op) in specs {
        let d = mk_op_arr(scope, base, op);
        if let Some(gf) = make_native_fn(scope, cb, "", 0, Some(d)) {
            def_getter(scope, obj, name, gf);
        }
    }
}

fn def_op_methods<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    cb: RawCb,
    base: &[Local<'s, v8::Value>],
    specs: &[(&str, &str, i32, i32)],
) {
    for &(prop, fn_name, len, op) in specs {
        let d = mk_op_arr(scope, base, op);
        if let Some(mf) = make_native_fn(scope, cb, fn_name, len, Some(d)) {
            def_method(scope, obj, prop, mf.into());
        }
    }
}

fn call_slot_rv(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    slot: u32,
    recv: Local<'_, v8::Object>,
    call_args: &[Local<'_, v8::Value>],
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(f) = idx_fn(scope, ms, slot) else {
        return false;
    };
    if let Some(r) = f.call(scope, recv.into(), call_args) {
        rv.set(r);
    }
    true
}

fn new_wm_from_ms<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    idx_fn(scope, ms, MS_WM_CTOR)?.new_instance(scope, &[])
}

fn get_own_desc_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    obj: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let oc = idx_obj(scope, ms, MS_OBJ_CTOR)?;
    let gopd = idx_fn(scope, ms, MS_OBJ_GOPD)?;
    gopd.call(scope, oc.into(), &[obj.into(), prop])
        .and_then(as_obj)
}

fn get_own_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    obj: Local<'_, v8::Object>,
    prop: &str,
) -> Option<Local<'s, v8::Function>> {
    let pk = v8_str(scope, prop);
    let desc = get_own_desc_val(scope, ms, obj, pk.into())?;
    prop_fn(scope, desc, "get")
}

fn find_proto_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    proto: Local<'s, v8::Value>,
    prop: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = Some(proto);
    for _ in 0..16 {
        let pv = cur?;
        let po = as_obj(pv)?;
        if let Some(d) = get_own_desc_val(scope, ms, po, prop) {
            return Some(d);
        }
        cur = po.get_prototype(scope);
    }
    None
}

// Whitelisted WeakMap helpers strictly for cross-world bidirectional weak
// membrane mapping (keyed by arbitrary author JS objects/Proxies across
// isolated worlds).
fn wm_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let gk = super::v8_util::istr(scope, b"get");
    let gfn = as_fn(wm.get(scope, gk.into())?)?;
    v8::tc_scope!(let tc, scope);
    gfn.call(tc, wm.into(), &[key])
}

fn wm_set(
    scope: &mut v8::PinScope<'_, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    let sk = super::v8_util::istr(scope, b"set");
    if let Some(sfn) = wm.get(scope, sk.into()).and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let _ = sfn.call(tc, wm.into(), &[key, val]);
    }
}

fn unwrap_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if val.is_object() {
        if let Some(um) = idx_obj(scope, ms, MS_UNWRAP_MAP) {
            if let Some(real) = wm_get(scope, um, val).filter(|v| !v.is_undefined()) {
                return real;
            }
        }
    }
    val
}

fn cached_wrapper<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    w: Local<'_, v8::Array>,
    real_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let wm = idx_obj(scope, w, W_WRAPPERS)?;
    wm_get(scope, wm, real_obj.into()).filter(|v| !v.is_undefined())
}

fn record_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    w: Local<'_, v8::Array>,
    real_obj: Local<'_, v8::Object>,
    wrapper: Local<'_, v8::Value>,
) {
    if let Some(wm) = idx_obj(scope, w, W_WRAPPERS) {
        wm_set(scope, wm, real_obj.into(), wrapper);
    }
    if let Some(um) = idx_obj(scope, ms, MS_UNWRAP_MAP) {
        wm_set(scope, um, wrapper, real_obj.into());
    }
}

fn get_world<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    id: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let worlds = idx_obj(scope, ms, MS_WORLDS)?;
    let key: Local<v8::Value> = if id.is_symbol() {
        id
    } else {
        id.to_string(scope)?.into()
    };
    if let Some(existing) = worlds.get(scope, key).and_then(as_arr) {
        return Some(existing);
    }
    let wrappers = new_wm_from_ms(scope, ms)?;
    let listener_wraps = new_wm_from_ms(scope, ms)?;
    let nl: Local<v8::Value> = v8::null(scope).into();
    let fl: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let w = v8::Array::new_with_elements(
        scope,
        &[
            id,
            wrappers.into(),
            listener_wraps.into(),
            nl,
            nl,
            nl,
            nl,
            nl,
            fl,
        ],
    );
    let _ = worlds.set(scope, key, w.into());
    Some(w)
}

fn set_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev: Local<'s, v8::Object>,
    target: Local<'_, v8::Value>,
    current: Local<'_, v8::Value>,
    path: Local<'_, v8::Value>,
) {
    if let Some(st) = event::state_of(scope, ev) {
        st.set_index(scope, event::S_TARGET, target);
        st.set_index(scope, event::S_CURRENT, current);
        st.set_index(scope, event::S_PATH, path);
    }
}

fn unpack_ms_w<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Array>, Local<'s, v8::Array>)> {
    let ctx = as_arr(data)?;
    let ms = idx_arr(scope, ctx, 0)?;
    let w = idx_arr(scope, ctx, 1)?;
    Some((ms, w))
}

fn set_slot_opt(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    slot: u32,
    val: Option<Local<'_, v8::Value>>,
) {
    let v = val.unwrap_or_else(|| v8::undefined(scope).into());
    ms.set_index(scope, slot, v);
}

fn set_slot_prop(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    slot: u32,
    src: Option<Local<'_, v8::Object>>,
    prop: &str,
) {
    let v = src.and_then(|o| get_prop(scope, o, prop));
    set_slot_opt(scope, ms, slot, v);
}

fn set_slot_getter(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    slot: u32,
    src: Option<Local<'_, v8::Object>>,
    prop: &str,
) {
    let g = src
        .and_then(|o| get_own_getter(scope, ms, o, prop))
        .map(Into::into);
    set_slot_opt(scope, ms, slot, g);
}

fn iterator_prototype<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
    let arr = v8::Array::new(scope, 0);
    let sym = v8::Symbol::get_iterator(scope);
    arr.get(scope, sym.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, arr.into(), &[]))
        .and_then(as_obj)
        .and_then(|it| it.get_prototype(scope))
        .and_then(as_obj)
        .and_then(|ap| ap.get_prototype(scope))
}

fn prep_wrap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    w: Local<'_, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    if !is_non_fn_obj(real_val) {
        return Err(real_val);
    }
    let unwrapped = unwrap_val(scope, ms, real_val);
    let Some(obj) = as_obj(unwrapped) else {
        return Err(unwrapped);
    };
    if let Some(cached) = cached_wrapper(scope, w, obj) {
        return Err(cached);
    }
    Ok(obj)
}

// ============================================================================
// NavigationHistoryEntry & AbortSignal wrappers
// ============================================================================

webidl_cb!(fn cb_entry_prop_get(scope, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let Some(real_entry) = idx_obj(scope, ctx, 0) else {
        return;
    };
    if let Some(getter) = idx_fn(scope, ctx, 1) {
        if let Some(v) = getter.call(scope, real_entry.into(), &[]) {
            rv.set(v);
        }
        return;
    }
    if let Some(pk) = ctx.get_index(scope, 2) {
        if let Some(v) = real_entry.get(scope, pk) {
            rv.set(v);
        }
    }
});

fn wrap_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_entry = match prep_wrap(scope, ms, w, real_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let nhe_proto = get_proto(scope, global, "NavigationHistoryEntry");
    let obj = match nhe_proto {
        Some(p) => obj_with_proto(scope, p.into()),
        None => v8::Object::new(scope),
    };
    for prop in ["url", "key", "id", "index", "sameDocument"] {
        let pk = v8_str(scope, prop);
        let d = get_own_desc_val(scope, ms, real_entry, pk.into())
            .or_else(|| nhe_proto.and_then(|p| find_proto_desc(scope, ms, p.into(), pk.into())));
        let getter_v: Local<v8::Value> = d
            .and_then(|desc| prop_fn(scope, desc, "get"))
            .map(Into::into)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let ctx = v8::Array::new_with_elements(scope, &[real_entry.into(), getter_v, pk.into()]);
        if let Some(gf) = make_native_fn(scope, cb_entry_prop_get, "", 0, Some(ctx.into())) {
            def_getter(scope, obj, prop, gf);
        }
    }
    if let Some(gs) = make_native_fn(
        scope,
        cb_wm_entry_get_state,
        "getState",
        0,
        Some(real_entry.into()),
    ) {
        def_method(scope, obj, "getState", gs.into());
    }
    record_wrapper(scope, ms, w, real_entry, obj.into());
    obj.into()
}

webidl_cb!(fn cb_sig_op(scope, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        return;
    };
    let Some(ms) = idx_arr(scope, ctx, 0) else {
        return;
    };
    let Some(real_sig) = idx_obj(scope, ctx, 1) else {
        return;
    };
    let op = idx_i32(scope, ctx, 2).unwrap_or(-1);
    match op {
        0 => {
            if !call_slot_rv(scope, ms, MS_ORIG_SIG_ABORTED_GET, real_sig, &[], &mut rv) {
                rv.set_bool(false);
            }
        }
        1 => {
            if !call_slot_rv(scope, ms, MS_ORIG_SIG_REASON_GET, real_sig, &[], &mut rv) {
                rv.set_undefined();
            }
        }
        2 => {
            call_slot_rv(scope, ms, MS_ORIG_SIG_THROW, real_sig, &[], &mut rv);
        }
        3 | 4 => {
            let slot = if op == 3 {
                MS_ORIG_ET_ADD
            } else {
                MS_ORIG_ET_REM
            };
            let a = [args.get(0), args.get(1), args.get(2)];
            call_slot_rv(scope, ms, slot, real_sig, &a, &mut rv);
        }
        5 => {
            let ev = unwrap_val(scope, ms, args.get(0));
            call_slot_rv(scope, ms, MS_ORIG_ET_DISP, real_sig, &[ev], &mut rv);
        }
        _ => {}
    }
});

fn wrap_signal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
    real_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let real_sig = match prep_wrap(scope, ms, w, real_val) {
        Ok(o) => o,
        Err(v) => return v,
    };
    let obj = obj_with_global_proto(scope, global, "AbortSignal");
    let base = [ms.into(), real_sig.into()];
    def_op_getters(
        scope,
        obj,
        cb_sig_op,
        &base,
        &[("aborted", 0), ("reason", 1)],
    );
    def_op_methods(
        scope,
        obj,
        cb_sig_op,
        &base,
        &[
            ("throwIfAborted", "throwIfAborted", 0, 2),
            ("addEventListener", "addEventListener", 3, 3),
            ("removeEventListener", "removeEventListener", 3, 4),
            ("dispatchEvent", "dispatchEvent", 1, 5),
        ],
    );
    record_wrapper(scope, ms, w, real_sig, obj.into());
    obj.into()
}

// ============================================================================
// History Proxy wrapper
// ============================================================================

webidl_cb!(fn cb_hist_method_call(scope, args, mut rv) {
    let Some(mctx) = as_arr(args.data()) else {
        return;
    };
    let Some(real_hist) = idx_obj(scope, mctx, 0) else {
        return;
    };
    let Some(w) = idx_arr(scope, mctx, 1) else {
        return;
    };
    let Some(method_fn) = idx_fn(scope, mctx, 2) else {
        return;
    };
    let call_args = collect_args(&args);
    if let Some(r) = method_fn.call(scope, real_hist.into(), &call_args) {
        let fl = v8::Boolean::new(scope, false);
        w.set_index(scope, W_HAS_CACHED_HIST, fl.into());
        rv.set(r);
    }
});

webidl_cb!(fn cb_hist_proxy_get(scope, global, args, mut rv) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(real_hist) = idx_obj(scope, ms, MS_REAL_HIST) else {
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    if has_own(scope, t, p) {
        if let Some(v) = t.get(scope, p) {
            rv.set(v);
        }
        return;
    }
    if p.is_string() && p.to_rust_string_lossy(scope) == "state" {
        let Some(raw) = get_prop(scope, real_hist, "state") else {
            return;
        };
        let same = idx_bool(scope, w, W_HAS_CACHED_HIST)
            && w.get_index(scope, W_CACHED_HIST_ENTRY)
                .is_some_and(|ce| ce.strict_equals(raw));
        if !same {
            let cloned = if raw.is_null_or_undefined() {
                raw
            } else {
                let sc = if let Some(sc_fn) = idx_fn(scope, ms, MS_STRUCTURED_CLONE) {
                    let undef = v8::undefined(scope);
                    sc_fn.call(scope, undef.into(), &[raw])
                } else {
                    call_global(scope, global, "structuredClone", &[raw])
                };
                let Some(cl) = sc else {
                    return;
                };
                cl
            };
            let tr = v8::Boolean::new(scope, true);
            w.set_index(scope, W_CACHED_HIST_ENTRY, raw);
            w.set_index(scope, W_HAS_CACHED_HIST, tr.into());
            w.set_index(scope, W_CACHED_HIST_STATE, cloned);
        }
        if let Some(st) = w.get_index(scope, W_CACHED_HIST_STATE) {
            rv.set(st);
        }
        return;
    }
    let Some(v) = real_hist.get(scope, p) else {
        return;
    };
    if let Some(method_fn) = as_fn(v) {
        let mctx =
            v8::Array::new_with_elements(scope, &[real_hist.into(), w.into(), method_fn.into()]);
        if let Some(f) = make_native_fn(scope, cb_hist_method_call, "", 0, Some(mctx.into())) {
            rv.set(f.into());
        }
        return;
    }
    rv.set(v);
});

webidl_cb!(fn cb_hist_proxy_set(scope, args, mut rv) {
    let Some((ms, _)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(real_hist) = idx_obj(scope, ms, MS_REAL_HIST) else {
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    let v = args.get(2);
    if p.is_string() && p.to_rust_string_lossy(scope) == "scrollRestoration" {
        if real_hist.set(scope, p, v).is_none() {
            return;
        }
        rv.set_bool(true);
        return;
    }
    let _ = t.set(scope, p, v);
    rv.set_bool(true);
});

fn create_world_history<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(existing) = w.get_index(scope, W_HIST).filter(|v| !v.is_null()) {
        return Some(existing);
    }
    let target = obj_with_global_proto(scope, global, "History");
    let ctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    let handler = v8::Object::new(scope);
    if let Some(f) = make_native_fn(scope, cb_hist_proxy_get, "get", 2, Some(ctx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_hist_proxy_set, "set", 3, Some(ctx.into())) {
        set_prop(scope, handler, "set", f.into());
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    w.set_index(scope, W_HIST, proxy.into());
    Some(proxy.into())
}

// ============================================================================
// Document Proxy wrapper
// ============================================================================

webidl_cb!(fn cb_doc_method_call(scope, global, args, mut rv) {
    let Some(mctx) = as_arr(args.data()) else {
        return;
    };
    let Some(ms) = idx_arr(scope, mctx, 0) else {
        return;
    };
    let Some(w) = idx_arr(scope, mctx, 1) else {
        return;
    };
    let Some(real_doc) = idx_obj(scope, mctx, 2) else {
        return;
    };
    let Some(method_fn) = idx_fn(scope, mctx, 3) else {
        return;
    };
    let argc = args.length();
    let mut call_args = Vec::with_capacity(argc.max(0) as usize);
    for i in 0..argc {
        call_args.push(unwrap_val(scope, ms, args.get(i)));
    }
    if let Some(r) = method_fn.call(scope, real_doc.into(), &call_args) {
        rv.set(ops::maybe_wrap_element(scope, global, ms, w, r));
    }
});

webidl_cb!(fn cb_doc_proxy_get(scope, global, args, mut rv) {
    let Some((ms, w)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(real_doc) = idx_obj(scope, ms, MS_REAL_DOC) else {
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    if has_own(scope, t, p) {
        if let Some(v) = t.get(scope, p) {
            rv.set(v);
        }
        return;
    }
    let Some(v) = real_doc.get(scope, p) else {
        return;
    };
    if let Some(method_fn) = as_fn(v) {
        let mctx = v8::Array::new_with_elements(
            scope,
            &[ms.into(), w.into(), real_doc.into(), method_fn.into()],
        );
        if let Some(f) = make_native_fn(scope, cb_doc_method_call, "", 0, Some(mctx.into())) {
            rv.set(f.into());
        }
        return;
    }
    rv.set(ops::maybe_wrap_element(scope, global, ms, w, v));
});

webidl_cb!(fn cb_doc_proxy_set(scope, args, mut rv) {
    let Some((ms, _)) = unpack_ms_w(scope, args.data()) else {
        return;
    };
    let Some(real_doc) = idx_obj(scope, ms, MS_REAL_DOC) else {
        return;
    };
    let p = args.get(1);
    let uv = unwrap_val(scope, ms, args.get(2));
    if real_doc.set(scope, p, uv).is_none() {
        return;
    }
    rv.set_bool(true);
});

fn create_world_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'s, v8::Array>,
    w: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(existing) = w.get_index(scope, W_DOC).filter(|v| !v.is_null()) {
        return Some(existing);
    }
    let real_doc = idx_obj(scope, ms, MS_REAL_DOC)?;
    let proto = real_doc
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let target = obj_with_proto(scope, proto);
    let ctx = v8::Array::new_with_elements(scope, &[ms.into(), w.into()]);
    let handler = v8::Object::new(scope);
    if let Some(f) = make_native_fn(scope, cb_doc_proxy_get, "get", 2, Some(ctx.into())) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_doc_proxy_set, "set", 3, Some(ctx.into())) {
        set_prop(scope, handler, "set", f.into());
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    w.set_index(scope, W_DOC, proxy.into());
    Some(proxy.into())
}

// ============================================================================
// Top-level `__diting_iso_worlds` backing Proxy & lazy membrane init
// ============================================================================

webidl_cb!(fn cb_backing_proxy_set(scope, global, args, mut rv) {
    let Some(ms) = as_arr(args.data()) else {
        rv.set_bool(true);
        return;
    };
    let Some(t) = as_obj(args.get(0)) else {
        rv.set_bool(true);
        return;
    };
    let id = args.get(1);
    let iso_proxy_val = args.get(2);
    let _ = t.set(scope, id, iso_proxy_val);
    if is_non_fn_obj(iso_proxy_val) {
        if let Some(iso_proxy) = as_obj(iso_proxy_val) {
            if let Some(w) = get_world(scope, ms, id) {
                if let Some(nav) = ops::create_world_nav(scope, global, ms, w) {
                    set_prop(scope, iso_proxy, "navigation", nav);
                }
                if let Some(hist) = create_world_history(scope, global, ms, w) {
                    set_prop(scope, iso_proxy, "history", hist);
                }
                if let Some(doc) = create_world_document(scope, ms, w) {
                    set_prop(scope, iso_proxy, "document", doc);
                }
            }
        }
    }
    rv.set_bool(true);
});

fn init_membrane<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let real_nav = prop_obj(scope, global, "navigation")?;
    let real_hist = prop_obj(scope, global, "history")?;
    let real_doc = prop_obj(scope, global, "document")?;
    let wm_ctor = prop_fn(scope, global, "WeakMap")?;
    let obj_ctor = prop_obj(scope, global, "Object")?;
    let obj_gopd = prop_fn(scope, obj_ctor, "getOwnPropertyDescriptor")?;

    let unwrap_map = wm_ctor.new_instance(scope, &[])?;
    let nl = v8::null(scope);
    let worlds = obj_with_proto(scope, nl.into());
    let dispatch_stack = v8::Array::new(scope, 0);

    let ms = v8::Array::new(scope, MS_LEN as i32);
    ms.set_index(scope, MS_REAL_NAV, real_nav.into());
    ms.set_index(scope, MS_REAL_HIST, real_hist.into());
    ms.set_index(scope, MS_REAL_DOC, real_doc.into());
    ms.set_index(scope, MS_UNWRAP_MAP, unwrap_map.into());
    ms.set_index(scope, MS_WORLDS, worlds.into());
    ms.set_index(scope, MS_DISPATCH_STACK, dispatch_stack.into());
    ms.set_index(scope, MS_WM_CTOR, wm_ctor.into());
    ms.set_index(scope, MS_OBJ_CTOR, obj_ctor.into());
    ms.set_index(scope, MS_OBJ_GOPD, obj_gopd.into());
    set_slot_prop(
        scope,
        ms,
        MS_STRUCTURED_CLONE,
        Some(global),
        "structuredClone",
    );
    let ip = iterator_prototype(scope);
    set_slot_opt(scope, ms, MS_ITER_PROTO, ip);

    for (iface, slots) in [
        (
            "EventTarget",
            &[
                (MS_ORIG_ET_ADD, "addEventListener"),
                (MS_ORIG_ET_REM, "removeEventListener"),
                (MS_ORIG_ET_DISP, "dispatchEvent"),
            ][..],
        ),
        (
            "Event",
            &[
                (MS_ORIG_EV_PREVENT, "preventDefault"),
                (MS_ORIG_EV_STOP, "stopPropagation"),
                (MS_ORIG_EV_STOP_IMM, "stopImmediatePropagation"),
            ][..],
        ),
        (
            "FormData",
            &[
                (MS_ORIG_FD_GET, "get"),
                (MS_ORIG_FD_GET_ALL, "getAll"),
                (MS_ORIG_FD_SET, "set"),
                (MS_ORIG_FD_APPEND, "append"),
                (MS_ORIG_FD_DELETE, "delete"),
                (MS_ORIG_FD_HAS, "has"),
                (MS_ORIG_FD_ENTRIES, "entries"),
                (MS_ORIG_FD_KEYS, "keys"),
                (MS_ORIG_FD_VALUES, "values"),
                (MS_ORIG_FD_FOR_EACH, "forEach"),
            ][..],
        ),
        (
            "Blob",
            &[
                (MS_ORIG_BLOB_TEXT, "text"),
                (MS_ORIG_BLOB_AB, "arrayBuffer"),
                (MS_ORIG_BLOB_SLICE, "slice"),
            ][..],
        ),
        ("AbortSignal", &[(MS_ORIG_SIG_THROW, "throwIfAborted")][..]),
    ] {
        let p = get_proto(scope, global, iface);
        for &(slot, prop) in slots {
            set_slot_prop(scope, ms, slot, p, prop);
        }
    }

    for (iface, slots) in [
        (
            "File",
            &[
                (MS_ORIG_FILE_NAME_GET, "name"),
                (MS_ORIG_FILE_LM_GET, "lastModified"),
                (MS_ORIG_FILE_WRP_GET, "webkitRelativePath"),
            ][..],
        ),
        (
            "Blob",
            &[
                (MS_ORIG_BLOB_SIZE_GET, "size"),
                (MS_ORIG_BLOB_TYPE_GET, "type"),
            ][..],
        ),
        (
            "AbortSignal",
            &[
                (MS_ORIG_SIG_ABORTED_GET, "aborted"),
                (MS_ORIG_SIG_REASON_GET, "reason"),
            ][..],
        ),
    ] {
        let p = get_proto(scope, global, iface);
        for &(slot, prop) in slots {
            set_slot_getter(scope, ms, slot, p, prop);
        }
    }

    for (slot, prop) in [
        (MS_ORIG_NAV_ADD, "addEventListener"),
        (MS_ORIG_NAV_REM, "removeEventListener"),
        (MS_ORIG_NAV_DISP, "dispatchEvent"),
        (MS_ORIG_NAV_ENTRIES, "entries"),
        (MS_ORIG_NAV_UPD, "updateCurrentEntry"),
        (MS_ORIG_NAV_NAVIGATE, "navigate"),
        (MS_ORIG_NAV_RELOAD, "reload"),
        (MS_ORIG_NAV_TRAVERSE, "traverseTo"),
        (MS_ORIG_NAV_BACK, "back"),
        (MS_ORIG_NAV_FWD, "forward"),
    ] {
        set_slot_prop(scope, ms, slot, Some(real_nav), prop);
    }
    let nav_cur_get = get_own_getter(scope, ms, real_nav, "currentEntry")
        .or_else(|| {
            get_proto(scope, global, "Navigation")
                .and_then(|p| get_own_getter(scope, ms, p, "currentEntry"))
        })
        .map(Into::into);
    set_slot_opt(scope, ms, MS_ORIG_NAV_CUR_GET, nav_cur_get);

    // Patch main world (world 0) realNav so cross-world dispatch from isolated -> main works.
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let main_w = get_world(scope, ms, zero)?;
    main_w.set_index(scope, W_NAV, real_nav.into());
    ops::install_nav_et_methods(scope, ms, main_w, real_nav);

    let nl2 = v8::null(scope);
    let backing = obj_with_proto(scope, nl2.into());
    let handler = v8::Object::new(scope);
    let set_fn = make_native_fn(scope, cb_backing_proxy_set, "set", 3, Some(ms.into()))?;
    set_prop(scope, handler, "set", set_fn.into());
    let proxy = v8::Proxy::new(scope, backing, handler)?;
    Some(proxy.into())
}

webidl_cb!(fn cb_wm_entry_get_state(scope, global, args, mut rv) {
    let val = super::nav_core_d1j::read_nav_entry_state(scope, global, args.data());
    rv.set(val);
});

webidl_cb!(fn cb_iso_worlds_get(scope, global, _, mut rv) {
    let sym = priv_sym(scope, "__diting_iso_worlds_proxy");
    if let Some(existing) = global.get_private(scope, sym) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    v8::tc_scope!(let tc, scope);
    let proxy = init_membrane(tc, global);
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
    if let Some(p) = proxy {
        let _ = global.set_private(tc, sym, p);
        rv.set(p);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_iso_worlds_set(scope, global, args) {
    let sym = priv_sym(scope, "__diting_iso_worlds_proxy");
    let _ = global.set_private(scope, sym, args.get(0));
});

pub(crate) fn install_world_membrane(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let gf = make_native_fn(scope, cb_iso_worlds_get, "", 0, None);
    let sf = make_native_fn(scope, cb_iso_worlds_set, "", 1, None);
    if let (Some(gf), Some(sf)) = (gf, sf) {
        let mut desc = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "__diting_iso_worlds").into();
        let _ = global.define_property(scope, k, &desc);
    }
}
