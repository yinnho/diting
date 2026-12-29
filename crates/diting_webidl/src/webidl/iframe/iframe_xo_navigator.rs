//! Chrome-shaped child-realm `Navigator` (`PluginArray`, `MimeTypeArray`,
//! `NetworkInformation`, `Geolocation`, `BatteryManager`, frozen `languages`,
//! and isolated WebIDL sub-API proxies) for cross-origin/sandboxed iframes.

use v8::{self, Local, PropertyAttribute};

use super::iframe_xo_globals::{
    def_live_prim_getter, def_proto_const_getter, def_proto_getter, def_proto_method,
    make_child_iface,
};
use super::iframe_xo_isolation::{build_xo_obj_proxy, cb_xo_bound_method_forward};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get, priv_set, prop_i32, prop_obj, prop_u32,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

const PRIV_XO_LANGS_KEY: &[u8] = b"diting#xoLangsKey";
const PRIV_XO_LANGS_VAL: &[u8] = b"diting#xoLangsVal";
const PRIV_XO_NAV_SUB_CACHE: &[u8] = b"diting#xoNavSubCache";

fn copy_prim_str(
    cscope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Object>,
    key: &str,
    default: &str,
) -> String {
    get_prop(cscope, src, key)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(cscope))
        .unwrap_or_else(|| default.to_string())
}

fn build_child_plugin_array<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    top_nav: Local<'_, v8::Object>,
    is_mime: bool,
) -> Local<'s, v8::Object> {
    let arr_iface = if is_mime {
        "MimeTypeArray"
    } else {
        "PluginArray"
    };
    let item_iface = if is_mime { "MimeType" } else { "Plugin" };
    let arr_proto = make_child_iface(cscope, child_proxy, arr_iface);
    let item_proto = make_child_iface(cscope, child_proxy, item_iface);

    if let Some(arr_ctor) = prop_obj(cscope, child_proxy, "Array")
        && let Some(ap) = prop_obj(cscope, arr_ctor, "prototype")
    {
        let it_sym = v8::Symbol::get_iterator(cscope);
        if let Some(it_fn) = ap.get(cscope, it_sym.into()) {
            let _ = arr_proto.define_own_property(
                cscope,
                it_sym.into(),
                it_fn,
                PropertyAttribute::DONT_ENUM,
            );
            let _ = item_proto.define_own_property(
                cscope,
                it_sym.into(),
                it_fn,
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    let item_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let idx = args.get(0).uint32_value(sc).unwrap_or(u32::MAX);
            if let Some(v) = args.this().get_index(sc, idx)
                && !v.is_undefined()
            {
                rv.set(v);
            } else {
                rv.set_null();
            }
        });
    };
    let named_cb = |scope: &mut v8::PinScope<'_, '_>,
                    args: v8::FunctionCallbackArguments<'_>,
                    rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let k = args.get(0).to_rust_string_lossy(sc);
            let kv = v8_str(sc, &k);
            if let Some(v) = args.this().get(sc, kv.into())
                && v.is_object()
            {
                rv.set(v);
            } else {
                rv.set_null();
            }
        });
    };
    let len_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let n = priv_get(sc, args.this(), b"diting#xoLen")
                .and_then(|v| v.uint32_value(sc))
                .unwrap_or(0);
            rv.set_uint32(n);
        });
    };
    def_proto_getter(cscope, arr_proto, "length", len_cb, None);
    def_proto_method(cscope, arr_proto, "item", 1, item_cb, None);
    def_proto_method(cscope, arr_proto, "namedItem", 1, named_cb, None);
    if !is_mime {
        let refresh_cb = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
                rv.set_undefined();
            });
        };
        def_proto_method(cscope, arr_proto, "refresh", 0, refresh_cb, None);
        def_proto_getter(cscope, item_proto, "length", len_cb, None);
        def_proto_method(cscope, item_proto, "item", 1, item_cb, None);
        def_proto_method(cscope, item_proto, "namedItem", 1, named_cb, None);
    }

    let list = v8::Object::with_prototype_and_properties(cscope, arr_proto.into(), &[], &[]);
    let src_key = if is_mime { "mimeTypes" } else { "plugins" };
    let mut count = 0u32;
    if let Some(src_list) = prop_obj(cscope, top_nav, src_key) {
        let n = prop_u32(cscope, src_list, "length").unwrap_or(0).min(16);
        for i in 0..n {
            let Some(src_item) = src_list.get_index(cscope, i).and_then(as_obj) else {
                continue;
            };
            let child_item =
                v8::Object::with_prototype_and_properties(cscope, item_proto.into(), &[], &[]);
            if is_mime {
                for f in ["type", "description", "suffixes"] {
                    let s = copy_prim_str(cscope, src_item, f, "");
                    let kv = v8_str(cscope, f);
                    let sv = v8_str(cscope, &s);
                    let _ = child_item.define_own_property(
                        cscope,
                        kv.into(),
                        sv.into(),
                        PropertyAttribute::READ_ONLY,
                    );
                }
                let tname = copy_prim_str(cscope, src_item, "type", "");
                if !tname.is_empty() {
                    let tk = v8_str(cscope, &tname);
                    let _ = list.define_own_property(
                        cscope,
                        tk.into(),
                        child_item.into(),
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                }
            } else {
                for f in ["name", "filename", "description"] {
                    let s = copy_prim_str(cscope, src_item, f, "");
                    let kv = v8_str(cscope, f);
                    let sv = v8_str(cscope, &s);
                    let _ = child_item.define_own_property(
                        cscope,
                        kv.into(),
                        sv.into(),
                        PropertyAttribute::READ_ONLY,
                    );
                }
                let p_len = prop_u32(cscope, src_item, "length").unwrap_or(0);
                priv_set(
                    cscope,
                    child_item,
                    b"diting#xoLen",
                    v8::Integer::new_from_unsigned(cscope, p_len).into(),
                );
                let pname = copy_prim_str(cscope, src_item, "name", "");
                if !pname.is_empty() {
                    let pk = v8_str(cscope, &pname);
                    let _ = list.define_own_property(
                        cscope,
                        pk.into(),
                        child_item.into(),
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                }
            }
            let _ = list.set_index(cscope, count, child_item.into());
            count += 1;
        }
    }
    priv_set(
        cscope,
        list,
        b"diting#xoLen",
        v8::Integer::new_from_unsigned(cscope, count).into(),
    );
    list
}

fn build_child_connection<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    top_nav: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let proto = make_child_iface(cscope, child_proxy, "NetworkInformation");
    let g4 = v8_str(cscope, "4g");
    let rtt50 = v8::Integer::new(cscope, 50);
    let dl10 = v8::Number::new(cscope, 10.0);
    let fl = v8::Boolean::new(cscope, false);
    if let Some(src) = prop_obj(cscope, top_nav, "connection") {
        def_live_prim_getter(cscope, proto, src, "effectiveType", g4.into());
        def_live_prim_getter(cscope, proto, src, "rtt", rtt50.into());
        def_live_prim_getter(cscope, proto, src, "downlink", dl10.into());
        def_live_prim_getter(cscope, proto, src, "saveData", fl.into());
    } else {
        def_proto_const_getter(cscope, proto, "effectiveType", g4.into());
        def_proto_const_getter(cscope, proto, "rtt", rtt50.into());
        def_proto_const_getter(cscope, proto, "downlink", dl10.into());
        def_proto_const_getter(cscope, proto, "saveData", fl.into());
    }
    let null_v: Local<v8::Value> = v8::null(cscope).into();
    def_proto_const_getter(cscope, proto, "onchange", null_v);
    let noop = |scope: &mut v8::PinScope<'_, '_>,
                args: v8::FunctionCallbackArguments<'_>,
                rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    let dispatch_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_bool(true);
        });
    };
    def_proto_method(cscope, proto, "addEventListener", 2, noop, None);
    def_proto_method(cscope, proto, "removeEventListener", 2, noop, None);
    def_proto_method(cscope, proto, "dispatchEvent", 1, dispatch_cb, None);
    v8::Object::with_prototype_and_properties(cscope, proto.into(), &[], &[])
}

fn build_child_geolocation<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    top_nav: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let geo_proto = make_child_iface(cscope, child_proxy, "Geolocation");
    let pos_proto = make_child_iface(cscope, child_proxy, "GeolocationPosition");
    let coords_proto = make_child_iface(cscope, child_proxy, "GeolocationCoordinates");
    let src_geo = prop_obj(cscope, top_nav, "geolocation");

    let geo_data = v8::Array::new(cscope, 3);
    if let Some(sg) = src_geo {
        geo_data.set_index(cscope, 0, sg.into());
    }
    geo_data.set_index(cscope, 1, pos_proto.into());
    geo_data.set_index(cscope, 2, coords_proto.into());

    let geo_call = |scope: &mut v8::PinScope<'_, '_>,
                    args: v8::FunctionCallbackArguments<'_>,
                    rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
                return;
            };
            let Some(sg) = d.get_index(sc, 0).and_then(as_obj) else {
                return;
            };
            let Some(pp) = d.get_index(sc, 1).and_then(as_obj) else {
                return;
            };
            let Some(cp) = d.get_index(sc, 2).and_then(as_obj) else {
                return;
            };
            let is_watch = d.get_index(sc, 3).is_some_and(|v| v.boolean_value(sc));
            let mname = if is_watch {
                "watchPosition"
            } else {
                "getCurrentPosition"
            };
            let Some(orig_fn) = get_prop(sc, sg, mname).and_then(as_fn) else {
                return;
            };
            let user_ok = args.get(0);
            let wrap_data = v8::Array::new(sc, 3);
            wrap_data.set_index(sc, 0, user_ok);
            wrap_data.set_index(sc, 1, pp.into());
            wrap_data.set_index(sc, 2, cp.into());
            let wrap_ok_cb = |s2: &mut v8::PinScope<'_, '_>,
                              a2: v8::FunctionCallbackArguments<'_>,
                              r2: v8::ReturnValue<'_, v8::Value>| {
                diting_runtime::op_reg::guard_v8_fn(s2, a2, r2, |sc2, a2, _| {
                    let Ok(wd) = Local::<v8::Array>::try_from(a2.data()) else {
                        return;
                    };
                    let Some(cb) = wd.get_index(sc2, 0).and_then(as_fn) else {
                        return;
                    };
                    let Some(pp2) = wd.get_index(sc2, 1).and_then(as_obj) else {
                        return;
                    };
                    let Some(cp2) = wd.get_index(sc2, 2).and_then(as_obj) else {
                        return;
                    };
                    let child_coords =
                        v8::Object::with_prototype_and_properties(sc2, cp2.into(), &[], &[]);
                    let child_pos =
                        v8::Object::with_prototype_and_properties(sc2, pp2.into(), &[], &[]);
                    if let Some(raw_pos) = as_obj(a2.get(0)) {
                        if let Some(raw_c) = prop_obj(sc2, raw_pos, "coords") {
                            for k in [
                                "latitude",
                                "longitude",
                                "accuracy",
                                "altitude",
                                "altitudeAccuracy",
                                "heading",
                                "speed",
                            ] {
                                if let Some(v) = get_prop(sc2, raw_c, k)
                                    && (v.is_number() || v.is_null())
                                {
                                    set_prop(sc2, child_coords, k, v);
                                }
                            }
                        }
                        if let Some(ts) =
                            get_prop(sc2, raw_pos, "timestamp").filter(|v| v.is_number())
                        {
                            set_prop(sc2, child_pos, "timestamp", ts);
                        }
                    }
                    set_prop(sc2, child_pos, "coords", child_coords.into());
                    let undef = v8::undefined(sc2);
                    let _ = cb.call(sc2, undef.into(), &[child_pos.into()]);
                });
            };
            let ok_arg = v8::Function::builder(wrap_ok_cb)
                .data(wrap_data.into())
                .length(1)
                .build(sc)
                .map(Into::into)
                .unwrap_or(user_ok);
            let mut fwd = vec![ok_arg];
            for i in 1..args.length().min(3) {
                fwd.push(args.get(i));
            }
            rv_opt(&mut rv, orig_fn.call(sc, sg.into(), &fwd));
        });
    };

    let d_get = v8::Array::new(cscope, 4);
    for i in 0..3 {
        if let Some(v) = geo_data.get_index(cscope, i) {
            d_get.set_index(cscope, i, v);
        }
    }
    d_get.set_index(cscope, 3, v8::Boolean::new(cscope, false).into());
    def_proto_method(
        cscope,
        geo_proto,
        "getCurrentPosition",
        1,
        geo_call,
        Some(d_get.into()),
    );

    let d_watch = v8::Array::new(cscope, 4);
    for i in 0..3 {
        if let Some(v) = geo_data.get_index(cscope, i) {
            d_watch.set_index(cscope, i, v);
        }
    }
    d_watch.set_index(cscope, 3, v8::Boolean::new(cscope, true).into());
    def_proto_method(
        cscope,
        geo_proto,
        "watchPosition",
        1,
        geo_call,
        Some(d_watch.into()),
    );

    let clear_cb = |scope: &mut v8::PinScope<'_, '_>,
                    args: v8::FunctionCallbackArguments<'_>,
                    rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
            if let Some(sg) = as_obj(args.data())
                && let Some(cf) = get_prop(sc, sg, "clearWatch").and_then(as_fn)
            {
                let _ = cf.call(sc, sg.into(), &[args.get(0)]);
            }
        });
    };
    def_proto_method(
        cscope,
        geo_proto,
        "clearWatch",
        1,
        clear_cb,
        src_geo.map(Into::into),
    );
    v8::Object::with_prototype_and_properties(cscope, geo_proto.into(), &[], &[])
}

pub(super) fn install_child_navigator(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let nav_proto = make_child_iface(cscope, child_proxy, "Navigator");
    let nav = v8::Object::with_prototype_and_properties(cscope, nav_proto.into(), &[], &[]);

    if let Some(top_nav) = prop_obj(cscope, top_global, "navigator") {
        let empty = v8_str(cscope, "");
        let null_v: Local<v8::Value> = v8::null(cscope).into();
        let tr: Local<v8::Value> = v8::Boolean::new(cscope, true).into();
        let fl: Local<v8::Value> = v8::Boolean::new(cscope, false).into();
        let prim_specs: &[(&str, Local<'_, v8::Value>)] = &[
            ("userAgent", empty.into()),
            ("appName", v8_str(cscope, "Netscape").into()),
            ("appVersion", empty.into()),
            ("appCodeName", v8_str(cscope, "Mozilla").into()),
            ("platform", empty.into()),
            ("vendor", v8_str(cscope, "Google Inc.").into()),
            ("vendorSub", empty.into()),
            ("product", v8_str(cscope, "Gecko").into()),
            ("productSub", v8_str(cscope, "20030107").into()),
            ("language", v8_str(cscope, "zh-CN").into()),
            ("cookieEnabled", tr),
            ("onLine", tr),
            ("hardwareConcurrency", v8::Integer::new(cscope, 8).into()),
            ("deviceMemory", v8::Integer::new(cscope, 8).into()),
            ("pdfViewerEnabled", tr),
            ("maxTouchPoints", v8::Integer::new(cscope, 0).into()),
            ("webdriver", fl),
            ("doNotTrack", null_v),
        ];
        for (k, fb) in prim_specs {
            def_live_prim_getter(cscope, nav_proto, top_nav, k, *fb);
        }

        // Frozen, identity-stable child-realm `navigator.languages`
        let langs_cb = |scope: &mut v8::PinScope<'_, '_>,
                        args: v8::FunctionCallbackArguments<'_>,
                        rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let Some(tn) = as_obj(args.data()) else {
                    rv.set(v8::Array::new(sc, 0).into());
                    return;
                };
                let mut items: Vec<String> = Vec::new();
                if let Some(src_langs) = prop_obj(sc, tn, "languages") {
                    let n = prop_u32(sc, src_langs, "length").unwrap_or(0).min(16);
                    for i in 0..n {
                        if let Some(v) = src_langs.get_index(sc, i).filter(|v| v.is_string()) {
                            items.push(v.to_rust_string_lossy(sc));
                        }
                    }
                }
                let sig = items.join("\x1f");
                let this = args.this();
                if let Some(prev_sig) = priv_get(sc, this, PRIV_XO_LANGS_KEY)
                    && prev_sig.to_rust_string_lossy(sc) == sig
                    && let Some(cached) = priv_get(sc, this, PRIV_XO_LANGS_VAL)
                {
                    rv.set(cached);
                    return;
                }
                let arr = v8::Array::new(sc, items.len() as i32);
                for (i, s) in items.iter().enumerate() {
                    let sv = v8_str(sc, s);
                    let _ = arr.set_index(sc, i as u32, sv.into());
                }
                let _ = arr.set_integrity_level(sc, v8::IntegrityLevel::Frozen);
                let sig_v = v8_str(sc, &sig);
                priv_set(sc, this, PRIV_XO_LANGS_KEY, sig_v.into());
                priv_set(sc, this, PRIV_XO_LANGS_VAL, arr.into());
                rv.set(arr.into());
            });
        };
        def_proto_getter(
            cscope,
            nav_proto,
            "languages",
            langs_cb,
            Some(top_nav.into()),
        );

        // Child-realm `plugins` (PluginArray) and `mimeTypes` (MimeTypeArray)
        let plugins = build_child_plugin_array(cscope, child_proxy, top_nav, false);
        let mimes = build_child_plugin_array(cscope, child_proxy, top_nav, true);
        def_proto_const_getter(cscope, nav_proto, "plugins", plugins.into());
        def_proto_const_getter(cscope, nav_proto, "mimeTypes", mimes.into());

        // Child-realm `connection` (NetworkInformation) and `geolocation` (Geolocation)
        let conn = build_child_connection(cscope, child_proxy, top_nav);
        def_proto_const_getter(cscope, nav_proto, "connection", conn.into());
        let geo = build_child_geolocation(cscope, child_proxy, top_nav);
        def_proto_const_getter(cscope, nav_proto, "geolocation", geo.into());

        // Child-realm `getBattery()` -> child-realm Promise<BatteryManager>
        let bat_proto = make_child_iface(cscope, child_proxy, "BatteryManager");
        let bat_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let Some(bp) = as_obj(args.data()) else {
                    return;
                };
                let bm = v8::Object::with_prototype_and_properties(sc, bp.into(), &[], &[]);
                set_prop(sc, bm, "charging", v8::Boolean::new(sc, true).into());
                set_prop(sc, bm, "chargingTime", v8::Number::new(sc, 0.0).into());
                set_prop(
                    sc,
                    bm,
                    "dischargingTime",
                    v8::Number::new(sc, f64::INFINITY).into(),
                );
                set_prop(sc, bm, "level", v8::Number::new(sc, 1.0).into());
                let null_v: Local<v8::Value> = v8::null(sc).into();
                for k in [
                    "onchargingchange",
                    "onchargingtimechange",
                    "ondischargingtimechange",
                    "onlevelchange",
                ] {
                    set_prop(sc, bm, k, null_v);
                }
                if let Some(res) = v8::PromiseResolver::new(sc) {
                    res.resolve(sc, bm.into());
                    rv.set(res.get_promise(sc).into());
                }
            });
        };
        def_proto_method(
            cscope,
            nav_proto,
            "getBattery",
            0,
            bat_cb,
            Some(bat_proto.into()),
        );

        let java_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
                rv.set_bool(false);
            });
        };
        def_proto_method(cscope, nav_proto, "javaEnabled", 0, java_cb, None);

        let gamepads_cb = |scope: &mut v8::PinScope<'_, '_>,
                           args: v8::FunctionCallbackArguments<'_>,
                           rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, mut rv| {
                let arr = v8::Array::new(sc, 4);
                let nl = v8::null(sc);
                for i in 0..4 {
                    arr.set_index(sc, i, nl.into());
                }
                rv.set(arr.into());
            });
        };
        def_proto_method(cscope, nav_proto, "getGamepads", 0, gamepads_cb, None);

        // Mirror WebIDL sub-APIs via cached child-realm isolated proxies on
        // `Navigator.prototype` (keeping `Object.keys(navigator)` empty).
        let nav_src = prop_obj(cscope, win, "navigator").unwrap_or(top_nav);
        let sub_cache = v8::Object::new(cscope);
        priv_set(cscope, nav, PRIV_XO_NAV_SUB_CACHE, sub_cache.into());
        for k in [
            "modelContext",
            "permissions",
            "serviceWorker",
            "clipboard",
            "userActivation",
            "locks",
            "storage",
            "credentials",
            "mediaDevices",
            "userAgentData",
            "wakeLock",
            "scheduling",
            "mediaCapabilities",
            "webkitTemporaryStorage",
            "webkitPersistentStorage",
        ] {
            if let Some(sub) = prop_obj(cscope, nav_src, k)
                && let Some(sub_p) = build_xo_obj_proxy(cscope, sub, &[])
            {
                let sk = v8_str(cscope, k);
                let _ = sub_cache.set(cscope, sk.into(), sub_p.into());
                def_proto_const_getter(cscope, nav_proto, k, sub_p.into());
            }
        }
        for m in ["sendBeacon", "vibrate"] {
            if let Some(mf) = get_prop(cscope, nav_src, m).and_then(as_fn) {
                let pair = v8::Array::new(cscope, 2);
                pair.set_index(cscope, 0, mf.into());
                pair.set_index(cscope, 1, nav_src.into());
                let len = prop_i32(cscope, mf.into(), "length").unwrap_or(0);
                def_proto_method(
                    cscope,
                    nav_proto,
                    m,
                    len,
                    cb_xo_bound_method_forward,
                    Some(pair.into()),
                );
            }
        }
    }

    let nk = v8_str(cscope, "navigator");
    let _ = child_proxy.define_own_property(cscope, nk.into(), nav.into(), PropertyAttribute::NONE);
}
