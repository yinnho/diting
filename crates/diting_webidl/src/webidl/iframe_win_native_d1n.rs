//! Native V8 callbacks and `v8::Proxy` builders for iframe realm isolation
//! (replaces the 4 `new Function` JS blobs in `iframe_win_d1n.rs` and the
//! scope-proxy `new Function` JS blob in `iframe_proxy_d1n.rs`).

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::{new_weak_map, wm_set};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_fn, idx_obj, prop_bool, prop_fn, prop_obj, webidl_cb,
};
use super::value_families::call_method;
use v8::{Local, PropertyAttribute};

webidl_cb!(
    fn cb_shadow_noop() {}
);

webidl_cb!(fn cb_illegal_ctor(scope, _args) {
    let m = v8_str(scope, "Illegal constructor");
    let te = v8::Exception::type_error(scope, m);
    scope.throw_exception(te);
});

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy
webidl_cb!(fn cb_iframe_fn_apply(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(host_fn) = idx_fn(scope, pack, 0) else {
        return;
    };
    let Some(win_v) = pack.get_index(scope, 1) else {
        return;
    };
    let Some(host_global_v) = pack.get_index(scope, 2) else {
        return;
    };
    let this_arg = args.get(1);
    let arg_list = args.get(2);
    let recv = if this_arg.strict_equals(win_v) {
        host_global_v
    } else {
        this_arg
    };
    let Some(reflect) = prop_obj(scope, global, "Reflect") else {
        return;
    };
    if let Some(res) = call_method(scope, reflect, "apply", &[host_fn.into(), recv, arg_list]) {
        rv.set(res);
    }
});

// pack: [0] hostFn, [1] win, [2] hostGlobal, [3] proxy
webidl_cb!(fn cb_iframe_fn_construct(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(host_fn) = idx_fn(scope, pack, 0) else {
        return;
    };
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
    let Some(reflect) = prop_obj(scope, global, "Reflect") else {
        return;
    };
    if let Some(res) = call_method(
        scope,
        reflect,
        "construct",
        &[host_fn.into(), arg_list, eff_nt],
    ) {
        rv.set(res);
    }
});

pub(super) fn wrap_iframe_fn_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Function>,
    win: Local<'_, v8::Object>,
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
            .filter(|v| v.is_object())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, obj_ctor, "defineProperty", &[shadow.into(), k, d]);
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

    let wm_opt = prop_obj(scope, host_global, "__diting_fnRealmWin").or_else(|| {
        let m = new_weak_map(scope, host_global)?;
        v8::tc_scope!(let tc, scope);
        let wk = v8_str(tc, "__diting_fnRealmWin");
        let _ =
            host_global.define_own_property(tc, wk.into(), m.into(), PropertyAttribute::DONT_ENUM);
        if tc.has_caught() {
            tc.reset();
        }
        Some(m)
    });
    if let Some(wm) = wm_opt {
        v8::tc_scope!(let tc, scope);
        wm_set(tc, wm, proxy.into(), win.into());
        wm_set(tc, wm, shadow.into(), win.into());
        if tc.has_caught() {
            tc.reset();
        }
    }
    Some(proxy.into())
}

// pack: [0] hostDomEx, [1] childDomExProto, [2] childDomExCtor
webidl_cb!(fn cb_child_dom_ex_ctor(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(host_de) = idx_fn(scope, pack, 0) else {
        return;
    };
    let Some(child_proto) = pack.get_index(scope, 1) else {
        return;
    };
    let Some(self_ctor) = pack.get_index(scope, 2) else {
        return;
    };
    let nt = args.new_target();
    if nt.is_undefined() {
        let m = v8_str(
            scope,
            "Failed to construct 'DOMException': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return;
    }
    let Some(reflect) = prop_obj(scope, global, "Reflect") else {
        return;
    };
    let arg_arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        let _ = arg_arr.set_index(scope, i as u32, args.get(i));
    }
    let Some(inst) = call_method(
        scope,
        reflect,
        "construct",
        &[host_de.into(), arg_arr.into()],
    )
    .and_then(as_obj) else {
        return;
    };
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

pub(super) fn install_iframe_globals_native(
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

    // 3. Copy & wrap snapshot frame globals
    for i in 0..fg.length() {
        let Some(entry) = idx_arr(scope, fg, i) else {
            continue;
        };
        let (Some(k), Some(d_val)) = (entry.get_index(scope, 0), entry.get_index(scope, 1)) else {
            continue;
        };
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

// pack: [0] win, [1] od (WeakMap), [2] proxy
webidl_cb!(fn cb_iframe_doc_ctor_construct(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(win) = idx_obj(scope, pack, 0) else {
        return;
    };
    let Some(od) = idx_obj(scope, pack, 1) else {
        return;
    };
    let proxy_v = pack
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let target = args.get(0);
    let arg_list = args.get(1);
    let nt = args.get(2);
    let eff_nt = if nt.strict_equals(proxy_v) {
        target
    } else {
        nt
    };
    let Some(reflect) = prop_obj(scope, global, "Reflect") else {
        return;
    };
    let Some(n) = call_method(scope, reflect, "construct", &[target, arg_list, eff_nt]) else {
        return;
    };
    if let Some(doc) = get_prop(scope, win, "document") {
        let _ = call_method(scope, od, "set", &[n, doc]);
    }
    rv.set(n);
});

pub(super) fn make_iframe_doc_ctor_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    base_ctor: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    od: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pack = v8::Array::new(scope, 3);
    let _ = pack.set_index(scope, 0, win.into());
    let _ = pack.set_index(scope, 1, od);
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
    let _ = pack.set_index(scope, 2, proxy.into());
    Some(proxy.into())
}

// ---------------------------------------------------------------------------
// Iframe scope proxy (replaces __diting_mkIframeScopeProxy in iframe_proxy_d1n.rs)
// ---------------------------------------------------------------------------

// pack: [0] host, [1] et, [2] objProto, [3] winProto
webidl_cb!(fn cb_iframe_scope_has(scope, global, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let Some(target) = as_obj(args.get(0)) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let k = args.get(1);
    let Some(host) = idx_obj(scope, pack, 0) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let Some(obj_proto) = idx_obj(scope, pack, 2) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let desc = prop_obj(scope, global, "Object")
        .and_then(|oc| {
            call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[target.into(), k],
            )
        })
        .and_then(as_obj);
    if let Some(d) = desc {
        if !prop_bool(scope, d, "configurable") {
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
    }
    let ks = if k.is_string() {
        Some(k.to_rust_string_lossy(scope))
    } else {
        None
    };
    if ks.as_deref() == Some("eval") {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    if k.is_symbol() || obj_proto.has(scope, k).unwrap_or(false) {
        rv.set(v8::Boolean::new(scope, desc.is_some()).into());
        return;
    }
    if !target.has(scope, k).unwrap_or(false) {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    if matches!(
        ks.as_deref(),
        Some(
            "addEventListener"
                | "removeEventListener"
                | "dispatchEvent"
                | "localStorage"
                | "sessionStorage"
        )
    ) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    if !host.has(scope, k).unwrap_or(false) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let tv = target.get(scope, k);
    let hv = host.get(scope, k);
    let diff = match (tv, hv) {
        (Some(a), Some(b)) => !a.strict_equals(b),
        _ => true,
    };
    rv.set(v8::Boolean::new(scope, diff).into());
});

webidl_cb!(fn cb_iframe_scope_get(scope, args, mut rv) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    let Some(et_v) = pack.get_index(scope, 1) else {
        return;
    };
    let ks = if k.is_string() {
        Some(k.to_rust_string_lossy(scope))
    } else {
        None
    };
    if matches!(
        ks.as_deref(),
        Some("window" | "self" | "frames" | "globalThis")
    ) {
        rv.set(et_v);
        return;
    }
    let Some(v) = target.get(scope, k) else {
        return;
    };
    if v.is_function() {
        let obj_proto = idx_obj(scope, pack, 2);
        let win_proto = idx_obj(scope, pack, 3);
        let in_win_proto = win_proto.is_some_and(|wp| wp.has(scope, k).unwrap_or(false));
        let in_obj_proto = obj_proto.is_some_and(|op| op.has(scope, k).unwrap_or(false));
        if in_win_proto && !in_obj_proto {
            let bind_this = if matches!(
                ks.as_deref(),
                Some("addEventListener" | "removeEventListener" | "dispatchEvent")
            ) {
                et_v
            } else {
                target.into()
            };
            if let Some(vo) = as_obj(v) {
                if let Some(bound) = call_method(scope, vo, "bind", &[bind_this]) {
                    rv.set(bound);
                    return;
                }
            }
        }
    }
    rv.set(v);
});

webidl_cb!(fn cb_iframe_scope_set(scope, global, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let val = args.get(2);
    if let Some(reflect) = prop_obj(scope, global, "Reflect") {
        if let Some(res) = call_method(scope, reflect, "set", &[target, k, val, target]) {
            rv.set(res);
            return;
        }
    }
    rv.set(v8::Boolean::new(scope, false).into());
});

pub(super) fn make_iframe_scope_proxy_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    win_et: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj_proto = prop_obj(scope, host, "Object")
        .and_then(|o| get_prop(scope, o, "prototype"))
        .unwrap_or_else(|| v8::null(scope).into());
    let win_proto = win
        .get_prototype(scope)
        .unwrap_or_else(|| v8::null(scope).into());
    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, host.into());
    let _ = pack.set_index(scope, 1, win_et.into());
    let _ = pack.set_index(scope, 2, obj_proto);
    let _ = pack.set_index(scope, 3, win_proto);

    let handler = v8::Object::new(scope);
    let f_has = mk_fn(scope, cb_iframe_scope_has, "has", 2, pack.into());
    let f_get = mk_fn(scope, cb_iframe_scope_get, "get", 2, pack.into());
    let f_set = mk_fn(scope, cb_iframe_scope_set, "set", 3, pack.into());
    set_prop(scope, handler, "has", f_has.into());
    set_prop(scope, handler, "get", f_get.into());
    set_prop(scope, handler, "set", f_set.into());
    v8::Proxy::new(scope, win, handler).map(Local::<v8::Object>::from)
}

// ---------------------------------------------------------------------------
// __ariaQuerySelectorAll empty async iterable (snapshot-baked via ext_refs!)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_empty_async_next(scope, global, _args, mut rv) {
    let res = v8::Object::new(scope);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, res, "value", undef);
    set_prop(scope, res, "done", tr.into());
    if let Some(prom) = prop_obj(scope, global, "Promise") {
        if let Some(resolved) = call_method(scope, prom, "resolve", &[res.into()]) {
            rv.set(resolved);
        }
    }
});

webidl_cb!(fn cb_ret_this(_scope, args, mut rv) {
    rv.set(args.this().into());
});

webidl_cb!(pub(super) fn cb_aria_qsa(scope, _args, mut rv) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let iter = v8::Object::new(scope);
    let next_f = mk_fn(scope, cb_empty_async_next, "next", 0, undef);
    let ret_f = mk_fn(scope, cb_empty_async_next, "return", 0, undef);
    let self_f = mk_fn(scope, cb_ret_this, "", 0, undef);
    set_prop(scope, iter, "next", next_f.into());
    set_prop(scope, iter, "return", ret_f.into());
    let sym = v8::Symbol::get_async_iterator(scope);
    let _ = iter.set(scope, sym.into(), self_f.into());
    rv.set(iter.into());
});
