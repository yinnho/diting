//! Chrome-shaped child-realm `Navigator` (`PluginArray`, `MimeTypeArray`,
//! `NetworkInformation`, `Geolocation`, `BatteryManager`, frozen `languages`,
//! and isolated WebIDL sub-API proxies) for cross-origin/sandboxed iframes.

use v8::{self, Local, PropertyAttribute};

use super::iframe_xo_globals::{
    def_live_prim_getter, def_proto_const_getter, def_proto_getter, def_proto_method,
    make_child_fn, make_child_iface,
};
use super::iframe_xo_isolation::{build_xo_obj_proxy, cb_xo_bound_method_forward};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get, priv_get_obj, priv_set, prop_i32, prop_obj, prop_u32,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};

const PRIV_XO_LANGS_KEY: &[u8] = b"diting#xoLangsKey";
const PRIV_XO_LANGS_VAL: &[u8] = b"diting#xoLangsVal";
const PRIV_XO_NAV_SUB_CACHE: &[u8] = b"diting#xoNavSubCache";
const PRIV_XO_PLUGIN_DATA: &[u8] = b"diting#xoPluginData";
const PRIV_XO_MIME_DATA: &[u8] = b"diting#xoMimeData";
const PRIV_XO_BAT_DATA: &[u8] = b"diting#xoBatData";
const PRIV_XO_BAT_ON: &[u8] = b"diting#xoBatOn";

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

fn build_child_plugins_and_mimes<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    top_nav: Local<'_, v8::Object>,
) -> (Local<'s, v8::Object>, Local<'s, v8::Object>) {
    let pa_proto = make_child_iface(cscope, child_proxy, "PluginArray");
    let p_proto = make_child_iface(cscope, child_proxy, "Plugin");
    let ma_proto = make_child_iface(cscope, child_proxy, "MimeTypeArray");
    let m_proto = make_child_iface(cscope, child_proxy, "MimeType");

    if let Some(arr_ctor) = prop_obj(cscope, child_proxy, "Array")
        && let Some(ap) = prop_obj(cscope, arr_ctor, "prototype")
    {
        let it_sym = v8::Symbol::get_iterator(cscope);
        if let Some(it_fn) = ap.get(cscope, it_sym.into()) {
            for proto in [pa_proto, p_proto, ma_proto] {
                let _ = proto.define_own_property(
                    cscope,
                    it_sym.into(),
                    it_fn,
                    PropertyAttribute::DONT_ENUM,
                );
            }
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
    let refresh_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    let slot_get_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let idx = args.data().int32_value(sc).unwrap_or(-1);
            let (pk, slot_i) = if idx < 10 {
                (PRIV_XO_PLUGIN_DATA, idx as u32)
            } else {
                (PRIV_XO_MIME_DATA, (idx - 10) as u32)
            };
            if let Some(arr) = priv_get_obj(sc, args.this(), pk)
                && let Ok(a) = Local::<v8::Array>::try_from(arr)
                && let Some(v) = a.get_index(sc, slot_i)
            {
                rv.set(v);
                return;
            }
            let msg = v8_str(sc, "Illegal invocation");
            let err = v8::Exception::type_error(sc, msg);
            sc.throw_exception(err);
        });
    };

    for proto in [pa_proto, ma_proto] {
        def_proto_getter(cscope, proto, "length", len_cb, None);
        def_proto_method(cscope, proto, "item", 1, item_cb, None);
        def_proto_method(cscope, proto, "namedItem", 1, named_cb, None);
    }
    def_proto_method(cscope, pa_proto, "refresh", 0, refresh_cb, None);
    for (fname, idx) in [("name", 0i32), ("filename", 1), ("description", 2)] {
        def_proto_getter(
            cscope,
            p_proto,
            fname,
            slot_get_cb,
            Some(v8::Integer::new(cscope, idx).into()),
        );
    }
    def_proto_getter(cscope, p_proto, "length", len_cb, None);
    def_proto_method(cscope, p_proto, "item", 1, item_cb, None);
    def_proto_method(cscope, p_proto, "namedItem", 1, named_cb, None);
    for (fname, idx) in [
        ("type", 10i32),
        ("description", 11),
        ("suffixes", 12),
        ("enabledPlugin", 13),
    ] {
        def_proto_getter(
            cscope,
            m_proto,
            fname,
            slot_get_cb,
            Some(v8::Integer::new(cscope, idx).into()),
        );
    }

    let mime_list = v8::Object::with_prototype_and_properties(cscope, ma_proto.into(), &[], &[]);
    let mut mime_by_type: Vec<(String, Local<v8::Object>, Local<v8::Array>, String)> = Vec::new();
    let mut mime_count = 0u32;
    if let Some(src_mimes) = prop_obj(cscope, top_nav, "mimeTypes") {
        let n = prop_u32(cscope, src_mimes, "length").unwrap_or(0).min(16);
        for i in 0..n {
            let Some(src_m) = src_mimes.get_index(cscope, i).and_then(as_obj) else {
                continue;
            };
            let mtype = copy_prim_str(cscope, src_m, "type", "");
            let mdesc = copy_prim_str(cscope, src_m, "description", "");
            let msuf = copy_prim_str(cscope, src_m, "suffixes", "");
            let ep_name = prop_obj(cscope, src_m, "enabledPlugin")
                .map(|ep| copy_prim_str(cscope, ep, "name", ""))
                .unwrap_or_default();
            let slots = v8::Array::new(cscope, 4);
            let s0 = v8_str(cscope, &mtype);
            let s1 = v8_str(cscope, &mdesc);
            let s2 = v8_str(cscope, &msuf);
            let s3 = v8::null(cscope);
            slots.set_index(cscope, 0, s0.into());
            slots.set_index(cscope, 1, s1.into());
            slots.set_index(cscope, 2, s2.into());
            slots.set_index(cscope, 3, s3.into());
            let child_m =
                v8::Object::with_prototype_and_properties(cscope, m_proto.into(), &[], &[]);
            priv_set(cscope, child_m, PRIV_XO_MIME_DATA, slots.into());
            if !mtype.is_empty() {
                let tk = v8_str(cscope, &mtype);
                let _ = mime_list.define_own_property(
                    cscope,
                    tk.into(),
                    child_m.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
            let _ = mime_list.set_index(cscope, mime_count, child_m.into());
            mime_count += 1;
            mime_by_type.push((mtype, child_m, slots, ep_name));
        }
    }
    priv_set(
        cscope,
        mime_list,
        b"diting#xoLen",
        v8::Integer::new_from_unsigned(cscope, mime_count).into(),
    );

    let plug_list = v8::Object::with_prototype_and_properties(cscope, pa_proto.into(), &[], &[]);
    let mut plugs_by_name: Vec<(String, Local<v8::Object>)> = Vec::new();
    let mut plug_count = 0u32;
    if let Some(src_plugs) = prop_obj(cscope, top_nav, "plugins") {
        let n = prop_u32(cscope, src_plugs, "length").unwrap_or(0).min(16);
        for i in 0..n {
            let Some(src_p) = src_plugs.get_index(cscope, i).and_then(as_obj) else {
                continue;
            };
            let pname = copy_prim_str(cscope, src_p, "name", "");
            let pfile = copy_prim_str(cscope, src_p, "filename", "");
            let pdesc = copy_prim_str(cscope, src_p, "description", "");
            let slots = v8::Array::new(cscope, 3);
            let s0 = v8_str(cscope, &pname);
            let s1 = v8_str(cscope, &pfile);
            let s2 = v8_str(cscope, &pdesc);
            slots.set_index(cscope, 0, s0.into());
            slots.set_index(cscope, 1, s1.into());
            slots.set_index(cscope, 2, s2.into());
            let child_p =
                v8::Object::with_prototype_and_properties(cscope, p_proto.into(), &[], &[]);
            priv_set(cscope, child_p, PRIV_XO_PLUGIN_DATA, slots.into());

            let p_len = prop_u32(cscope, src_p, "length").unwrap_or(0).min(16);
            let mut item_count = 0u32;
            for j in 0..p_len {
                let Some(src_pm) = src_p.get_index(cscope, j).and_then(as_obj) else {
                    continue;
                };
                let t = copy_prim_str(cscope, src_pm, "type", "");
                if let Some((_, cm, _, _)) = mime_by_type.iter().find(|(mt, _, _, _)| *mt == t) {
                    let _ = child_p.set_index(cscope, item_count, (*cm).into());
                    if !t.is_empty() {
                        let tk = v8_str(cscope, &t);
                        let _ = child_p.define_own_property(
                            cscope,
                            tk.into(),
                            (*cm).into(),
                            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                        );
                    }
                    item_count += 1;
                }
            }
            priv_set(
                cscope,
                child_p,
                b"diting#xoLen",
                v8::Integer::new_from_unsigned(cscope, item_count).into(),
            );
            if !pname.is_empty() {
                let pk = v8_str(cscope, &pname);
                let _ = plug_list.define_own_property(
                    cscope,
                    pk.into(),
                    child_p.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
            let _ = plug_list.set_index(cscope, plug_count, child_p.into());
            plug_count += 1;
            plugs_by_name.push((pname, child_p));
        }
    }
    priv_set(
        cscope,
        plug_list,
        b"diting#xoLen",
        v8::Integer::new_from_unsigned(cscope, plug_count).into(),
    );

    // Wire `MimeType.enabledPlugin` back to the matching child `Plugin`.
    let first_plug = plugs_by_name.first().map(|(_, p)| *p);
    for (_, _, mslots, ep_name) in &mime_by_type {
        let matched = plugs_by_name
            .iter()
            .find(|(pn, _)| !ep_name.is_empty() && pn == ep_name)
            .map(|(_, p)| *p)
            .or(first_plug);
        if let Some(p) = matched {
            let _ = mslots.set_index(cscope, 3, p.into());
        }
    }

    (plug_list, mime_list)
}

fn build_child_connection<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    top_nav: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let proto = make_child_iface(cscope, child_proxy, "NetworkInformation");
    let _ = proto.set_prototype(cscope, et_proto.into());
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
    et_proto: Local<'_, v8::Object>,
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
            ("cpuPerformance", v8::Integer::new(cscope, 2).into()),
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
        let (plugins, mimes) = build_child_plugins_and_mimes(cscope, child_proxy, top_nav);
        def_proto_const_getter(cscope, nav_proto, "plugins", plugins.into());
        def_proto_const_getter(cscope, nav_proto, "mimeTypes", mimes.into());

        // Child-realm `connection` (NetworkInformation) and `geolocation` (Geolocation)
        let conn = build_child_connection(cscope, child_proxy, top_nav, et_proto);
        def_proto_const_getter(cscope, nav_proto, "connection", conn.into());
        let geo = build_child_geolocation(cscope, child_proxy, top_nav);
        def_proto_const_getter(cscope, nav_proto, "geolocation", geo.into());

        // Child-realm `getBattery()` -> child-realm Promise<BatteryManager>
        // inheriting from child `EventTarget.prototype`, with prototype getters
        // aligned with the persona's `_fp("batteryCharging")` / `_fp("batteryLevel")`.
        let bat_proto = make_child_iface(cscope, child_proxy, "BatteryManager");
        let _ = bat_proto.set_prototype(cscope, et_proto.into());
        let bat_slot_get = |scope: &mut v8::PinScope<'_, '_>,
                            args: v8::FunctionCallbackArguments<'_>,
                            rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let idx = args.data().uint32_value(sc).unwrap_or(0);
                if let Some(arr) = priv_get_obj(sc, args.this(), PRIV_XO_BAT_DATA)
                    && let Ok(a) = Local::<v8::Array>::try_from(arr)
                    && let Some(v) = a.get_index(sc, idx)
                {
                    rv.set(v);
                    return;
                }
                let msg = v8_str(sc, "Illegal invocation");
                let err = v8::Exception::type_error(sc, msg);
                sc.throw_exception(err);
            });
        };
        for (fname, idx) in [
            ("charging", 0u32),
            ("chargingTime", 1),
            ("dischargingTime", 2),
            ("level", 3),
        ] {
            def_proto_getter(
                cscope,
                bat_proto,
                fname,
                bat_slot_get,
                Some(v8::Integer::new_from_unsigned(cscope, idx).into()),
            );
        }
        let bat_on_get = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                if let Some(m) = priv_get_obj(sc, args.this(), PRIV_XO_BAT_ON)
                    && let Some(v) = m.get(sc, args.data())
                    && !v.is_undefined()
                {
                    rv.set(v);
                    return;
                }
                rv.set_null();
            });
        };
        let bat_on_set = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
                let key = args.data();
                let this = Local::new(sc, args.this());
                let raw = args.get(0);
                let val: Local<v8::Value> = if raw.is_function() {
                    Local::new(sc, raw)
                } else {
                    v8::null(sc).into()
                };
                let m = match priv_get_obj(sc, this, PRIV_XO_BAT_ON) {
                    Some(o) => o,
                    None => {
                        let o = v8::Object::new(sc);
                        priv_set(sc, this, PRIV_XO_BAT_ON, o.into());
                        o
                    }
                };
                let _ = m.set(sc, key, val);
                let prop = key.to_rust_string_lossy(sc);
                if let Some(ev_name) = prop.strip_prefix("on") {
                    crate::native::event_target::sync_on_handler_listener(sc, this, ev_name, val);
                }
            });
        };
        for prop in [
            "onchargingchange",
            "onchargingtimechange",
            "ondischargingtimechange",
            "onlevelchange",
        ] {
            let kv = v8_str(cscope, prop);
            let gn = format!("get {prop}");
            let sn = format!("set {prop}");
            if let (Some(gf), Some(sf)) = (
                make_child_fn(cscope, bat_on_get, &gn, 0, Some(kv.into())),
                make_child_fn(cscope, bat_on_set, &sn, 1, Some(kv.into())),
            ) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = bat_proto.define_property(cscope, kv.into(), &desc);
            }
        }

        let bat_cfg = v8::Array::new(cscope, 2);
        bat_cfg.set_index(cscope, 0, bat_proto.into());
        bat_cfg.set_index(cscope, 1, top_global.into());
        let bat_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
                    return;
                };
                let Some(bp) = cfg.get_index(sc, 0).and_then(as_obj) else {
                    return;
                };
                let tg_opt = cfg.get_index(sc, 1).and_then(as_obj);
                let (is_ch, lv, fp_r) = if let Some(tg) = tg_opt {
                    let k_ch = v8_str(sc, "batteryCharging");
                    let ch = call_global(sc, tg, "_fp", &[k_ch.into()])
                        .map(|v| v.boolean_value(sc))
                        .unwrap_or(true);
                    let k_lv = v8_str(sc, "batteryLevel");
                    let level = call_global(sc, tg, "_fp", &[k_lv.into()])
                        .and_then(|v| v.number_value(sc))
                        .filter(|n| n.is_finite())
                        .unwrap_or(1.0);
                    let r = call_global(sc, tg, "_fpRand", &[v8::Integer::new(sc, 250).into()])
                        .and_then(|v| v.number_value(sc))
                        .filter(|n| n.is_finite())
                        .unwrap_or(0.5);
                    (ch, level, r)
                } else {
                    (true, 1.0, 0.5)
                };
                let ch_time = if is_ch {
                    if lv >= 1.0 {
                        0.0
                    } else {
                        ((1.0 - lv) * 5400.0).round().max(60.0)
                    }
                } else {
                    f64::INFINITY
                };
                let dis_time = if is_ch {
                    f64::INFINITY
                } else {
                    (3600.0 + fp_r * 7200.0).floor()
                };
                let slots = v8::Array::new(sc, 4);
                slots.set_index(sc, 0, v8::Boolean::new(sc, is_ch).into());
                slots.set_index(sc, 1, v8::Number::new(sc, ch_time).into());
                slots.set_index(sc, 2, v8::Number::new(sc, dis_time).into());
                slots.set_index(sc, 3, v8::Number::new(sc, lv).into());
                let bm = v8::Object::with_prototype_and_properties(sc, bp.into(), &[], &[]);
                priv_set(sc, bm, PRIV_XO_BAT_DATA, slots.into());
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
            Some(bat_cfg.into()),
        );

        let false_cb = |scope: &mut v8::PinScope<'_, '_>,
                        args: v8::FunctionCallbackArguments<'_>,
                        rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
                rv.set_bool(false);
            });
        };
        def_proto_method(cscope, nav_proto, "javaEnabled", 0, false_cb, None);
        def_proto_method(cscope, nav_proto, "canShare", 0, false_cb, None);

        let gamepads_cb = |scope: &mut v8::PinScope<'_, '_>,
                           args: v8::FunctionCallbackArguments<'_>,
                           rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, mut rv| {
                rv.set(v8::Array::new(sc, 0).into());
            });
        };
        def_proto_method(cscope, nav_proto, "getGamepads", 0, gamepads_cb, None);

        // Child-realm Navigator.prototype methods matching top window's surface
        // without ever leaking top-realm Promise or DOMException objects.
        let nav_stub_cb = |scope: &mut v8::PinScope<'_, '_>,
                           args: v8::FunctionCallbackArguments<'_>,
                           rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                match args.data().int32_value(sc).unwrap_or(0) {
                    // share / requestMIDIAccess -> reject NotAllowedError
                    0 => {
                        let err = crate::webidl::core::convert::new_dom_exception(
                            sc,
                            "Permission denied.",
                            "NotAllowedError",
                        );
                        if let Some(res) = v8::PromiseResolver::new(sc) {
                            let _ = res.reject(sc, err);
                            rv.set(res.get_promise(sc).into());
                        }
                    }
                    // clearAppBadge / setAppBadge -> resolve undefined
                    1 => {
                        if let Some(res) = v8::PromiseResolver::new(sc) {
                            let u = v8::undefined(sc);
                            let _ = res.resolve(sc, u.into());
                            rv.set(res.get_promise(sc).into());
                        }
                    }
                    // getInstalledRelatedApps -> resolve []
                    2 => {
                        if let Some(res) = v8::PromiseResolver::new(sc) {
                            let a = v8::Array::new(sc, 0);
                            let _ = res.resolve(sc, a.into());
                            rv.set(res.get_promise(sc).into());
                        }
                    }
                    // requestMediaKeySystemAccess -> reject NotSupportedError
                    3 => {
                        let err = if args.length() < 2 {
                            let msg = v8_str(
                                sc,
                                "Failed to execute 'requestMediaKeySystemAccess' on 'Navigator': 2 arguments required.",
                            );
                            v8::Exception::type_error(sc, msg)
                        } else {
                            crate::webidl::core::convert::new_dom_exception(
                                sc,
                                "Unsupported key system",
                                "NotSupportedError",
                            )
                        };
                        if let Some(res) = v8::PromiseResolver::new(sc) {
                            let _ = res.reject(sc, err);
                            rv.set(res.get_promise(sc).into());
                        }
                    }
                    // getUserMedia / webkitGetUserMedia
                    4 | 5 => {
                        let kind = args.data().int32_value(sc).unwrap_or(4);
                        if args.length() < 3 {
                            let m = if kind == 4 {
                                "getUserMedia"
                            } else {
                                "webkitGetUserMedia"
                            };
                            let msg = v8_str(
                                sc,
                                &format!(
                                    "Failed to execute '{m}' on 'Navigator': 3 arguments required."
                                ),
                            );
                            let err = v8::Exception::type_error(sc, msg);
                            sc.throw_exception(err);
                            return;
                        }
                        if let Some(err_cb) = as_fn(args.get(2)) {
                            let err = crate::webidl::core::convert::new_dom_exception(
                                sc,
                                "Permission denied.",
                                "NotAllowedError",
                            );
                            let u = v8::undefined(sc);
                            let _ = err_cb.call(sc, u.into(), &[err]);
                        }
                    }
                    // registerProtocolHandler / unregisterProtocolHandler
                    6 | 7 if args.length() < 2 => {
                        let m = if args.data().int32_value(sc).unwrap_or(6) == 6 {
                            "registerProtocolHandler"
                        } else {
                            "unregisterProtocolHandler"
                        };
                        let msg = v8_str(
                            sc,
                            &format!(
                                "Failed to execute '{m}' on 'Navigator': 2 arguments required."
                            ),
                        );
                        let err = v8::Exception::type_error(sc, msg);
                        sc.throw_exception(err);
                    }
                    _ => {}
                }
            });
        };
        for (m, arity, tag) in [
            ("share", 0, 0i32),
            ("clearAppBadge", 0, 1),
            ("setAppBadge", 0, 1),
            ("getUserMedia", 0, 4),
            ("webkitGetUserMedia", 2, 5),
            ("requestMIDIAccess", 0, 0),
            ("requestMediaKeySystemAccess", 0, 3),
            ("getInstalledRelatedApps", 0, 2),
            ("registerProtocolHandler", 0, 6),
            ("unregisterProtocolHandler", 0, 7),
        ] {
            def_proto_method(
                cscope,
                nav_proto,
                m,
                arity,
                nav_stub_cb,
                Some(v8::Integer::new(cscope, tag).into()),
            );
        }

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
            "bluetooth",
            "gpu",
            "hid",
            "keyboard",
            "managed",
            "mediaSession",
            "presentation",
            "serial",
            "usb",
            "xr",
            "virtualKeyboard",
            "windowControlsOverlay",
            "login",
            "ink",
            "devicePosture",
            "storageBuckets",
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
