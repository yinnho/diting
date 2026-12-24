//! Native V8 callbacks and `v8::Proxy` builders for iframe realm isolation
//! (replaces the 4 `new Function` JS blobs in `iframe_win_d1n.rs` and the
//! scope-proxy `new Function` JS blob in `iframe_proxy_d1n.rs`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_fn, idx_obj, priv_set, prop_bool, prop_fn, prop_obj,
    webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::dom_wrap_sel::{mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::{Local, PropertyAttribute};

pub(crate) const PRIV_FN_REALM_WIN: &[u8] = b"diting#fnRealmWin";
pub(crate) const PRIV_CURRENT_REALM_WIN: &[u8] = b"diting#curRealmWin";

/// Return the current settings object's `_IframeWindow` when running inside a
/// wrapped iframe constructor or static/prototype method (e.g. `iframe.Request`,
/// `iframe.Response.redirect`, `iframe.XMLHttpRequest`).
pub(crate) fn current_realm_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    crate::webidl::core::v8_util::priv_get_obj(scope, global, PRIV_CURRENT_REALM_WIN)
}

fn swap_current_realm_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let prev = crate::webidl::core::v8_util::priv_get(scope, global, PRIV_CURRENT_REALM_WIN)
        .unwrap_or_else(|| v8::undefined(scope).into());
    priv_set(scope, global, PRIV_CURRENT_REALM_WIN, win);
    prev
}

webidl_cb!(
    fn cb_shadow_noop() {}
);

webidl_cb!(fn cb_illegal_ctor(scope, _args) {
    let m = v8_str(scope, "Illegal constructor");
    let te = v8::Exception::type_error(scope, m);
    scope.throw_exception(te);
});

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy
webidl_cb!(fn cb_iframe_fn_apply(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let host_fn = idx_fn(scope, pack, 0)?;
    let win_v = pack.get_index(scope, 1)?;
    let host_global_v = pack.get_index(scope, 2)?;
    let this_arg = args.get(1);
    let arg_list = args.get(2);
    let unwrapped_this = as_obj(this_arg)
        .map(|o| Local::<v8::Value>::from(super::iframe_context::unwrap_iframe_win(scope, o)))
        .unwrap_or(this_arg);
    let recv = if unwrapped_this.strict_equals(win_v) {
        host_global_v
    } else {
        this_arg
    };
    let reflect = prop_obj(scope, global, "Reflect")?;
    let prev_realm = swap_current_realm_win(scope, global, win_v);
    let res = call_method(scope, reflect, "apply", &[host_fn.into(), recv, arg_list]);
    priv_set(scope, global, PRIV_CURRENT_REALM_WIN, prev_realm);
    rv_opt(&mut rv, res);
});

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy
webidl_cb!(fn cb_iframe_fn_construct(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let host_fn = idx_fn(scope, pack, 0)?;
    let win_v = pack.get_index(scope, 1)?;
    let proxy_v = pack
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let arg_list = args.get(1);
    let new_target = args.get(2);
    let eff_nt: Local<v8::Value> = if new_target.strict_equals(proxy_v) {
        host_fn.into()
    } else {
        new_target
    };
    let reflect = prop_obj(scope, global, "Reflect")?;
    let prev_realm = swap_current_realm_win(scope, global, win_v);
    let constructed = call_method(
        scope,
        reflect,
        "construct",
        &[host_fn.into(), arg_list, eff_nt],
    );
    priv_set(scope, global, PRIV_CURRENT_REALM_WIN, prev_realm);
    if let Some(res) = constructed {
        if let Some(res_obj) = as_obj(res) {
            priv_set(scope, res_obj, PRIV_FN_REALM_WIN, win_v);
        }
        rv.set(res);
    }
});

pub(crate) fn wrap_iframe_fn_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    wrap_iframe_fn_native_inner(scope, host_global, host_fn, win, true)
}

fn wrap_iframe_fn_native_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    win: Local<'_, v8::Object>,
    wrap_static_fns: bool,
) -> Option<Local<'s, v8::Value>> {
    let obj_ctor = prop_obj(scope, host_global, "Object")?;
    let reflect = prop_obj(scope, host_global, "Reflect")?;
    let host_fn_obj: Local<v8::Object> = host_fn.into();
    let pk = v8_str(scope, "prototype");
    let has_proto = host_fn_obj
        .has_own_property(scope, pk.into())
        .unwrap_or(false);
    let is_proxy_ctor = get_prop(scope, host_global, "Proxy")
        .is_some_and(|pv| Local::<v8::Value>::from(host_fn).strict_equals(pv));

    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let shadow: Local<v8::Object> = if has_proto {
        let s = mk_ctor(scope, cb_shadow_noop, "", 0, undef);
        if let Some(pd) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[host_fn_obj.into(), pk.into()],
        )
        .and_then(as_obj)
        {
            let vk = v8_str(scope, "value");
            if pd.has(scope, vk.into()).unwrap_or(false) {
                if let Some(pval) = get_prop(scope, pd, "value") {
                    let writable = prop_bool(scope, pd, "writable");
                    let attrs = if !writable {
                        PropertyAttribute::DONT_ENUM
                            | PropertyAttribute::DONT_DELETE
                            | PropertyAttribute::READ_ONLY
                    } else {
                        PropertyAttribute::DONT_ENUM | PropertyAttribute::DONT_DELETE
                    };
                    v8::tc_scope!(let tc, scope);
                    let ok = s
                        .define_own_property(tc, pk.into(), pval, attrs)
                        .unwrap_or(false);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    if !ok {
                        set_prop(tc, s.into(), "prototype", pval);
                    }
                }
            }
        }
        s.into()
    } else if is_proxy_ctor {
        let base = mk_ctor(scope, cb_shadow_noop, "", 0, undef);
        call_method(scope, base.into(), "bind", &[])
            .and_then(as_obj)
            .unwrap_or_else(|| base.into())
    } else {
        mk_fn(scope, cb_shadow_noop, "", 0, undef).into()
    };

    for prop in ["name", "length"] {
        let k = v8_str(scope, prop);
        if let Some(desc) = call_method(
            scope,
            obj_ctor,
            "getOwnPropertyDescriptor",
            &[host_fn_obj.into(), k.into()],
        )
        .and_then(as_obj)
        {
            let vk = v8_str(scope, "value");
            if desc.has(scope, vk.into()).unwrap_or(false) {
                if let Some(val) = get_prop(scope, desc, "value") {
                    v8::tc_scope!(let tc, scope);
                    let _ = shadow.define_own_property(
                        tc,
                        k.into(),
                        val,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
    }

    if let Some(keys) =
        call_method(scope, reflect, "ownKeys", &[host_fn_obj.into()]).and_then(as_arr)
    {
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            if k.is_string() {
                let ks = k.to_rust_string_lossy(scope);
                if matches!(
                    ks.as_str(),
                    "prototype" | "name" | "length" | "arguments" | "caller"
                ) {
                    continue;
                }
            }
            if let Some(d) = call_method(
                scope,
                obj_ctor,
                "getOwnPropertyDescriptor",
                &[host_fn_obj.into(), k],
            )
            .and_then(as_obj)
            {
                if wrap_static_fns {
                    if let Some(fv) = get_prop(scope, d, "value").and_then(as_fn) {
                        if let Some(wf) =
                            wrap_iframe_fn_native_inner(scope, host_global, fv, win, false)
                        {
                            set_prop(scope, d, "value", wf);
                        }
                    }
                }
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    obj_ctor,
                    "defineProperty",
                    &[shadow.into(), k, d.into()],
                );
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
    let _ = shadow.set_prototype(scope, host_fn.into());

    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, host_fn.into());
    let _ = pack.set_index(scope, 1, win.into());
    let _ = pack.set_index(scope, 2, host_global.into());

    let traps = v8::Object::new(scope);
    let apply_f = mk_fn(scope, cb_iframe_fn_apply, "apply", 3, pack.into());
    set_prop(scope, traps, "apply", apply_f.into());
    if has_proto || is_proxy_ctor {
        let ctor_f = mk_fn(scope, cb_iframe_fn_construct, "construct", 3, pack.into());
        set_prop(scope, traps, "construct", ctor_f.into());
    }
    let proxy = v8::Proxy::new(scope, shadow, traps)?;
    let _ = pack.set_index(scope, 3, proxy.into());

    priv_set(scope, shadow, PRIV_FN_REALM_WIN, win.into());
    Some(proxy.into())
}

// pack: [0] hostCtor, [1] childProto, [2] childCtor, [3] ifaceName
webidl_cb!(fn cb_child_dom_ex_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let host_de = idx_fn(scope, pack, 0)?;
    let child_proto = pack.get_index(scope, 1)?;
    let self_ctor = pack.get_index(scope, 2)?;
    let iface_name = pack
        .get_index(scope, 3)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "DOMException".to_string());
    let nt = args.new_target();
    if nt.is_undefined() {
        let m = v8_str(
            scope,
            &format!("Failed to construct '{iface_name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    let reflect = prop_obj(scope, global, "Reflect")?;
    let arg_arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        let _ = arg_arr.set_index(scope, i as u32, args.get(i));
    }
    let inst = call_method(
        scope,
        reflect,
        "construct",
        &[host_de.into(), arg_arr.into()],
    )
    .and_then(as_obj)?;
    let target_proto = if nt.strict_equals(self_ctor) {
        child_proto
    } else {
        as_obj(nt)
            .and_then(|o| get_prop(scope, o, "prototype"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or(child_proto)
    };
    let _ = inst.set_prototype(scope, target_proto);
    rv.set(inst.into());
});

fn install_child_subproto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    obj_ctor: Local<'_, v8::Object>,
    iface_name: &str,
    arity: i32,
) {
    let Some(host_ctor) = prop_fn(scope, host_global, iface_name) else {
        return;
    };
    let host_ctor_obj: Local<v8::Object> = host_ctor.into();
    let Some(host_proto) = get_prop(scope, host_ctor_obj, "prototype").and_then(as_obj) else {
        return;
    };
    let Some(child_proto) =
        call_method(scope, obj_ctor, "create", &[host_proto.into()]).and_then(as_obj)
    else {
        return;
    };
    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, host_ctor.into());
    let _ = pack.set_index(scope, 1, child_proto.into());
    let name_v = v8_str(scope, iface_name);
    let _ = pack.set_index(scope, 3, name_v.into());
    let child_ctor = mk_ctor(scope, cb_child_dom_ex_ctor, iface_name, arity, pack.into());
    let _ = pack.set_index(scope, 2, child_ctor.into());
    let tr = v8::Boolean::new(scope, true);
    v8::tc_scope!(let tc, scope);
    let ik = v8_str(tc, "_isChildRealmCtor");
    let _ = child_ctor.define_own_property(
        tc,
        ik.into(),
        tr.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let ck = v8_str(tc, "constructor");
    let _ = child_proto.define_own_property(
        tc,
        ck.into(),
        child_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    let pk = v8_str(tc, "prototype");
    let _ = child_ctor.define_own_property(
        tc,
        pk.into(),
        child_proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    let wk = v8_str(tc, iface_name);
    let _ = win.define_own_property(
        tc,
        wk.into(),
        child_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    if tc.has_caught() {
        tc.reset();
    }
}

pub(crate) fn install_iframe_globals_native(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    fg: Local<'_, v8::Array>,
) {
    let Some(obj_ctor) = prop_obj(scope, host_global, "Object") else {
        return;
    };
    let Some(reflect) = prop_obj(scope, host_global, "Reflect") else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let tr = v8::Boolean::new(scope, true);

    // 1. Per-iframe HTMLTemplateElement constructor + prototype
    if let (Some(host_tpl_proto), Some(host_html_proto)) = (
        prop_obj(scope, host_global, "HTMLTemplateElement")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj),
        prop_obj(scope, host_global, "HTMLElement").and_then(|c| get_prop(scope, c, "prototype")),
    ) {
        if let Some(child_proto) =
            call_method(scope, obj_ctor, "create", &[host_html_proto]).and_then(as_obj)
        {
            if let Some(tkeys) =
                call_method(scope, reflect, "ownKeys", &[host_tpl_proto.into()]).and_then(as_arr)
            {
                for i in 0..tkeys.length() {
                    let Some(tk) = tkeys.get_index(scope, i) else {
                        continue;
                    };
                    if tk.is_string() && tk.to_rust_string_lossy(scope) == "constructor" {
                        continue;
                    }
                    if let Some(td) = call_method(
                        scope,
                        obj_ctor,
                        "getOwnPropertyDescriptor",
                        &[host_tpl_proto.into(), tk],
                    )
                    .filter(|v| v.is_object())
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = call_method(
                            tc,
                            obj_ctor,
                            "defineProperty",
                            &[child_proto.into(), tk, td],
                        );
                        if tc.has_caught() {
                            tc.reset();
                        }
                    }
                }
            }
            let child_ctor = mk_ctor(scope, cb_illegal_ctor, "HTMLTemplateElement", 0, undef);
            {
                v8::tc_scope!(let tc, scope);
                let ik = v8_str(tc, "_isChildRealmCtor");
                let _ = child_ctor.define_own_property(
                    tc,
                    ik.into(),
                    tr.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                let ck = v8_str(tc, "constructor");
                let _ = child_proto.define_own_property(
                    tc,
                    ck.into(),
                    child_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let pk = v8_str(tc, "prototype");
                let _ = child_ctor.define_own_property(
                    tc,
                    pk.into(),
                    child_proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                let wk = v8_str(tc, "HTMLTemplateElement");
                let _ = win.define_own_property(
                    tc,
                    wk.into(),
                    child_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(root) =
                prop_obj(scope, win, "document").and_then(|d| prop_obj(scope, d, "_root"))
            {
                if prop_fn(scope, root, "querySelectorAll").is_some() {
                    let sel = v8_str(scope, "template");
                    if let Some(tpls) =
                        call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
                    {
                        let len = get_prop(scope, tpls, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for i in 0..len {
                            if let Some(el) = tpls.get_index(scope, i).and_then(as_obj) {
                                v8::tc_scope!(let tc, scope);
                                let _ = el.set_prototype(tc, child_proto.into());
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Per-iframe DOMException constructor + prototype
    if let Some(host_de) = prop_fn(scope, host_global, "DOMException") {
        let host_de_obj: Local<v8::Object> = host_de.into();
        if let Some(host_de_proto) = get_prop(scope, host_de_obj, "prototype").and_then(as_obj) {
            let super_proto = host_de_proto
                .get_prototype(scope)
                .unwrap_or_else(|| v8::null(scope).into());
            if let Some(child_de_proto) =
                call_method(scope, obj_ctor, "create", &[super_proto]).and_then(as_obj)
            {
                if let Some(pkeys) =
                    call_method(scope, reflect, "ownKeys", &[host_de_proto.into()]).and_then(as_arr)
                {
                    for i in 0..pkeys.length() {
                        let Some(pk) = pkeys.get_index(scope, i) else {
                            continue;
                        };
                        if pk.is_string() && pk.to_rust_string_lossy(scope) == "constructor" {
                            continue;
                        }
                        if let Some(pd) = call_method(
                            scope,
                            obj_ctor,
                            "getOwnPropertyDescriptor",
                            &[host_de_proto.into(), pk],
                        )
                        .filter(|v| v.is_object())
                        {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(
                                tc,
                                obj_ctor,
                                "defineProperty",
                                &[child_de_proto.into(), pk, pd],
                            );
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                }
                let pack = v8::Array::new(scope, 3);
                let _ = pack.set_index(scope, 0, host_de.into());
                let _ = pack.set_index(scope, 1, child_de_proto.into());
                let child_de_ctor =
                    mk_ctor(scope, cb_child_dom_ex_ctor, "DOMException", 0, pack.into());
                let _ = pack.set_index(scope, 2, child_de_ctor.into());
                if let Some(ckeys) =
                    call_method(scope, reflect, "ownKeys", &[host_de_obj.into()]).and_then(as_arr)
                {
                    for i in 0..ckeys.length() {
                        let Some(ck) = ckeys.get_index(scope, i) else {
                            continue;
                        };
                        if ck.is_string() {
                            let s = ck.to_rust_string_lossy(scope);
                            if matches!(
                                s.as_str(),
                                "prototype" | "name" | "length" | "arguments" | "caller"
                            ) {
                                continue;
                            }
                        }
                        if let Some(cd) = call_method(
                            scope,
                            obj_ctor,
                            "getOwnPropertyDescriptor",
                            &[host_de_obj.into(), ck],
                        )
                        .filter(|v| v.is_object())
                        {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(
                                tc,
                                obj_ctor,
                                "defineProperty",
                                &[child_de_ctor.into(), ck, cd],
                            );
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                }
                {
                    v8::tc_scope!(let tc, scope);
                    let lk = v8_str(tc, "length");
                    let z = v8::Integer::new(tc, 0);
                    let _ = child_de_ctor.define_own_property(
                        tc,
                        lk.into(),
                        z.into(),
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                    let nk = v8_str(tc, "name");
                    let nv = v8_str(tc, "DOMException");
                    let _ = child_de_ctor.define_own_property(
                        tc,
                        nk.into(),
                        nv.into(),
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                    let ik = v8_str(tc, "_isChildRealmCtor");
                    let _ = child_de_ctor.define_own_property(
                        tc,
                        ik.into(),
                        tr.into(),
                        PropertyAttribute::READ_ONLY
                            | PropertyAttribute::DONT_ENUM
                            | PropertyAttribute::DONT_DELETE,
                    );
                    let ck = v8_str(tc, "constructor");
                    let _ = child_de_proto.define_own_property(
                        tc,
                        ck.into(),
                        child_de_ctor.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                    let pk = v8_str(tc, "prototype");
                    let _ = child_de_ctor.define_own_property(
                        tc,
                        pk.into(),
                        child_de_proto.into(),
                        PropertyAttribute::READ_ONLY
                            | PropertyAttribute::DONT_ENUM
                            | PropertyAttribute::DONT_DELETE,
                    );
                    let wk = v8_str(tc, "DOMException");
                    let _ = win.define_own_property(
                        tc,
                        wk.into(),
                        child_de_ctor.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
    }

    // 2b. Per-iframe isolated TrustedTypePolicyFactory so iframe policies and
    // CSP metadata do not collide with the parent window's `trustedTypes`.
    if let Some(tt_proto) = prop_obj(scope, host_global, "TrustedTypePolicyFactory")
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        let isolated = v8::Object::with_prototype_and_properties(scope, tt_proto, &[], &[]);
        let tk = v8_str(scope, "trustedTypes");
        v8::tc_scope!(let tc, scope);
        let _ = win.define_own_property(tc, tk.into(), isolated.into(), PropertyAttribute::NONE);
        if tc.has_caught() {
            tc.reset();
        }
    }

    // 2c. Per-iframe `MessageEvent` and `Blob` constructors with distinct
    // realm prototypes (`Object.create(hostProto)` + own `.constructor`) so
    // `event.constructor === iframe.MessageEvent` and
    // `event.data.constructor === iframe.Blob` hold while preserving cross-realm
    // host brand checks.
    install_child_subproto_ctor(scope, host_global, win, obj_ctor, "MessageEvent", 1);
    install_child_subproto_ctor(scope, host_global, win, obj_ctor, "Blob", 0);

    // 2d. Per-iframe `Image` and `Audio` constructors bound to `win` so
    // `new Image()` / `new Audio()` inside async/microtask continuations
    // still create elements owned by this iframe's document & CSP.
    for (ctor_name, proto_ctor, cb) in [
        (
            "Image",
            "HTMLImageElement",
            crate::webidl::html::htmlelem_img_win::cb_image_ctor as v8::FunctionCallback,
        ),
        (
            "Audio",
            "HTMLAudioElement",
            crate::webidl::html::htmlelem_img_win::cb_audio_ctor as v8::FunctionCallback,
        ),
    ] {
        if let Some(c) = v8::Function::builder_raw(cb)
            .data(win.into())
            .length(0)
            .build(scope)
        {
            let nm = v8_str(scope, ctor_name);
            c.set_name(nm);
            if let Some(p) = prop_obj(scope, host_global, proto_ctor)
                .and_then(|pc| get_prop(scope, pc, "prototype"))
            {
                let co: Local<v8::Object> = c.into();
                set_prop(scope, co, "prototype", p);
            }
            v8::tc_scope!(let tc, scope);
            let k = v8_str(tc, ctor_name);
            let _ = win.define_own_property(tc, k.into(), c.into(), PropertyAttribute::DONT_ENUM);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }

    // 3. Copy & wrap snapshot frame globals
    for i in 0..fg.length() {
        let Some(entry) = idx_arr(scope, fg, i) else {
            continue;
        };
        let (Some(k), Some(d_val)) = (entry.get_index(scope, 0), entry.get_index(scope, 1)) else {
            continue;
        };
        if k.is_string() {
            let ks = k.to_rust_string_lossy(scope);
            if ks == "onerror" || ks == "trustedTypes" {
                continue;
            }
        }
        if win.has(scope, k).unwrap_or(true) {
            continue;
        }
        let Some(d) = as_obj(d_val) else {
            continue;
        };
        if let Some(fn_val) = get_prop(scope, d, "value").and_then(as_fn) {
            if let Some(wrapped) = wrap_iframe_fn_native(scope, host_global, fn_val, win) {
                let mut attrs = PropertyAttribute::NONE;
                if !prop_bool(scope, d, "writable") {
                    attrs = attrs | PropertyAttribute::READ_ONLY;
                }
                if !prop_bool(scope, d, "enumerable") {
                    attrs = attrs | PropertyAttribute::DONT_ENUM;
                }
                if !prop_bool(scope, d, "configurable") {
                    attrs = attrs | PropertyAttribute::DONT_DELETE;
                }
                if let Ok(name_k) = Local::<v8::Name>::try_from(k) {
                    v8::tc_scope!(let tc, scope);
                    let _ = win.define_own_property(tc, name_k, wrapped, attrs);
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        } else {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, obj_ctor, "defineProperty", &[win.into(), k, d.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Text / Comment iframe constructor proxy (replaces __diting_mkIframeDocCtor)
// ---------------------------------------------------------------------------

// pack: [0] win, [1] proxy
webidl_cb!(fn cb_iframe_doc_ctor_construct(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let win = idx_obj(scope, pack, 0)?;
    let proxy_v = pack
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let target = args.get(0);
    let arg_list = args.get(1);
    let nt = args.get(2);
    let eff_nt = if nt.strict_equals(proxy_v) {
        target
    } else {
        nt
    };
    let reflect = prop_obj(scope, global, "Reflect")?;
    let n = call_method(scope, reflect, "construct", &[target, arg_list, eff_nt])?;
    if let Some(doc) = get_prop(scope, win, "document") {
        crate::webidl::core::v8_util::owner_doc_set(scope, global, n, doc);
    }
    rv.set(n);
});

pub(crate) fn make_iframe_doc_ctor_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base_ctor: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pack = v8::Array::new(scope, 2);
    let _ = pack.set_index(scope, 0, win.into());
    let handler = v8::Object::new(scope);
    let cf = mk_fn(
        scope,
        cb_iframe_doc_ctor_construct,
        "construct",
        3,
        pack.into(),
    );
    set_prop(scope, handler, "construct", cf.into());
    let proxy = v8::Proxy::new(scope, base_ctor, handler)?;
    let _ = pack.set_index(scope, 1, proxy.into());
    Some(proxy.into())
}
