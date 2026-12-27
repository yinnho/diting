//! WorkerGlobalScope surface, interface hierarchy (`WorkerGlobalScope`,
//! `DedicatedWorkerGlobalScope`, `SharedWorkerGlobalScope`,
//! `ServiceWorkerGlobalScope`), and `importScripts` runtime.

use super::worker_classic::{install_worker_nav_loc_protos, stamp_worker_priv_state};
use super::worker_core::{mk_fn, promise_reject, promise_resolve};
pub(crate) use super::worker_import_scripts::{
    cb_import_scripts_call, make_import_scripts_fn, make_module_reject_import_scripts,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_obj, priv_get_obj, priv_set, prop_f64, prop_fn, prop_obj, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

#[rustfmt::skip]
pub(crate) const WORKER_MAIN_ONLY: &[&str] = &[
    "document", "window", "top", "parent", "frames", "postMessage", "onmessage",
    "onmessageerror", "SharedWorker", "open", "stop", "close", "focus", "blur", "find",
    "scroll", "scrollTo", "scrollBy", "moveTo", "moveBy", "resizeTo", "resizeBy",
    "releaseEvents", "captureEvents", "XPathEvaluator", "XSLTProcessor", "SVGUnitTypes",
    "closed", "event", "frameElement", "innerHeight", "innerWidth", "opener", "outerHeight",
    "outerWidth", "pageXOffset", "pageYOffset", "scrollX", "scrollY", "screenLeft", "screenTop",
    "screenX", "screenY", "devicePixelRatio", "status", "defaultStatus", "defaultstatus",
    "length", "clientInformation", "external", "locationbar", "menubar", "personalbar",
    "scrollbars", "statusbar", "toolbar", "offscreenBuffering", "styleMedia",
    "MutationObserver", "WebKitMutationObserver", "ResizeObserver", "IntersectionObserver",
    "DOMParser", "XMLSerializer", "localStorage", "sessionStorage", "getComputedStyle",
    "getSelection", "requestAnimationFrame", "cancelAnimationFrame", "alert", "confirm",
    "prompt", "print", "history", "screen", "visualViewport", "Image", "Audio", "Option",
    "customElements", "Node", "Element", "HTMLElement", "SVGElement", "Document",
    "DocumentFragment", "ShadowRoot", "Location", "Navigator", "HTMLCanvasElement",
    "CanvasRenderingContext2D", "CanvasPath", "Path", "CanvasProxy", "DrawingStyle",
    "AbstractView", "AbstractWorker", "ApplicationCache", "BeforeUnloadEvent", "PopStateEvent",
    "HashChangeEvent", "PageTransitionEvent", "DOMImplementation", "IDBEnvironment", "Database",
    "UIEvent", "FocusEvent", "MouseEvent", "WheelEvent", "InputEvent", "KeyboardEvent",
    "CompositionEvent", "VTTCue", "VTTRegion", "fetchLater", "FetchLaterResult",
    "ModelContext", "Tool", "ToolActivatedEvent", "ToolCancelEvent", "ToolExecutionError",
    "ToolManager", "ToolSource", "toolManager",
];

#[rustfmt::skip]
const SURFACE_COPIES_EXTRA: &[&str] = &[
    "Crypto", "SubtleCrypto", "CryptoKey", "TextEncoder", "TextDecoder", "TextEncoderStream",
    "TextDecoderStream", "atob", "btoa", "setTimeout", "setInterval", "clearTimeout",
    "clearInterval", "fetch", "console", "Request", "Response", "Headers", "Blob", "File",
    "FileList", "FileReader", "FormData", "URL", "URLSearchParams", "URLPattern",
    "AbortController", "AbortSignal", "WebSocket", "EventSource", "Worker",
    "XMLHttpRequestEventTarget", "XMLHttpRequestUpload", "XMLHttpRequest", "BroadcastChannel",
    "DOMException", "QuotaExceededError", "EventTarget", "Event", "CustomEvent", "MessageEvent",
    "ErrorEvent", "SecurityPolicyViolationEvent", "ReportingObserver", "ReportBody",
    "CSPViolationReportBody", "trustedTypes", "TrustedHTML", "TrustedScript",
    "TrustedScriptURL", "TrustedTypePolicy", "TrustedTypePolicyFactory", "CloseEvent",
    "ProgressEvent", "PromiseRejectionEvent", "MessageChannel", "MessagePort", "ReadableStream",
    "WritableStream", "TransformStream", "ByteLengthQueuingStrategy", "CountQueuingStrategy",
    "CompressionStream", "DecompressionStream", "Performance", "PerformanceEntry",
    "PerformanceMark", "PerformanceMeasure", "PerformanceObserver", "NavigatorUAData",
    "IDBFactory", "IDBRequest", "IDBOpenDBRequest", "IDBVersionChangeEvent",
    "IDBDatabase", "IDBTransaction", "IDBObjectStore", "IDBIndex", "IDBCursor",
    "IDBCursorWithValue", "IDBKeyRange", "ImageData", "OffscreenCanvas", "ImageBitmap",
    "CanvasGradient", "CanvasPattern", "TextMetrics", "Path2D", "createImageBitmap",
    "queueMicrotask", "structuredClone", "caches", "Cache", "CacheStorage", "ServiceWorker",
    "ServiceWorkerContainer", "ServiceWorkerRegistration",
];

pub(crate) fn build_worker_iface_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    parent_ctor: Option<Local<'s, v8::Object>>,
    parent_proto: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let name_s = v8_str(scope, name);
    let d4 = v8::Integer::new(scope, 4);
    let tmpl = v8::FunctionTemplate::builder_raw(cb_surface_fn)
        .length(0)
        .data(d4.into())
        .build(scope);
    tmpl.set_class_name(name_s);
    tmpl.read_only_prototype();
    let ctor_fn = tmpl.get_function(scope)?;
    ctor_fn.set_name(name_s);
    let ctor_obj: Local<v8::Object> = ctor_fn.into();
    let proto = prop_obj(scope, ctor_obj, "prototype")?;
    let sym_tag: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
    let mut tag_desc = v8::PropertyDescriptor::new_from_value_writable(name_s.into(), false);
    tag_desc.set_enumerable(false);
    tag_desc.set_configurable(true);
    let _ = proto.define_property(scope, sym_tag, &tag_desc);
    if let Some(pp) = parent_proto {
        let _ = proto.set_prototype(scope, pp);
    }
    if let Some(pc) = parent_ctor {
        let _ = ctor_obj.set_prototype(scope, pc.into());
    }
    Some((ctor_obj, proto))
}

pub(crate) fn ensure_worker_ifaces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(existing) = priv_get_obj(scope, global, b"diting#g:workerIfaces") {
        return Some(existing);
    }
    let et_ctor = prop_obj(scope, global, "EventTarget");
    let et_proto = et_ctor.and_then(|c| get_prop(scope, c, "prototype"));
    let (wgs_c, wgs_p) = build_worker_iface_ctor(scope, "WorkerGlobalScope", et_ctor, et_proto)?;
    let (dwgs_c, dwgs_p) = build_worker_iface_ctor(
        scope,
        "DedicatedWorkerGlobalScope",
        Some(wgs_c),
        Some(wgs_p.into()),
    )?;
    let (swgs_c, swgs_p) = build_worker_iface_ctor(
        scope,
        "SharedWorkerGlobalScope",
        Some(wgs_c),
        Some(wgs_p.into()),
    )?;
    let (svwgs_c, svwgs_p) = build_worker_iface_ctor(
        scope,
        "ServiceWorkerGlobalScope",
        Some(wgs_c),
        Some(wgs_p.into()),
    )?;
    let (wloc_c, wloc_p) = build_worker_iface_ctor(scope, "WorkerLocation", None, None)?;
    let (wnav_c, wnav_p) = build_worker_iface_ctor(scope, "WorkerNavigator", None, None)?;
    install_worker_nav_loc_protos(scope, wnav_p, wloc_p);
    let d_crypto = v8::Integer::new(scope, 41);
    if let Some(gf) = make_native_fn(
        scope,
        super::worker_classic::cb_worker_proto_get,
        "get crypto",
        0,
        Some(d_crypto.into()),
    ) {
        let undef_v: Local<v8::Value> = v8::undefined(scope).into();
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(scope, "crypto");
        let _ = wgs_p.define_property(scope, k.into(), &desc);
    }
    let d_idb = v8::Integer::new(scope, 52);
    if let Some(gf) = make_native_fn(
        scope,
        super::worker_classic::cb_worker_proto_get,
        "get indexedDB",
        0,
        Some(d_idb.into()),
    ) {
        let undef_v: Local<v8::Value> = v8::undefined(scope).into();
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(scope, "indexedDB");
        let _ = wgs_p.define_property(scope, k.into(), &desc);
    }
    let d_perf_g = v8::Integer::new(scope, 42);
    let d_perf_s = v8::Integer::new(scope, 43);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(
            scope,
            super::worker_classic::cb_worker_proto_get,
            "get performance",
            0,
            Some(d_perf_g.into()),
        ),
        make_native_fn(
            scope,
            super::worker_classic::cb_worker_proto_get,
            "set performance",
            1,
            Some(d_perf_s.into()),
        ),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k = v8_str(scope, "performance");
        let _ = wgs_p.define_property(scope, k.into(), &desc);
    }

    let bag = v8::Object::new(scope);
    set_prop(scope, bag, "WorkerGlobalScope", wgs_c.into());
    set_prop(scope, bag, "DedicatedWorkerGlobalScope", dwgs_c.into());
    set_prop(scope, bag, "SharedWorkerGlobalScope", swgs_c.into());
    set_prop(scope, bag, "ServiceWorkerGlobalScope", svwgs_c.into());
    set_prop(scope, bag, "WorkerLocation", wloc_c.into());
    set_prop(scope, bag, "WorkerNavigator", wnav_c.into());
    set_prop(scope, bag, "_dwgsProto", dwgs_p.into());
    set_prop(scope, bag, "_swgsProto", swgs_p.into());
    set_prop(scope, bag, "_svwgsProto", svwgs_p.into());
    set_prop(scope, bag, "_wlocProto", wloc_p.into());
    set_prop(scope, bag, "_wnavProto", wnav_p.into());
    priv_set(scope, global, b"diting#g:workerIfaces", bag.into());
    Some(bag)
}

pub(crate) fn build_worker_surface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    import_scripts: Local<'s, v8::Value>,
    kind: &str,
    script_url: Option<&str>,
) -> Local<'s, v8::Object> {
    let surf = v8::Object::new(scope);
    let ifaces = ensure_worker_ifaces(scope, global);
    if let Some(bag) = ifaces {
        let proto_key = match kind {
            "shared" => "_swgsProto",
            "service" => "_svwgsProto",
            _ => "_dwgsProto",
        };
        if let Some(p) = get_prop(scope, bag, proto_key) {
            let _ = surf.set_prototype(scope, p);
        }
        let kind_ctor = match kind {
            "shared" => "SharedWorkerGlobalScope",
            "service" => "ServiceWorkerGlobalScope",
            _ => "DedicatedWorkerGlobalScope",
        };
        for k in [
            "WorkerGlobalScope",
            kind_ctor,
            "WorkerLocation",
            "WorkerNavigator",
        ] {
            if let Some(c) = get_prop(scope, bag, k) {
                set_prop(scope, surf, k, c);
            }
        }
    }
    for &k in super::worker_module_v8::REALM_INTRINSICS[..39]
        .iter()
        .chain(SURFACE_COPIES_EXTRA)
    {
        let kv = v8_str(scope, k);
        if global.has(scope, kv.into()) == Some(true)
            && let Some(v) = global.get(scope, kv.into())
        {
            let _ = surf.define_own_property(scope, kv.into(), v, v8::PropertyAttribute::DONT_ENUM);
        }
    }
    if kind == "service"
        && let Some(orig_url) = prop_obj(scope, global, "URL")
    {
        let ctor_fn = v8::Function::builder_raw(cb_sw_url_ctor)
            .data(orig_url.into())
            .length(1)
            .build(scope);
        if let Some(sw_url) = ctor_fn {
            let name_s = v8_str(scope, "URL");
            sw_url.set_name(name_s);
            if let Some(up) = get_prop(scope, orig_url, "prototype") {
                set_prop(scope, sw_url.into(), "prototype", up);
            }
            for st_m in ["canParse", "parse"] {
                if let Some(mf) = get_prop(scope, orig_url, st_m) {
                    set_prop(scope, sw_url.into(), st_m, mf);
                }
            }
            let uk = v8_str(scope, "URL");
            let _ = surf.define_own_property(
                scope,
                uk.into(),
                sw_url.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
        }
    }
    // Give each worker scope its own isolated TrustedTypePolicyFactory instance
    // so `trustedTypes.defaultPolicy` does not collide with Window's.
    if let Some(tt_proto) = prop_obj(scope, global, "TrustedTypePolicyFactory")
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        let isolated_tt = v8::Object::with_prototype_and_properties(scope, tt_proto, &[], &[]);
        set_prop(scope, surf, "trustedTypes", isolated_tt.into());
    }
    if let Some(gc) = prop_obj(scope, global, "crypto") {
        stamp_worker_priv_state(scope, surf, "diting#wgs_crypto", gc);
    }
    if let Some(gidb) = prop_obj(scope, global, "indexedDB") {
        stamp_worker_priv_state(scope, surf, "diting#wgs_indexeddb", gidb);
    }

    let win_to = prop_obj(scope, global, "performance")
        .and_then(|p| get_prop(scope, p, "timeOrigin"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let clock_ms = Some(crate::webidl::perf::perf_api::clock_ms_now())
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(win_to + 1.0);
    let worker_to = clock_ms.max(win_to);
    let to_v = v8::Number::new(scope, worker_to);
    let perf = if let Some(inst) =
        crate::webidl::perf::perf_api::create_iframe_performance(scope, global)
    {
        if let Some(ps) = Some(crate::webidl::core::runtime_shims::ensure_lift_slot(
            scope, inst,
        )) {
            set_prop(scope, ps, "_timeOrigin", to_v.into());
        }
        inst
    } else {
        let fallback = v8::Object::new(scope);
        let f_now = mk_fn(scope, cb_surface_fn, "now", 0, 0);
        set_prop(scope, fallback, "now", f_now.into());
        set_prop(scope, fallback, "timeOrigin", to_v.into());
        fallback
    };
    stamp_worker_priv_state(scope, surf, "diting#wgs_performance", perf);

    let loc_obj = prop_obj(scope, global, "location");
    let loc_str = |sc: &mut v8::PinScope<'_, '_>, key: &str, fallback: &str| -> String {
        loc_obj
            .and_then(|l| get_prop(sc, l, key))
            .filter(|v| v.boolean_value(sc))
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_else(|| fallback.to_string())
    };
    let wloc = v8::Object::new(scope);
    if let Some(p) = ifaces.and_then(|bag| get_prop(scope, bag, "_wlocProto")) {
        let _ = wloc.set_prototype(scope, p);
    }
    let wloc_state = v8::Object::new(scope);
    let s_href = loc_str(scope, "href", "https://example.com/");
    let s_orig = loc_str(scope, "origin", "https://example.com");
    let s_host = loc_str(scope, "host", "example.com");
    let s_hname = loc_str(scope, "hostname", "example.com");
    let l_href = v8_str(scope, &s_href);
    let l_orig = v8_str(scope, &s_orig);
    let l_prot = v8_str(scope, "https:");
    let l_host = v8_str(scope, &s_host);
    let l_hname = v8_str(scope, &s_hname);
    let l_port = v8_str(scope, "");
    let l_path = v8_str(scope, "/");
    set_prop(scope, wloc_state, "href", l_href.into());
    set_prop(scope, wloc_state, "origin", l_orig.into());
    set_prop(scope, wloc_state, "protocol", l_prot.into());
    set_prop(scope, wloc_state, "host", l_host.into());
    set_prop(scope, wloc_state, "hostname", l_hname.into());
    set_prop(scope, wloc_state, "port", l_port.into());
    set_prop(scope, wloc_state, "pathname", l_path.into());
    set_prop(scope, wloc_state, "search", l_port.into());
    set_prop(scope, wloc_state, "hash", l_port.into());
    let parse_target = script_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&s_href);
    let mut resolved_origin = s_orig.clone();
    {
        v8::tc_scope!(let tc, scope);
        let uv = v8_str(tc, parse_target);
        let bv = v8_str(tc, &s_href);
        let parsed = prop_fn(tc, global, "URL").and_then(|u| {
            u.new_instance(tc, &[uv.into(), bv.into()])
                .or_else(|| u.new_instance(tc, &[uv.into()]))
        });
        if let Some(p) = parsed {
            for k in [
                "href", "origin", "protocol", "host", "hostname", "port", "pathname", "search",
                "hash",
            ] {
                if let Some(fv) = get_prop(tc, p, k) {
                    set_prop(tc, wloc_state, k, fv);
                }
            }
        }
    }
    let target_low = parse_target.to_ascii_lowercase();
    if target_low.starts_with("data:") {
        resolved_origin = "null".to_string();
        set_prop_str(scope, wloc_state, "origin", "null");
    } else if let Some(rest) = parse_target
        .strip_prefix("blob:")
        .or_else(|| parse_target.strip_prefix("BLOB:"))
    {
        resolved_origin = url::Url::parse(rest)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string());
        set_prop_str(scope, wloc_state, "origin", &resolved_origin);
    } else if let Some(wo) = get_prop(scope, wloc_state, "origin").filter(|v| v.is_string()) {
        let s = wo.to_rust_string_lossy(scope);
        if !s.is_empty() {
            resolved_origin = s;
        }
    }
    stamp_worker_priv_state(scope, wloc, "diting#wloc", wloc_state);
    set_prop(scope, surf, "location", wloc.into());

    let wnav = v8::Object::new(scope);
    if let Some(p) = ifaces.and_then(|bag| get_prop(scope, bag, "_wnavProto")) {
        let _ = wnav.set_prototype(scope, p);
    }
    let wnav_state = v8::Object::new(scope);
    let s_moz = v8_str(scope, "Mozilla");
    let s_ns = v8_str(scope, "Netscape");
    let s_gecko = v8_str(scope, "Gecko");
    set_prop(scope, wnav_state, "appCodeName", s_moz.into());
    set_prop(scope, wnav_state, "appName", s_ns.into());
    set_prop(scope, wnav_state, "product", s_gecko.into());
    if let Some(gnav) = prop_obj(scope, global, "navigator") {
        for k in [
            "hardwareConcurrency",
            "userAgent",
            "appVersion",
            "platform",
            "language",
            "languages",
            "deviceMemory",
            "userAgentData",
            "storage",
            "locks",
            "permissions",
            "connection",
        ] {
            if let Some(v) = get_prop(scope, gnav, k) {
                set_prop(scope, wnav_state, k, v);
            }
        }
    }
    let parent_sec = get_prop(scope, global, "isSecureContext")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let f_v = v8::Boolean::new(scope, false);
    let t_v = v8::Boolean::new(scope, true);
    set_prop(scope, wnav_state, "webdriver", f_v.into());
    set_prop(scope, wnav_state, "onLine", t_v.into());
    if parent_sec && resolved_origin != "null" {
        let swc = super::service_worker::make_worker_sw_container(scope, global, surf);
        set_prop(scope, wnav_state, "serviceWorker", swc.into());
    }
    stamp_worker_priv_state(scope, wnav, "diting#wnav", wnav_state);
    set_prop(scope, surf, "navigator", wnav.into());

    // W3C Service Workers §5.4 (`WindowOrWorkerGlobalScope.caches`): expose the
    // origin's real `CacheStorage` implementation inside non-opaque workers so
    // PWA/Workbox/Angular service workers can use `caches.open`. Opaque
    // (`data:`) workers must NOT inherit the parent page's `caches`.
    if resolved_origin != "null" {
        if let Some(g_caches) = get_prop(scope, global, "caches").filter(|v| v.is_object()) {
            set_prop(scope, surf, "caches", g_caches);
        } else {
            let caches = v8::Object::new(scope);
            let f_open = mk_fn(scope, cb_surface_fn, "open", 0, 2);
            let f_keys = mk_fn(scope, cb_surface_fn, "keys", 0, 3);
            set_prop(scope, caches, "open", f_open.into());
            set_prop(scope, caches, "keys", f_keys.into());
            set_prop(scope, surf, "caches", caches.into());
        }
    } else {
        let caches = v8::Object::new(scope);
        let f_open = mk_fn(scope, cb_surface_fn, "open", 0, 2);
        let f_keys = mk_fn(scope, cb_surface_fn, "keys", 0, 3);
        set_prop(scope, caches, "open", f_open.into());
        set_prop(scope, caches, "keys", f_keys.into());
        set_prop(scope, surf, "caches", caches.into());
    }

    let sec_v = v8::Boolean::new(scope, parent_sec);
    let w_orig_v = v8_str(scope, &resolved_origin);
    set_prop(scope, surf, "isSecureContext", sec_v.into());
    set_prop(scope, surf, "origin", w_orig_v.into());
    set_prop(scope, surf, "importScripts", import_scripts);
    super::worker_net::attach_worker_extra_surface(scope, global, surf, kind, &resolved_origin);
    surf
}

webidl_cb!(fn cb_sw_url_ctor(scope, global, args, mut rv) -> Option<()> {
    let orig = as_obj(args.data())?;
    let reflect = prop_obj(scope, global, "Reflect")?;
    let arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        arr.set_index(scope, i as u32, args.get(i));
    }
    let res = crate::webidl::fetch::blob_form::call_method(
        scope,
        reflect,
        "construct",
        &[orig.into(), arr.into()],
    )?;
    rv.set(res);
});

webidl_cb!(pub(crate) fn cb_surface_fn(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    match kind {
        0 => {
            let to = prop_f64(scope, args.this(), "timeOrigin")
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let coi =
                crate::webidl::core::v8_util::prop_bool(scope, global, "crossOriginIsolated");
            let ms = crate::webidl::perf::perf_api::coarsen_elapsed_ms(
                crate::webidl::perf::perf_api::raw_epoch_ms_now() - to,
                coi,
            );
            rv.set(v8::Number::new(scope, ms).into());
        }
        1 => {
            rv_opt(&mut rv, get_prop(scope, args.this(), "href"));
        }
        2 => {
            let err = prop_fn(scope, global, "DOMException")
                .and_then(|c| {
                    let s = v8_str(scope, "NotFoundError");
                    c.new_instance(scope, &[s.into()])
                })
                .map(|o| o.into())
                .unwrap_or_else(|| {
                    let s = v8_str(scope, "NotFoundError");
                    v8::Exception::error(scope, s)
                });
            rv_opt(&mut rv, promise_reject(scope, global, err));
        }
        3 => {
            let arr = v8::Array::new(scope, 0);
            rv_opt(&mut rv, promise_resolve(scope, global, arr.into()));
        }
        4 => {
            crate::webidl::core::convert::throw_type_error(scope, "Illegal constructor");
        }
        _ => {}
    }
});
