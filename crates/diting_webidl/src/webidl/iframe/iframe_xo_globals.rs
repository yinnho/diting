//! Chrome-shaped child-realm globals for cross-origin and opaque-sandboxed
//! `<iframe>` contexts (`Navigator`, `Screen`, `Performance`, `Crypto`,
//! `chrome`, `console`, `history`, `location`, `indexedDB`).
//!
//! Every constructor, prototype, accessor, method, and returned value created
//! here lives strictly inside `cscope` so `*.constructor.constructor` can never
//! escape to the parent realm, while matching real Chromium's prototype-chain
//! WebIDL shape (`Object.keys(navigator).length === 0`, prototype getters on
//! `Navigator.prototype`/`Screen.prototype`/`Performance.prototype`,
//! `[Symbol.toStringTag]`, `plugins`, `mimeTypes`, `connection`, `geolocation`,
//! `getBattery`, `screen.orientation`, `performance.memory`, and `window.chrome`).

use v8::{self, Local, PropertyAttribute};

use super::iframe_xo_isolation::{
    build_xo_child_num_mirror, build_xo_obj_proxy, cb_xo_bound_method_forward,
};
use crate::webidl::core::bootstrap::mark_native_direct;
use crate::webidl::core::v8_util::{as_fn, as_obj, priv_get_obj, priv_set, prop_i32, prop_obj};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

const PRIV_XO_PERF_STATE: &[u8] = b"diting#xoPerfState";

fn cb_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_, v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, _| {
        let msg = v8_str(sc, "Illegal constructor");
        let err = v8::Exception::type_error(sc, msg);
        sc.throw_exception(err);
    });
}

pub(super) fn make_child_iface<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    child_proxy: Local<'_, v8::Object>,
    name: &str,
) -> Local<'s, v8::Object> {
    let tpl = v8::FunctionTemplate::builder(cb_illegal_ctor)
        .length(0)
        .build(cscope);
    let nstr = v8_str(cscope, name);
    tpl.set_class_name(nstr);
    tpl.read_only_prototype();
    if let Some(ctor) = tpl.get_function(cscope) {
        ctor.set_name(nstr);
        mark_native_direct(cscope, ctor.into(), None);
        let _ = child_proxy.define_own_property(
            cscope,
            nstr.into(),
            ctor.into(),
            PropertyAttribute::DONT_ENUM,
        );
        if let Some(proto) = prop_obj(cscope, ctor.into(), "prototype") {
            let tag_sym = v8::Symbol::get_to_string_tag(cscope);
            let mut td = v8::PropertyDescriptor::new_from_value_writable(nstr.into(), false);
            td.set_enumerable(false);
            td.set_configurable(true);
            let _ = proto.define_property(cscope, tag_sym.into(), &td);
            return proto;
        }
    }
    let proto = v8::Object::new(cscope);
    let tag_sym = v8::Symbol::get_to_string_tag(cscope);
    let mut td = v8::PropertyDescriptor::new_from_value_writable(nstr.into(), false);
    td.set_enumerable(false);
    td.set_configurable(true);
    let _ = proto.define_property(cscope, tag_sym.into(), &td);
    proto
}

pub(super) fn make_child_fn<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    cb: impl v8::MapFnTo<v8::FunctionCallback>,
    name: &str,
    len: i32,
    data: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let mut b = v8::FunctionTemplate::builder(cb)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tpl = b.build(cscope);
    tpl.remove_prototype();
    let nstr = v8_str(cscope, name);
    tpl.set_class_name(nstr);
    let f = tpl.get_function(cscope)?;
    f.set_name(nstr);
    mark_native_direct(cscope, f.into(), None);
    Some(f)
}

pub(super) fn def_proto_getter(
    cscope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    cb: impl v8::MapFnTo<v8::FunctionCallback>,
    data: Option<Local<'_, v8::Value>>,
) {
    let gname = format!("get {name}");
    if let Some(gf) = make_child_fn(cscope, cb, &gname, 0, data) {
        let undef: Local<v8::Value> = v8::undefined(cscope).into();
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(cscope, name);
        let _ = proto.define_property(cscope, k.into(), &desc);
    }
}

pub(super) fn def_proto_method(
    cscope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: impl v8::MapFnTo<v8::FunctionCallback>,
    data: Option<Local<'_, v8::Value>>,
) {
    if let Some(f) = make_child_fn(cscope, cb, name, len, data) {
        let k = v8_str(cscope, name);
        let _ = proto.define_own_property(cscope, k.into(), f.into(), PropertyAttribute::NONE);
    }
}

pub(super) fn def_proto_const_getter(
    cscope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let cb = |scope: &mut v8::PinScope<'_, '_>,
              args: v8::FunctionCallbackArguments<'_>,
              rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, args, mut rv| {
            rv.set(args.data());
        });
    };
    def_proto_getter(cscope, proto, name, cb, Some(val));
}

pub(super) fn def_live_prim_getter(
    cscope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
    key: &str,
    fallback: Local<'_, v8::Value>,
) {
    let data = v8::Array::new(cscope, 3);
    let kv = v8_str(cscope, key);
    data.set_index(cscope, 0, src.into());
    data.set_index(cscope, 1, kv.into());
    data.set_index(cscope, 2, fallback);
    let cb = |scope: &mut v8::PinScope<'_, '_>,
              args: v8::FunctionCallbackArguments<'_>,
              rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
                return;
            };
            let (Some(src_o), Some(kv)) = (d.get_index(sc, 0).and_then(as_obj), d.get_index(sc, 1))
            else {
                return;
            };
            if let Some(v) = src_o.get(sc, kv)
                && (v.is_string() || v.is_number() || v.is_boolean() || v.is_null())
            {
                rv.set(v);
                return;
            }
            if let Some(fb) = d.get_index(sc, 2) {
                rv.set(fb);
            }
        });
    };
    def_proto_getter(cscope, proto, key, cb, Some(data.into()));
}

fn install_child_screen(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
) {
    let scr_proto = make_child_iface(cscope, child_proxy, "Screen");
    let so_proto = make_child_iface(cscope, child_proxy, "ScreenOrientation");
    let _ = so_proto.set_prototype(cscope, et_proto.into());
    let scr = v8::Object::with_prototype_and_properties(cscope, scr_proto.into(), &[], &[]);
    let orient = v8::Object::with_prototype_and_properties(cscope, so_proto.into(), &[], &[]);

    if let Some(top_scr) = prop_obj(cscope, top_global, "screen") {
        let zero: Local<v8::Value> = v8::Integer::new(cscope, 0).into();
        let d24: Local<v8::Value> = v8::Integer::new(cscope, 24).into();
        let fl: Local<v8::Value> = v8::Boolean::new(cscope, false).into();
        for (k, fb) in [
            ("width", zero),
            ("height", zero),
            ("availWidth", zero),
            ("availHeight", zero),
            ("availLeft", zero),
            ("availTop", zero),
            ("colorDepth", d24),
            ("pixelDepth", d24),
            ("isExtended", fl),
        ] {
            def_live_prim_getter(cscope, scr_proto, top_scr, k, fb);
        }

        if let Some(top_ori) = prop_obj(cscope, top_scr, "orientation") {
            let pp_s = v8_str(cscope, "portrait-primary");
            def_live_prim_getter(cscope, so_proto, top_ori, "type", pp_s.into());
            def_live_prim_getter(cscope, so_proto, top_ori, "angle", zero);
        } else {
            let w = get_prop(cscope, top_scr, "width")
                .and_then(|v| v.number_value(cscope))
                .unwrap_or(390.0);
            let h = get_prop(cscope, top_scr, "height")
                .and_then(|v| v.number_value(cscope))
                .unwrap_or(844.0);
            let ot = if h > w {
                "portrait-primary"
            } else {
                "landscape-primary"
            };
            let ot_v = v8_str(cscope, ot);
            def_proto_const_getter(cscope, so_proto, "type", ot_v.into());
            def_proto_const_getter(cscope, so_proto, "angle", zero);
        }
    }
    let null_v: Local<v8::Value> = v8::null(cscope).into();
    def_proto_const_getter(cscope, so_proto, "onchange", null_v);
    let unlock_cb = |scope: &mut v8::PinScope<'_, '_>,
                     args: v8::FunctionCallbackArguments<'_>,
                     rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    let lock_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, mut rv| {
            if let Some(res) = v8::PromiseResolver::new(sc) {
                let undef = v8::undefined(sc);
                res.resolve(sc, undef.into());
                rv.set(res.get_promise(sc).into());
            }
        });
    };
    def_proto_method(cscope, so_proto, "lock", 1, lock_cb, None);
    def_proto_method(cscope, so_proto, "unlock", 0, unlock_cb, None);
    def_proto_const_getter(cscope, scr_proto, "orientation", orient.into());
    def_proto_const_getter(cscope, scr_proto, "onchange", null_v);

    let sk = v8_str(cscope, "screen");
    let _ = child_proxy.define_own_property(cscope, sk.into(), scr.into(), PropertyAttribute::NONE);
}

fn install_child_console(cscope: &mut v8::PinScope<'_, '_>, child_proxy: Local<'_, v8::Object>) {
    let con = v8::Object::new(cscope);
    let tag_sym = v8::Symbol::get_to_string_tag(cscope);
    let mut td =
        v8::PropertyDescriptor::new_from_value_writable(v8_str(cscope, "console").into(), false);
    td.set_enumerable(false);
    td.set_configurable(true);
    let _ = con.define_property(cscope, tag_sym.into(), &td);

    let noop_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    for m in [
        "log",
        "warn",
        "error",
        "debug",
        "info",
        "trace",
        "dir",
        "dirxml",
        "clear",
        "assert",
        "count",
        "countReset",
        "group",
        "groupCollapsed",
        "groupEnd",
        "table",
        "time",
        "timeEnd",
        "timeLog",
        "timeStamp",
    ] {
        if let Some(f) = make_child_fn(cscope, noop_cb, m, 0, None) {
            let mk = v8_str(cscope, m);
            let _ = con.set(cscope, mk.into(), f.into());
        }
    }
    let ck = v8_str(cscope, "console");
    let _ = child_proxy.define_own_property(cscope, ck.into(), con.into(), PropertyAttribute::NONE);
}

fn install_child_performance(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
) -> f64 {
    let perf_proto = make_child_iface(cscope, child_proxy, "Performance");
    let _ = perf_proto.set_prototype(cscope, et_proto.into());
    let perf = v8::Object::with_prototype_and_properties(cscope, perf_proto.into(), &[], &[]);

    let raw_perf =
        crate::webidl::iframe::iframe_runner::iframe_backing_perf(cscope, win).or_else(|| {
            let p = if let Some(top_ctx) = top_global.get_creation_context(cscope) {
                let top_scope = &mut v8::ContextScope::new(cscope, top_ctx);
                crate::webidl::perf::perf_api::create_iframe_performance(top_scope, top_global)
            } else {
                crate::webidl::perf::perf_api::create_iframe_performance(cscope, top_global)
            }?;
            priv_set(
                cscope,
                win,
                crate::webidl::iframe::iframe_runner::PRIV_IFRAME_BACKING_PERF,
                p.into(),
            );
            Some(p)
        });
    let perf_to = raw_perf
        .and_then(|rp| {
            get_prop(cscope, rp, "timeOrigin")
                .and_then(|v| v.number_value(cscope))
                .filter(|n| n.is_finite() && *n > 0.0)
        })
        .unwrap_or_else(crate::webidl::perf::perf_api::clock_ms_now);
    let perf_state = v8::Array::new(cscope, 2);
    perf_state.set_index(cscope, 0, v8::Number::new(cscope, perf_to).into());
    perf_state.set_index(cscope, 1, v8::Number::new(cscope, 0.0).into());
    priv_set(cscope, perf, PRIV_XO_PERF_STATE, perf_state.into());

    let now_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
                rv.set(v8::Number::new(sc, 0.0).into());
                return;
            };
            let to = st
                .get_index(sc, 0)
                .and_then(|v| v.number_value(sc))
                .unwrap_or(0.0);
            let last = st
                .get_index(sc, 1)
                .and_then(|v| v.number_value(sc))
                .unwrap_or(0.0);
            let mut ms = crate::webidl::perf::perf_api::coarsen_elapsed_ms(
                crate::webidl::perf::perf_api::raw_epoch_ms_now() - to,
                false,
            );
            if ms < last {
                ms = last;
            }
            let mv = v8::Number::new(sc, ms);
            let _ = st.set_index(sc, 1, mv.into());
            rv.set(mv.into());
        });
    };
    def_proto_method(
        cscope,
        perf_proto,
        "now",
        0,
        now_cb,
        Some(perf_state.into()),
    );
    def_proto_const_getter(
        cscope,
        perf_proto,
        "timeOrigin",
        v8::Number::new(cscope, perf_to).into(),
    );

    // Child-realm `performance.memory` (`MemoryInfo`) mirrored from top realm
    let mem_proto = v8::Object::new(cscope);
    let tag_sym = v8::Symbol::get_to_string_tag(cscope);
    let mut td =
        v8::PropertyDescriptor::new_from_value_writable(v8_str(cscope, "MemoryInfo").into(), false);
    td.set_enumerable(false);
    td.set_configurable(true);
    let _ = mem_proto.define_property(cscope, tag_sym.into(), &td);
    let top_mem =
        prop_obj(cscope, top_global, "performance").and_then(|tp| prop_obj(cscope, tp, "memory"));
    let def_lim = v8::Number::new(cscope, 2_172_649_472.0);
    let def_tot = v8::Number::new(cscope, 24_500_000.0);
    let def_used = v8::Number::new(cscope, 16_200_000.0);
    if let Some(tm) = top_mem {
        def_live_prim_getter(cscope, mem_proto, tm, "jsHeapSizeLimit", def_lim.into());
        def_live_prim_getter(cscope, mem_proto, tm, "totalJSHeapSize", def_tot.into());
        def_live_prim_getter(cscope, mem_proto, tm, "usedJSHeapSize", def_used.into());
    } else {
        def_proto_const_getter(cscope, mem_proto, "jsHeapSizeLimit", def_lim.into());
        def_proto_const_getter(cscope, mem_proto, "totalJSHeapSize", def_tot.into());
        def_proto_const_getter(cscope, mem_proto, "usedJSHeapSize", def_used.into());
    }
    let mem = v8::Object::with_prototype_and_properties(cscope, mem_proto.into(), &[], &[]);
    def_proto_const_getter(cscope, perf_proto, "memory", mem.into());

    if let Some(raw_perf) = raw_perf {
        priv_set(cscope, perf, b"diting#rawPerf", raw_perf.into());
        if let Some(raw_timing) = prop_obj(cscope, raw_perf, "timing") {
            let child_timing = build_xo_child_num_mirror(
                cscope,
                raw_timing,
                &crate::webidl::perf::perf_entries::RESERVED_TIMING_ATTRS,
            );
            super::iframe_xo_parity::set_to_string_tag(cscope, child_timing, "PerformanceTiming");
            def_proto_const_getter(cscope, perf_proto, "timing", child_timing.into());
        }
        if let Some(raw_nav) = prop_obj(cscope, raw_perf, "navigation") {
            let child_nav = build_xo_child_num_mirror(cscope, raw_nav, &["type", "redirectCount"]);
            super::iframe_xo_parity::set_to_string_tag(cscope, child_nav, "PerformanceNavigation");
            for (cname, cval) in [
                ("TYPE_NAVIGATE", 0i32),
                ("TYPE_RELOAD", 1),
                ("TYPE_BACK_FORWARD", 2),
                ("TYPE_RESERVED", 255),
            ] {
                let ck = v8_str(cscope, cname);
                let cv = v8::Integer::new(cscope, cval);
                let _ = child_nav.define_own_property(
                    cscope,
                    ck.into(),
                    cv.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
            }
            def_proto_const_getter(cscope, perf_proto, "navigation", child_nav.into());
        }
        for m in [
            "getEntries",
            "getEntriesByType",
            "getEntriesByName",
            "mark",
            "measure",
            "clearMarks",
            "clearMeasures",
            "clearResourceTimings",
            "setResourceTimingBufferSize",
            "toJSON",
        ] {
            if let Some(mf) = get_prop(cscope, raw_perf, m).and_then(as_fn) {
                let pair = v8::Array::new(cscope, 2);
                pair.set_index(cscope, 0, mf.into());
                pair.set_index(cscope, 1, raw_perf.into());
                let len = prop_i32(cscope, mf.into(), "length").unwrap_or(0);
                def_proto_method(
                    cscope,
                    perf_proto,
                    m,
                    len,
                    cb_xo_bound_method_forward,
                    Some(pair.into()),
                );
            }
        }
    }
    let null_v: Local<v8::Value> = v8::null(cscope).into();
    def_proto_const_getter(cscope, perf_proto, "onresourcetimingbufferfull", null_v);

    let pk = v8_str(cscope, "performance");
    let _ =
        child_proxy.define_own_property(cscope, pk.into(), perf.into(), PropertyAttribute::NONE);
    perf_to
}

fn install_child_chrome(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    perf_to: f64,
) {
    let chrome = v8::Object::new(cscope);
    let anchor_ms = if perf_to.is_finite() && perf_to > 0.0 {
        perf_to
    } else {
        crate::webidl::perf::perf_api::raw_epoch_ms_now()
    };

    let lt_data = v8::Array::new(cscope, 2);
    lt_data.set_index(cscope, 0, win.into());
    lt_data.set_index(cscope, 1, v8::Number::new(cscope, anchor_ms).into());
    let lt_cb = |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
                return;
            };
            let base_ms = d
                .get_index(sc, 1)
                .and_then(|v| v.number_value(sc))
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or_else(crate::webidl::perf::perf_api::raw_epoch_ms_now);
            let request = base_ms / 1000.0;
            let start_load = request + 0.04;
            let commit = request + 0.22;
            let finish_doc = commit + 0.12;
            let finish = finish_doc + 0.05;
            let first_paint = commit + 0.04;
            let o = v8::Object::new(sc);
            for (k, v) in [
                ("requestTime", request),
                ("startLoadTime", start_load),
                ("commitLoadTime", commit),
                ("finishDocumentLoadTime", finish_doc),
                ("finishLoadTime", finish),
                ("firstPaintTime", first_paint),
                ("firstPaintAfterLoadTime", 0.0),
            ] {
                set_prop(sc, o, k, v8::Number::new(sc, v).into());
            }
            let is_https = d
                .get_index(sc, 0)
                .and_then(as_obj)
                .and_then(|w| prop_obj(sc, w, "location"))
                .and_then(|loc| get_prop(sc, loc, "protocol"))
                .is_some_and(|v| v.to_rust_string_lossy(sc) == "https:");
            let spdy = v8::Boolean::new(sc, is_https);
            let proto = v8_str(sc, if is_https { "h2" } else { "http/1.1" });
            let nav_t = v8_str(sc, "Other");
            let alt_f = v8::Boolean::new(sc, false);
            set_prop(sc, o, "navigationType", nav_t.into());
            set_prop(sc, o, "wasFetchedViaSpdy", spdy.into());
            set_prop(sc, o, "wasNpnNegotiated", spdy.into());
            set_prop(sc, o, "npnNegotiatedProtocol", proto.into());
            set_prop(sc, o, "wasAlternateProtocolAvailable", alt_f.into());
            set_prop(sc, o, "connectionInfo", proto.into());
            rv.set(o.into());
        });
    };
    if let Some(f) = make_child_fn(cscope, lt_cb, "loadTimes", 0, Some(lt_data.into())) {
        set_prop(cscope, chrome, "loadTimes", f.into());
    }

    let csi_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let base_ms = args
                .data()
                .number_value(sc)
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or_else(crate::webidl::perf::perf_api::raw_epoch_ms_now);
            let start_e = base_ms.floor();
            let onload_t = (base_ms + 390.0).floor();
            let g = sc.get_current_context().global(sc);
            let page_t = prop_obj(sc, g, "performance")
                .and_then(|p| {
                    get_prop(sc, p, "now")
                        .and_then(as_fn)
                        .and_then(|f| f.call(sc, p.into(), &[]))
                })
                .and_then(|v| v.number_value(sc))
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(180.0);
            let o = v8::Object::new(sc);
            set_prop(sc, o, "startE", v8::Number::new(sc, start_e).into());
            set_prop(sc, o, "onloadT", v8::Number::new(sc, onload_t).into());
            set_prop(sc, o, "pageT", v8::Number::new(sc, page_t).into());
            set_prop(sc, o, "tran", v8::Integer::new(sc, 15).into());
            rv.set(o.into());
        });
    };
    if let Some(f) = make_child_fn(
        cscope,
        csi_cb,
        "csi",
        0,
        Some(v8::Number::new(cscope, anchor_ms).into()),
    ) {
        set_prop(cscope, chrome, "csi", f.into());
    }

    // Real Chrome for Android mobile omits `chrome.app`, and regular web pages
    // never expose `chrome.runtime`.
    if !super::iframe_xo_parity::is_android_mobile_persona(cscope, top_global) {
        let app = v8::Object::new(cscope);
        set_prop(
            cscope,
            app,
            "isInstalled",
            v8::Boolean::new(cscope, false).into(),
        );
        let inst_state = v8::Object::new(cscope);
        for (k, v) in [
            ("DISABLED", "disabled"),
            ("INSTALLED", "installed"),
            ("NOT_INSTALLED", "not_installed"),
        ] {
            let vv = v8_str(cscope, v);
            set_prop(cscope, inst_state, k, vv.into());
        }
        set_prop(cscope, app, "InstallState", inst_state.into());
        let run_state = v8::Object::new(cscope);
        for (k, v) in [
            ("CANNOT_RUN", "cannot_run"),
            ("READY_TO_RUN", "ready_to_run"),
            ("RUNNING", "running"),
        ] {
            let vv = v8_str(cscope, v);
            set_prop(cscope, run_state, k, vv.into());
        }
        set_prop(cscope, app, "RunningState", run_state.into());
        let app_m_cb = |scope: &mut v8::PinScope<'_, '_>,
                        args: v8::FunctionCallbackArguments<'_>,
                        rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                match args.data().int32_value(sc).unwrap_or(0) {
                    0 => rv.set_null(),
                    1 => rv.set_bool(false),
                    2 => rv.set(v8_str(sc, "disabled").into()),
                    _ => rv.set(v8_str(sc, "cannot_run").into()),
                }
            });
        };
        for (name, tag) in [
            ("getDetails", 0),
            ("getIsInstalled", 1),
            ("installState", 2),
            ("runningState", 3),
        ] {
            if let Some(f) = make_child_fn(
                cscope,
                app_m_cb,
                name,
                0,
                Some(v8::Integer::new(cscope, tag).into()),
            ) {
                set_prop(cscope, app, name, f.into());
            }
        }
        set_prop(cscope, chrome, "app", app.into());
    }

    let ck = v8_str(cscope, "chrome");
    let _ =
        child_proxy.define_own_property(cscope, ck.into(), chrome.into(), PropertyAttribute::NONE);
}

fn install_child_crypto(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
) {
    let cry_proto = make_child_iface(cscope, child_proxy, "Crypto");
    let cry = v8::Object::with_prototype_and_properties(cscope, cry_proto.into(), &[], &[]);

    let grv_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            if args.length() < 1 {
                let msg = v8_str(
                    sc,
                    "Failed to execute 'getRandomValues' on 'Crypto': 1 argument required, but only 0 present.",
                );
                let err = v8::Exception::type_error(sc, msg);
                sc.throw_exception(err);
                return;
            }
            let v = args.get(0);
            let is_int_typed = v.is_array_buffer_view()
                && !v.is_data_view()
                && !v.is_float32_array()
                && !v.is_float64_array()
                && !v.is_float16_array();
            if !is_int_typed {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "The provided ArrayBufferView is not an integer-typed array",
                    "TypeMismatchError",
                );
                return;
            }
            let Ok(ta) = Local::<v8::ArrayBufferView>::try_from(v) else {
                return;
            };
            let len = ta.byte_length();
            if len > 65536 {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "The requested length exceeds 65536 bytes",
                    "QuotaExceededError",
                );
                return;
            }
            let mut buf = vec![0u8; len];
            if getrandom::fill(&mut buf).is_err() {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "Failed to obtain OS cryptographic entropy",
                    "OperationError",
                );
                return;
            }
            let off = ta.byte_offset();
            if let Some(ab) = ta.buffer(sc) {
                let store = ab.get_backing_store();
                for (i, byte) in buf.iter().enumerate() {
                    if let Some(cell) = store.get(off + i) {
                        cell.set(*byte);
                    }
                }
            }
            rv.set(v);
        });
    };
    def_proto_method(cscope, cry_proto, "getRandomValues", 1, grv_cb, None);

    let uuid_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _args, mut rv| {
            let mut b = [0u8; 16];
            if getrandom::fill(&mut b).is_err() {
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    "Failed to obtain OS cryptographic entropy",
                    "OperationError",
                );
                return;
            }
            b[6] = (b[6] & 0x0f) | 0x40;
            b[8] = (b[8] & 0x3f) | 0x80;
            let uuid = format!(
                "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                b[6],
                b[7],
                b[8],
                b[9],
                b[10],
                b[11],
                b[12],
                b[13],
                b[14],
                b[15]
            );
            rv.set(v8_str(sc, &uuid).into());
        });
    };
    def_proto_method(cscope, cry_proto, "randomUUID", 0, uuid_cb, None);

    if let Some(top_cry) = prop_obj(cscope, top_global, "crypto")
        && let Some(subtle) = prop_obj(cscope, top_cry, "subtle")
        && let Some(sp) = build_xo_obj_proxy(cscope, subtle, &[])
    {
        def_proto_const_getter(cscope, cry_proto, "subtle", sp.into());
    }

    let crk = v8_str(cscope, "crypto");
    let _ =
        child_proxy.define_own_property(cscope, crk.into(), cry.into(), PropertyAttribute::NONE);
}

/// Read the monotonic elapsed ms from a cross-origin child context's
/// `performance` object (if installed), updating its monotonic watermark so
/// synthesized event `timeStamp` values never exceed a subsequent
/// `performance.now()` inside the iframe.
pub(crate) fn xo_child_perf_now_ms(
    scope: &mut v8::PinScope<'_, '_>,
    child_proxy: Local<'_, v8::Object>,
) -> Option<f64> {
    let perf = prop_obj(scope, child_proxy, "performance")?;
    let st = priv_get_obj(scope, perf, PRIV_XO_PERF_STATE)
        .and_then(|o| Local::<v8::Array>::try_from(o).ok())?;
    let to = st
        .get_index(scope, 0)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)?;
    let last = st
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let mut ms = crate::webidl::perf::perf_api::coarsen_elapsed_ms(
        crate::webidl::perf::perf_api::raw_epoch_ms_now() - to,
        false,
    );
    if ms < last {
        ms = last;
    }
    let _ = st.set_index(scope, 1, v8::Number::new(scope, ms).into());
    Some(ms)
}

/// Align a host-synthesized `Event` (`PointerEvent`, `TouchEvent`, `MouseEvent`,
/// `WheelEvent`, etc.) dispatched into an iframe window `win` with that iframe's
/// own `performance.now()` time origin (preventing multi-second `timeStamp`
/// drift when an iframe loads later than the top document), and re-prototype any
/// nested `TouchList` (`touches`/`targetTouches`/`changedTouches`) onto `win`.
pub(crate) fn sync_iframe_event_timestamp(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let target = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, ev)
        .unwrap_or_else(|| Local::new(scope, ev));
    if !crate::native::event::is_native_event(scope, target) {
        return;
    }
    let unwrapped_win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    let mut iframe_now: Option<f64> = None;
    if let Some(child_ctx) =
        super::iframe_context::existing_child_context_for_win(scope, unwrapped_win)
    {
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        let child_g = child_ctx.global(cscope);
        iframe_now = xo_child_perf_now_ms(cscope, child_g);
    }
    if iframe_now.is_none()
        && let Some(raw_perf) = super::iframe_runner::iframe_backing_perf(scope, unwrapped_win)
        && let Some(to) = get_prop(scope, raw_perf, "timeOrigin")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
    {
        let raw_ms = (crate::webidl::perf::perf_api::raw_epoch_ms_now() - to).max(0.0);
        iframe_now = Some(crate::webidl::perf::perf_api::coarsen_elapsed_ms(
            raw_ms, false,
        ));
    }
    if let Some(ts) = iframe_now {
        let _ = crate::native::event::set_event_timestamp(scope, target, ts);
    }
    for list_key in ["touches", "targetTouches", "changedTouches"] {
        if let Some(tl) = prop_obj(scope, target, list_key) {
            super::iframe_proto::reproto_host_obj_to_iframe(scope, top_global, win, tl);
        }
    }
}

/// Install fresh Chrome-shaped child-realm `navigator`, `screen`,
/// `visualViewport`, `console`, `chrome`, `crypto`, `performance`, `location`,
/// `history`, and `indexedDB` objects on a cross-origin/sandboxed iframe's
/// `child_proxy`.
pub(super) fn install_isolated_child_globals(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    et_proto: Local<'_, v8::Object>,
    is_sb_opaque: bool,
) {
    super::iframe_xo_navigator::install_child_navigator(
        cscope,
        top_global,
        child_proxy,
        win,
        et_proto,
    );
    install_child_screen(cscope, top_global, child_proxy, et_proto);
    super::iframe_xo_parity::install_child_visual_viewport(cscope, child_proxy, win, et_proto);
    install_child_console(cscope, child_proxy);
    let perf_to = install_child_performance(cscope, top_global, child_proxy, win, et_proto);
    install_child_chrome(cscope, top_global, child_proxy, win, perf_to);
    install_child_crypto(cscope, top_global, child_proxy);

    // Child-realm `history` wrapper (severing parent Object.prototype).
    if let Some(raw_hist) = prop_obj(cscope, win, "history")
        && let Some(hist_proxy) = build_xo_obj_proxy(cscope, raw_hist, &["scrollRestoration"])
    {
        let hk = v8_str(cscope, "history");
        let _ = child_proxy.define_own_property(
            cscope,
            hk.into(),
            hist_proxy.into(),
            PropertyAttribute::NONE,
        );
    }

    // Child-realm `location` accessor (wrapping backing `Location` in a child
    // proxy while preserving `[PutForwards=href]` on `location = url`).
    if let Some(raw_loc) = prop_obj(cscope, win, "location")
        && let Some(loc_proxy) = build_xo_obj_proxy(
            cscope,
            raw_loc,
            &[
                "href", "hash", "search", "pathname", "protocol", "host", "hostname", "port",
            ],
        )
    {
        let ao_data = v8::Array::new(cscope, 4);
        ao_data.set_index(cscope, 0, top_global.into());
        ao_data.set_index(cscope, 1, child_proxy.into());
        ao_data.set_index(cscope, 2, win.into());
        ao_data.set_index(cscope, 3, loc_proxy.into());
        let ao_get_cb = |scope: &mut v8::PinScope<'_, '_>,
                         args: v8::FunctionCallbackArguments<'_>,
                         rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
                let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
                    return;
                };
                if let (Some(tg), Some(cg), Some(w), Some(ch)) = (
                    d.get_index(sc, 0).and_then(as_obj),
                    d.get_index(sc, 1).and_then(as_obj),
                    d.get_index(sc, 2).and_then(as_obj),
                    d.get_index(sc, 3).and_then(as_obj),
                ) {
                    let list = super::iframe_xo_parity::build_child_ancestor_origins_list(
                        sc, tg, cg, w, ch,
                    );
                    rv.set(list.into());
                }
            });
        };
        if let (Some(oc), Some(aof)) = (
            prop_obj(cscope, child_proxy, "Object"),
            make_child_fn(
                cscope,
                ao_get_cb,
                "get ancestorOrigins",
                0,
                Some(ao_data.into()),
            ),
        ) {
            let desc = v8::Object::new(cscope);
            let tr = v8::Boolean::new(cscope, true);
            set_prop(cscope, desc, "get", aof.into());
            set_prop(cscope, desc, "enumerable", tr.into());
            set_prop(cscope, desc, "configurable", tr.into());
            let ak = v8_str(cscope, "ancestorOrigins");
            let _ = crate::webidl::core::value_families::call_method(
                cscope,
                oc,
                "defineProperty",
                &[loc_proxy.into(), ak.into(), desc.into()],
            );
        }
        let loc_get_cb = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_sc, args, mut rv| {
                rv.set(args.data());
            });
        };
        let loc_set_cb = |scope: &mut v8::PinScope<'_, '_>,
                          args: v8::FunctionCallbackArguments<'_>,
                          rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
                if let Some(bk) = as_obj(args.data()) {
                    set_prop(sc, bk, "href", args.get(0));
                }
            });
        };
        if let (Some(oc), Some(gf), Some(sf)) = (
            prop_obj(cscope, child_proxy, "Object"),
            make_child_fn(
                cscope,
                loc_get_cb,
                "get location",
                0,
                Some(loc_proxy.into()),
            ),
            make_child_fn(cscope, loc_set_cb, "set location", 1, Some(raw_loc.into())),
        ) {
            let desc = v8::Object::new(cscope);
            let tr = v8::Boolean::new(cscope, true);
            set_prop(cscope, desc, "get", gf.into());
            set_prop(cscope, desc, "set", sf.into());
            set_prop(cscope, desc, "enumerable", tr.into());
            set_prop(cscope, desc, "configurable", tr.into());
            let lk = v8_str(cscope, "location");
            let _ = crate::webidl::core::value_families::call_method(
                cscope,
                oc,
                "defineProperty",
                &[child_proxy.into(), lk.into(), desc.into()],
            );
        }
    }

    if is_sb_opaque {
        let idb_proto = make_child_iface(cscope, child_proxy, "IDBFactory");
        let deny_cb = |scope: &mut v8::PinScope<'_, '_>,
                       args: v8::FunctionCallbackArguments<'_>,
                       rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, _| {
                let method = args.data().to_rust_string_lossy(sc);
                crate::webidl::core::convert::throw_dom_exception(
                    sc,
                    &format!(
                        "Failed to execute '{method}' on 'IDBFactory': Access to the Indexed Database API is denied in this context."
                    ),
                    "SecurityError",
                );
            });
        };
        let dbs_cb = |scope: &mut v8::PinScope<'_, '_>,
                      args: v8::FunctionCallbackArguments<'_>,
                      rv: v8::ReturnValue<'_, v8::Value>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, mut rv| {
                let err = crate::webidl::core::convert::new_dom_exception(
                    sc,
                    "Failed to execute 'databases' on 'IDBFactory': Access to the Indexed Database API is denied in this context.",
                    "SecurityError",
                );
                if let Some(res) = v8::PromiseResolver::new(sc) {
                    let _ = res.reject(sc, err);
                    rv.set(res.get_promise(sc).into());
                }
            });
        };
        let open_k = v8_str(cscope, "open");
        let del_k = v8_str(cscope, "deleteDatabase");
        def_proto_method(cscope, idb_proto, "open", 1, deny_cb, Some(open_k.into()));
        def_proto_method(
            cscope,
            idb_proto,
            "deleteDatabase",
            1,
            deny_cb,
            Some(del_k.into()),
        );
        def_proto_method(cscope, idb_proto, "databases", 0, dbs_cb, None);
        if let Some(top_idb) = prop_obj(cscope, top_global, "indexedDB")
            && let Some(cmp_fn) = get_prop(cscope, top_idb, "cmp").and_then(as_fn)
        {
            let pair = v8::Array::new(cscope, 2);
            pair.set_index(cscope, 0, cmp_fn.into());
            pair.set_index(cscope, 1, top_idb.into());
            def_proto_method(
                cscope,
                idb_proto,
                "cmp",
                2,
                cb_xo_bound_method_forward,
                Some(pair.into()),
            );
        }
        let opaque_idb =
            v8::Object::with_prototype_and_properties(cscope, idb_proto.into(), &[], &[]);
        let ik = v8_str(cscope, "indexedDB");
        let _ = child_proxy.define_own_property(
            cscope,
            ik.into(),
            opaque_idb.into(),
            PropertyAttribute::NONE,
        );
        let _ = win.define_own_property(
            cscope,
            ik.into(),
            opaque_idb.into(),
            PropertyAttribute::NONE,
        );
    } else if let Some(win_idb) = prop_obj(cscope, win, "indexedDB") {
        let ik = v8_str(cscope, "indexedDB");
        let _ = child_proxy.define_own_property(
            cscope,
            ik.into(),
            win_idb.into(),
            PropertyAttribute::NONE,
        );
    }
}
