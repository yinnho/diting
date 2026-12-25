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

#[path = "world_membrane_doc.rs"]
mod doc;
#[path = "world_membrane_dom.rs"]
mod dom;
#[path = "world_membrane_ops.rs"]
mod ops;

use crate::webidl::core::v8_util::set_prop_bool;
use v8::{self, Local, Name, PropertyAttribute, PropertyDescriptor};

use super::convert::throw_type_error;
use super::v8_util::{
    as_arr, as_fn, as_obj, cb_noop, cb_ret_data, get_proto, idx_arr, idx_bool, idx_fn, idx_i32,
    idx_obj, priv_get_obj, prop_bool, prop_fn, prop_obj, prop_u32, webidl_cb,
};
use crate::native::event;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_nav_ev_ctor, cb_nav_ev_prop_get, cb_iso_worlds_get, cb_iso_worlds_set,
    cb_wm_entry_get_state, cb_entry_prop_get, cb_sig_op, doc::cb_hist_proxy_get,
    doc::cb_hist_proxy_set, doc::cb_hist_method_call, doc::cb_doc_proxy_get,
    doc::cb_doc_proxy_set, doc::cb_doc_proxy_has, doc::cb_doc_proxy_gopd,
    doc::cb_doc_proxy_ownkeys, doc::cb_doc_proxy_delete, doc::cb_doc_method_call,
    cb_backing_proxy_set, ops::cb_file_op, ops::cb_fd_op, ops::cb_fd_iter_next,
    ops::cb_fd_foreach_cb, ops::cb_el_proxy_get, ops::cb_el_proxy_set, ops::cb_el_proxy_get_proto,
    ops::cb_el_proxy_has, ops::cb_el_proxy_gopd, ops::cb_el_proxy_ownkeys,
    ops::cb_el_proxy_delete, ops::cb_el_method_call, ops::cb_ev_view_op,
    ops::cb_wrapped_listener, ops::cb_nav_op, dom::cb_col_iter_next, dom::cb_col_foreach_cb,
    dom::cb_col_method_call, dom::cb_col_proxy_get, dom::cb_col_proxy_set, dom::cb_col_proxy_has,
    dom::cb_col_proxy_gopd, dom::cb_col_proxy_ownkeys, dom::cb_col_proxy_delete,
    dom::cb_ev_proxy_method, dom::cb_ev_proxy_get, dom::cb_ev_proxy_set,
    dom::cb_dom_listener_wrap, dom::cb_tw_filter_wrap, dom::cb_mr_proxy_get, dom::cb_iso_mo_tramp,
    dom::cb_iso_mo_op, dom::cb_iso_mo_ctor, dom::cb_iso_win_et, dom::cb_iso_dom_ctor,
    cb_cdp_wrap_for_iso_world,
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
const MS_CLEAN_PROTOS: u32 = 49;
const MS_ORIG_DOC_LOC_GET: u32 = 50;
const MS_ORIG_DOC_LOC_SET: u32 = 51;
const MS_ORIG_MO_CTOR: u32 = 52;
const MS_WM_GET: u32 = 53;
const MS_WM_SET: u32 = 54;
const MS_LEN: u32 = 55;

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
const W_HOST_WIN: u32 = 9;
const W_REAL_DOC: u32 = 10;
const W_REAL_HIST: u32 = 11;
const W_REAL_NAV: u32 = 12;
const W_ISO_WIN: u32 = 13;
const W_DOC_LISTENER_WRAPS: u32 = 14;
const W_WIN_LISTENER_WRAPS: u32 = 15;
const W_EL_HANDLER: u32 = 16;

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

#[rustfmt::skip]
const NAV_EV_PROPS: &[&str] = &[
    "navigationType", "destination", "canIntercept", "userInitiated", "hashChange", "signal",
    "formData", "downloadRequest", "info", "sourceElement", "hasUAVisualTransition",
];

webidl_cb!(fn cb_nav_ev_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct 'NavigateEvent': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return None;
    }
    let type_v = args.get(0);
    let init_raw = args.get(1);
    let Some(init) = as_obj(init_raw) else {
        throw_type_error(
            scope,
            "Failed to construct 'NavigateEvent': The provided value is not of type 'NavigateEventInit'.",
        );
        return None;
    };
    let ev_ctor = prop_fn(scope, global, "Event")?;
    let ev = ev_ctor.new_instance(scope, &[type_v, init.into()])?;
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
    set_prop_bool(scope, fields, "hasUAVisualTransition", ua_vis_b);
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
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[ctor_obj.into()],
    );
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
    let raw = super::dispatch::unwrap_platform_proxy(scope, obj).unwrap_or(obj);
    let mut cur = raw.get_prototype(scope);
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
    let clean_protos = idx_obj(scope, ms, MS_CLEAN_PROTOS);
    let mut cur = Some(proto);
    for _ in 0..16 {
        let pv = cur?;
        let po = as_obj(pv)?;
        if let Some(cp) = clean_protos {
            if let Some(cmap) = wm_get(scope, ms, cp, po.into()).and_then(as_obj) {
                if has_own(scope, cmap, prop) {
                    if let Some(d) = cmap.get(scope, prop).and_then(as_obj) {
                        return Some(d);
                    }
                }
                cur = po.get_prototype(scope);
                continue;
            }
        }
        if let Some(d) = get_own_desc_val(scope, ms, po, prop) {
            return Some(d);
        }
        cur = po.get_prototype(scope);
    }
    None
}

// Primordial WeakMap helpers strictly for cross-world bidirectional weak
// membrane mapping (keyed by arbitrary author JS objects/Proxies across
// isolated worlds). Always invokes the bootstrap-snapshotted
// `WeakMap.prototype.{get,set}` from `ms` rather than live property lookup
// on `WeakMap.prototype`, preventing page scripts from intercepting or
// escalating privilege via `WeakMap.prototype.{get,set}` overrides.
fn wm_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let gfn = idx_fn(scope, ms, MS_WM_GET)?;
    v8::tc_scope!(let tc, scope);
    gfn.call(tc, wm.into(), &[key])
}

fn wm_set(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    if let Some(sfn) = idx_fn(scope, ms, MS_WM_SET) {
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
            if let Some(real) = wm_get(scope, ms, um, val).filter(|v| !v.is_undefined()) {
                return real;
            }
        }
    }
    val
}

fn cached_wrapper<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ms: Local<'_, v8::Array>,
    w: Local<'_, v8::Array>,
    real_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let wm = idx_obj(scope, w, W_WRAPPERS)?;
    wm_get(scope, ms, wm, real_obj.into()).filter(|v| !v.is_undefined())
}

fn record_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Array>,
    w: Local<'_, v8::Array>,
    real_obj: Local<'_, v8::Object>,
    wrapper: Local<'_, v8::Value>,
) {
    if let Some(wm) = idx_obj(scope, w, W_WRAPPERS) {
        wm_set(scope, ms, wm, real_obj.into(), wrapper);
    }
    if let Some(um) = idx_obj(scope, ms, MS_UNWRAP_MAP) {
        wm_set(scope, ms, um, wrapper, real_obj.into());
    }
    if let Some(wobj) = as_obj(wrapper) {
        if !wobj.is_proxy() {
            super::dispatch::mark_membrane_object_backing(scope, wobj, real_obj);
        }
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
    let doc_listener_wraps = new_wm_from_ms(scope, ms)?;
    let win_listener_wraps = new_wm_from_ms(scope, ms)?;
    let nl: Local<v8::Value> = v8::null(scope).into();
    let fl: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let real_doc = ms.get_index(scope, MS_REAL_DOC).unwrap_or(nl);
    let real_hist = ms.get_index(scope, MS_REAL_HIST).unwrap_or(nl);
    let real_nav = ms.get_index(scope, MS_REAL_NAV).unwrap_or(nl);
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
            nl,
            real_doc,
            real_hist,
            real_nav,
            nl,
            doc_listener_wraps.into(),
            win_listener_wraps.into(),
            nl,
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
    if !dom::is_wrappable_obj(scope, real_val) {
        return Err(real_val);
    }
    let unwrapped = unwrap_val(scope, ms, real_val);
    let Some(obj) = as_obj(unwrapped) else {
        return Err(unwrapped);
    };
    if let Some(cached) = cached_wrapper(scope, ms, w, obj) {
        return Err(cached);
    }
    Ok(obj)
}

// ============================================================================
// NavigationHistoryEntry & AbortSignal wrappers
// ============================================================================

webidl_cb!(fn cb_entry_prop_get(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let real_entry = idx_obj(scope, ctx, 0)?;
    if let Some(getter) = idx_fn(scope, ctx, 1) {
        if let Some(v) = getter.call(scope, real_entry.into(), &[]) {
            rv.set(v);
        }
        return None;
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

webidl_cb!(fn cb_sig_op(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let ms = idx_arr(scope, ctx, 0)?;
    let real_sig = idx_obj(scope, ctx, 1)?;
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
    if dom::is_wrappable_obj(scope, iso_proxy_val) {
        if let Some(iso_proxy) = as_obj(iso_proxy_val) {
            if let Some(w) = get_world(scope, ms, id) {
                // Capture per-frame host window from `protoProxy`'s target bag
                // so child iframe isolated worlds wrap their OWN document,
                // history, and navigation rather than the top frame's.
                let host_win = Local::<v8::Proxy>::try_from(iso_proxy)
                    .ok()
                    .and_then(|p| as_obj(p.get_target(scope)))
                    .and_then(|bag| prop_obj(scope, bag, "__hostWin"))
                    .unwrap_or(global);
                let is_child = !host_win.strict_equals(global.into());
                w.set_index(scope, W_HOST_WIN, host_win.into());
                if is_child {
                    let nl: Local<v8::Value> = v8::null(scope).into();
                    let cdoc = get_prop(scope, host_win, "document").unwrap_or(nl);
                    let chist = get_prop(scope, host_win, "history").unwrap_or(nl);
                    let cnav = get_prop(scope, host_win, "navigation").unwrap_or(nl);
                    w.set_index(scope, W_REAL_DOC, cdoc);
                    w.set_index(scope, W_REAL_HIST, chist);
                    w.set_index(scope, W_REAL_NAV, cnav);
                }
                if let Some(nav) = ops::create_world_nav(scope, global, ms, w) {
                    set_prop(scope, iso_proxy, "navigation", nav);
                }
                if let Some(hist) = doc::create_world_history(scope, global, ms, w) {
                    set_prop(scope, iso_proxy, "history", hist);
                }
                if let Some(doc_v) = doc::create_world_document(scope, ms, w) {
                    set_prop(scope, iso_proxy, "document", doc_v);
                }
                dom::install_world_win_methods_and_ctors(scope, global, ms, w, iso_proxy);
            }
        }
    }
    rv.set_bool(true);
});

/// Snapshot immutable ES & WebIDL primordials during realm bootstrap (before
/// any untrusted page script runs) so `init_membrane` and `wm_get`/`wm_set`
/// never touch page-tamperable globals or prototypes.
fn capture_membrane_primordials<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let prim = v8::Array::new(scope, MS_LEN as i32);
    if let Some(wm_ctor) = prop_fn(scope, global, "WeakMap") {
        prim.set_index(scope, MS_WM_CTOR, wm_ctor.into());
        if let Some(wm_proto) = prop_obj(scope, wm_ctor.into(), "prototype") {
            set_slot_prop(scope, prim, MS_WM_GET, Some(wm_proto), "get");
            set_slot_prop(scope, prim, MS_WM_SET, Some(wm_proto), "set");
        }
    }
    if let Some(obj_ctor) = prop_obj(scope, global, "Object") {
        prim.set_index(scope, MS_OBJ_CTOR, obj_ctor.into());
        set_slot_prop(
            scope,
            prim,
            MS_OBJ_GOPD,
            Some(obj_ctor),
            "getOwnPropertyDescriptor",
        );
    }
    set_slot_prop(
        scope,
        prim,
        MS_STRUCTURED_CLONE,
        Some(global),
        "structuredClone",
    );
    let ip = iterator_prototype(scope);
    set_slot_opt(scope, prim, MS_ITER_PROTO, ip);
    set_slot_prop(
        scope,
        prim,
        MS_ORIG_MO_CTOR,
        Some(global),
        "MutationObserver",
    );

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
            set_slot_prop(scope, prim, slot, p, prop);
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
            set_slot_getter(scope, prim, slot, p, prop);
        }
    }

    if let Some(real_nav) = prop_obj(scope, global, "navigation") {
        prim.set_index(scope, MS_REAL_NAV, real_nav.into());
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
            set_slot_prop(scope, prim, slot, Some(real_nav), prop);
        }
        let nav_cur_get = get_own_getter(scope, prim, real_nav, "currentEntry")
            .or_else(|| {
                get_proto(scope, global, "Navigation")
                    .and_then(|p| get_own_getter(scope, prim, p, "currentEntry"))
            })
            .map(Into::into);
        set_slot_opt(scope, prim, MS_ORIG_NAV_CUR_GET, nav_cur_get);
    }
    if let Some(real_hist) = prop_obj(scope, global, "history") {
        prim.set_index(scope, MS_REAL_HIST, real_hist.into());
    }
    if let Some(real_doc) = prop_obj(scope, global, "document") {
        prim.set_index(scope, MS_REAL_DOC, real_doc.into());
    }
    prim
}

fn clean_win_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    clean_win: Option<Local<'_, v8::Object>>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    if let Some(cw) = clean_win {
        if let Some(desc) = prop_obj(scope, cw, name) {
            if let Some(getter) = prop_fn(scope, desc, "get") {
                v8::tc_scope!(let tc, scope);
                if let Some(obj) = getter.call(tc, global.into(), &[]).and_then(as_obj) {
                    return Some(obj);
                }
            }
            if let Some(obj) = prop_obj(scope, desc, "value") {
                return Some(obj);
            }
        }
    }
    None
}

fn copy_prim_or<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prim: Option<Local<'_, v8::Array>>,
    ms: Local<'_, v8::Array>,
    slot: u32,
    fallback: impl FnOnce(&mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>>,
) {
    if let Some(v) = prim
        .and_then(|p| p.get_index(scope, slot))
        .filter(|v| !v.is_undefined())
    {
        ms.set_index(scope, slot, v);
        return;
    }
    let val = fallback(scope);
    set_slot_opt(scope, ms, slot, val);
}

fn init_membrane<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let prim_sym = priv_sym(scope, "diting#iso_membrane_primordials");
    let prim = global.get_private(scope, prim_sym).and_then(as_arr);
    let clean_win = priv_get_obj(scope, global, b"diting#g:cdpIsoCleanWin");

    let real_nav = clean_win_obj(scope, global, clean_win, "navigation")
        .or_else(|| prim.and_then(|p| idx_obj(scope, p, MS_REAL_NAV)))
        .or_else(|| prop_obj(scope, global, "navigation"))?;
    let real_hist = clean_win_obj(scope, global, clean_win, "history")
        .or_else(|| prim.and_then(|p| idx_obj(scope, p, MS_REAL_HIST)))
        .or_else(|| prop_obj(scope, global, "history"))?;
    let real_doc = clean_win_obj(scope, global, clean_win, "document")
        .or_else(|| prim.and_then(|p| idx_obj(scope, p, MS_REAL_DOC)))
        .or_else(|| prop_obj(scope, global, "document"))?;
    let wm_ctor = prim
        .and_then(|p| idx_fn(scope, p, MS_WM_CTOR))
        .or_else(|| prop_fn(scope, global, "WeakMap"))?;
    let wm_get_fn = prim.and_then(|p| idx_fn(scope, p, MS_WM_GET)).or_else(|| {
        prop_obj(scope, wm_ctor.into(), "prototype").and_then(|pr| prop_fn(scope, pr, "get"))
    })?;
    let wm_set_fn = prim.and_then(|p| idx_fn(scope, p, MS_WM_SET)).or_else(|| {
        prop_obj(scope, wm_ctor.into(), "prototype").and_then(|pr| prop_fn(scope, pr, "set"))
    })?;
    let obj_ctor = prim
        .and_then(|p| idx_obj(scope, p, MS_OBJ_CTOR))
        .or_else(|| prop_obj(scope, global, "Object"))?;
    let obj_gopd = prim
        .and_then(|p| idx_fn(scope, p, MS_OBJ_GOPD))
        .or_else(|| prop_fn(scope, obj_ctor, "getOwnPropertyDescriptor"))?;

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
    ms.set_index(scope, MS_WM_GET, wm_get_fn.into());
    ms.set_index(scope, MS_WM_SET, wm_set_fn.into());
    ms.set_index(scope, MS_OBJ_CTOR, obj_ctor.into());
    ms.set_index(scope, MS_OBJ_GOPD, obj_gopd.into());
    copy_prim_or(scope, prim, ms, MS_STRUCTURED_CLONE, |sc| {
        get_prop(sc, global, "structuredClone")
    });
    copy_prim_or(scope, prim, ms, MS_ITER_PROTO, iterator_prototype);
    let clean_protos = priv_get_obj(scope, global, b"diting#g:cdpIsoCleanProtos").map(Into::into);
    set_slot_opt(scope, ms, MS_CLEAN_PROTOS, clean_protos);
    if let Some(ldesc) = priv_get_obj(scope, global, b"diting#g:docLocDesc") {
        set_slot_prop(scope, ms, MS_ORIG_DOC_LOC_GET, Some(ldesc), "get");
        set_slot_prop(scope, ms, MS_ORIG_DOC_LOC_SET, Some(ldesc), "set");
    }
    copy_prim_or(scope, prim, ms, MS_ORIG_MO_CTOR, |sc| {
        clean_win
            .and_then(|cw| prop_obj(sc, cw, "MutationObserver"))
            .and_then(|d| get_prop(sc, d, "value"))
            .or_else(|| get_prop(sc, global, "MutationObserver"))
    });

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
        for &(slot, prop) in slots {
            copy_prim_or(scope, prim, ms, slot, |sc| {
                get_proto(sc, global, iface).and_then(|p| get_prop(sc, p, prop))
            });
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
        for &(slot, prop) in slots {
            copy_prim_or(scope, prim, ms, slot, |sc| {
                get_proto(sc, global, iface)
                    .and_then(|p| get_own_getter(sc, ms, p, prop))
                    .map(Into::into)
            });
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
        copy_prim_or(scope, prim, ms, slot, |sc| get_prop(sc, real_nav, prop));
    }
    copy_prim_or(scope, prim, ms, MS_ORIG_NAV_CUR_GET, |sc| {
        get_own_getter(sc, ms, real_nav, "currentEntry")
            .or_else(|| {
                get_proto(sc, global, "Navigation")
                    .and_then(|p| get_own_getter(sc, ms, p, "currentEntry"))
            })
            .map(Into::into)
    });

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
    let ms_sym = priv_sym(scope, "diting#iso_membrane_state");
    let _ = global.set_private(scope, ms_sym, ms.into());
    Some(proxy.into())
}

webidl_cb!(fn cb_wm_entry_get_state(scope, global, args, mut rv) {
    let val = crate::webidl::perf::nav_core::read_nav_entry_state(scope, global, args.data());
    rv.set(val);
});

webidl_cb!(fn cb_iso_worlds_get(scope, global, _, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    let sym = priv_sym(scope, "diting#iso_worlds_proxy");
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
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        return;
    }
    let sym = priv_sym(scope, "diting#iso_worlds_proxy");
    let _ = global.set_private(scope, sym, args.get(0));
});

webidl_cb!(pub(crate) fn cb_cdp_wrap_for_iso_world(scope, global, args, mut rv) {
    let world_id = args.get(0);
    let val = args.get(1);
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set(val);
        return;
    }
    let ms_sym = priv_sym(scope, "diting#iso_membrane_state");
    let ms = global
        .get_private(scope, ms_sym)
        .and_then(as_arr)
        .or_else(|| {
            let _ = init_membrane(scope, global);
            global.get_private(scope, ms_sym).and_then(as_arr)
        });
    if let Some(ms) = ms {
        if let Some(w) = get_world(scope, ms, world_id) {
            let wrapped = dom::maybe_wrap_dom_value(scope, global, ms, w, val);
            rv.set(wrapped);
            return;
        }
    }
    rv.set(val);
});

/// Record `iso_proxy` (the isolated world's `JSGlobalProxy`) on world `world_id`
/// so `document.defaultView` and `window` event listeners wrap `host_win` -> `iso_proxy`.
pub(crate) fn set_world_iso_win(
    scope: &mut v8::PinScope<'_, '_>,
    main_global: Local<'_, v8::Object>,
    world_id: i64,
    iso_proxy: Local<'_, v8::Object>,
) {
    let ms_sym = priv_sym(scope, "diting#iso_membrane_state");
    let Some(ms) = main_global.get_private(scope, ms_sym).and_then(as_arr) else {
        return;
    };
    let wid_v: Local<v8::Value> = v8::Number::new(scope, world_id as f64).into();
    if let Some(w) = get_world(scope, ms, wid_v) {
        w.set_index(scope, W_ISO_WIN, iso_proxy.into());
    }
}

/// Wrap `val` into the isolated world identified by `pair = [ms, w]`.
pub(crate) fn wrap_for_world_pair_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    pair: Local<'_, v8::Array>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(ms) = idx_arr(scope, pair, 0) else {
        return val;
    };
    let Some(w) = idx_arr(scope, pair, 1) else {
        return val;
    };
    dom::maybe_wrap_dom_value(scope, global, ms, w, val)
}

/// If `receiver` is a world-membrane Proxy (e.g. `Document.prototype.querySelector.call(isoDoc, ...)`),
/// wrap `val` back into `receiver`'s isolated world; otherwise return `val` unchanged.
pub(crate) fn wrap_if_receiver_is_membrane<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    receiver: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(pair) = super::dispatch::membrane_world_of(scope, receiver) else {
        return val;
    };
    wrap_for_world_pair_arr(scope, global, pair, val)
}

pub(crate) fn install_world_membrane(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let prim = capture_membrane_primordials(scope, global);
    let prim_sym = priv_sym(scope, "diting#iso_membrane_primordials");
    let _ = global.set_private(scope, prim_sym, prim.into());
    let gf = make_native_fn(scope, cb_iso_worlds_get, "", 0, None);
    let sf = make_native_fn(scope, cb_iso_worlds_set, "", 1, None);
    if let (Some(gf), Some(sf)) = (gf, sf) {
        crate::webidl::core::v8_util::cdp_ns_set_accessor(scope, global, "iso_worlds", gf, sf);
    }
}
