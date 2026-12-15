//! Worker scope masking, WorkerGlobalScope surface, scope chain proxy, and
//! `importScripts` runtime for `worker_d1m.rs` (Phase D1m-2).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::make_native_fn;
use super::worker_classic_d1m::{
    eval_classic_worker_script, extract_data_url_mime, install_worker_nav_loc_protos,
    stamp_worker_priv_state, ClassicEvalResult,
};
use super::worker_d1m::{
    call_method, get_slot, mk_fn, mk_step_fn, promise_reject, promise_resolve, unpack_step_data,
    ST_MASK_SAVED,
};
use super::worker_module_d1m::is_worker_js_mime;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) const WORKER_MAIN_ONLY: &[&str] = &[
    "document",
    "window",
    "top",
    "parent",
    "frames",
    "postMessage",
    "onmessage",
    "onmessageerror",
    "SharedWorker",
    "open",
    "stop",
    "close",
    "focus",
    "blur",
    "find",
    "scroll",
    "scrollTo",
    "scrollBy",
    "moveTo",
    "moveBy",
    "resizeTo",
    "resizeBy",
    "releaseEvents",
    "captureEvents",
    "XPathEvaluator",
    "XSLTProcessor",
    "SVGUnitTypes",
    "closed",
    "event",
    "frameElement",
    "innerHeight",
    "innerWidth",
    "opener",
    "outerHeight",
    "outerWidth",
    "pageXOffset",
    "pageYOffset",
    "scrollX",
    "scrollY",
    "screenLeft",
    "screenTop",
    "screenX",
    "screenY",
    "devicePixelRatio",
    "status",
    "defaultStatus",
    "defaultstatus",
    "length",
    "clientInformation",
    "external",
    "locationbar",
    "menubar",
    "personalbar",
    "scrollbars",
    "statusbar",
    "toolbar",
    "offscreenBuffering",
    "styleMedia",
    "MutationObserver",
    "WebKitMutationObserver",
    "ResizeObserver",
    "IntersectionObserver",
    "DOMParser",
    "XMLSerializer",
    "localStorage",
    "sessionStorage",
    "getComputedStyle",
    "getSelection",
    "requestAnimationFrame",
    "cancelAnimationFrame",
    "alert",
    "confirm",
    "prompt",
    "print",
    "history",
    "screen",
    "visualViewport",
    "Image",
    "Audio",
    "Option",
    "customElements",
    "trustedTypes",
    "Node",
    "Element",
    "HTMLElement",
    "SVGElement",
    "Document",
    "DocumentFragment",
    "ShadowRoot",
    "Location",
    "Navigator",
    "HTMLCanvasElement",
    "CanvasRenderingContext2D",
    "CanvasPath",
    "Path",
    "CanvasProxy",
    "DrawingStyle",
    "AbstractView",
    "AbstractWorker",
    "ApplicationCache",
    "BeforeUnloadEvent",
    "PopStateEvent",
    "HashChangeEvent",
    "PageTransitionEvent",
    "DOMImplementation",
    "IDBEnvironment",
    "Database",
    "UIEvent",
    "FocusEvent",
    "MouseEvent",
    "WheelEvent",
    "InputEvent",
    "KeyboardEvent",
    "CompositionEvent",
    "VTTCue",
    "VTTRegion",
];

const SURFACE_COPIES: &[&str] = &[
    "Object",
    "Array",
    "Function",
    "eval",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Symbol",
    "Reflect",
    "Proxy",
    "JSON",
    "Math",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "URIError",
    "EvalError",
    "Uint8Array",
    "Uint8ClampedArray",
    "Uint16Array",
    "Uint32Array",
    "Int8Array",
    "Int16Array",
    "Int32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "ArrayBuffer",
    "DataView",
    "WebAssembly",
    "Intl",
    "Crypto",
    "SubtleCrypto",
    "CryptoKey",
    "TextEncoder",
    "TextDecoder",
    "TextEncoderStream",
    "TextDecoderStream",
    "atob",
    "btoa",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    "fetch",
    "console",
    "Request",
    "Response",
    "Headers",
    "Blob",
    "File",
    "FileList",
    "FileReader",
    "FormData",
    "URL",
    "URLSearchParams",
    "URLPattern",
    "AbortController",
    "AbortSignal",
    "WebSocket",
    "EventSource",
    "Worker",
    "XMLHttpRequestEventTarget",
    "XMLHttpRequestUpload",
    "XMLHttpRequest",
    "BroadcastChannel",
    "DOMException",
    "QuotaExceededError",
    "EventTarget",
    "Event",
    "CustomEvent",
    "MessageEvent",
    "ErrorEvent",
    "SecurityPolicyViolationEvent",
    "CloseEvent",
    "ProgressEvent",
    "PromiseRejectionEvent",
    "MessageChannel",
    "MessagePort",
    "ReadableStream",
    "WritableStream",
    "TransformStream",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    "CompressionStream",
    "DecompressionStream",
    "Performance",
    "PerformanceEntry",
    "PerformanceMark",
    "PerformanceMeasure",
    "PerformanceObserver",
    "NavigatorUAData",
    "indexedDB",
    "IDBFactory",
    "IDBRequest",
    "IDBOpenDBRequest",
    "IDBVersionChangeEvent",
    "IDBDatabase",
    "IDBTransaction",
    "IDBObjectStore",
    "IDBIndex",
    "IDBCursor",
    "IDBCursorWithValue",
    "IDBKeyRange",
    "ImageData",
    "OffscreenCanvas",
    "ImageBitmap",
    "CanvasGradient",
    "CanvasPattern",
    "TextMetrics",
    "Path2D",
    "createImageBitmap",
    "queueMicrotask",
    "structuredClone",
];

pub(super) fn is_main_only(name: &str) -> bool {
    WORKER_MAIN_ONLY.contains(&name)
}

pub(super) fn apply_main_mask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    saved: Local<v8::Array>,
) {
    let win_slot = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let hide_tok = get_prop(scope, global, "__ditingWinSlotHide")
        .unwrap_or_else(|| v8::undefined(scope).into());
    for i in 0..saved.length() {
        let Some(entry) = saved
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let name = entry
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let has_d = entry
            .get_index(scope, 1)
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let via_slot = entry
            .get_index(scope, 3)
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        v8::tc_scope!(let tc, scope);
        if via_slot {
            if let Some(ws) = win_slot {
                set_prop(tc, ws, &name, hide_tok);
            }
        } else if has_d {
            let k = v8_str(tc, &name);
            let undef = v8::undefined(tc);
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(undef.into(), true);
            desc.set_configurable(true);
            desc.set_enumerable(false);
            let _ = global.define_property(tc, k.into(), &desc);
        } else {
            let undef = v8::undefined(tc);
            set_prop(tc, global, &name, undef.into());
        }
    }
}

pub(super) fn restore_main_mask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    saved: Local<v8::Array>,
) {
    let win_slot = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let obj_ctor =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for i in 0..saved.length() {
        let Some(entry) = saved
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let name = entry
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let d_val = entry
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::null(scope).into());
        let v_val = entry
            .get_index(scope, 2)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let via_slot = entry
            .get_index(scope, 3)
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        v8::tc_scope!(let tc, scope);
        if via_slot {
            if let Some(ws) = win_slot {
                set_prop(tc, ws, &name, v_val);
            }
        } else if d_val.boolean_value(tc) {
            if let Some(oc) = obj_ctor {
                let k = v8_str(tc, &name);
                let _ = call_method(tc, oc, "defineProperty", &[global.into(), k.into(), d_val]);
            }
        } else {
            set_prop(tc, global, &name, v_val);
        }
    }
}

pub(super) fn mask_main_thread_globals<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
) -> Local<'s, v8::Function> {
    let null_v = v8::null(scope);
    let Some(st) = get_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return mk_step_fn(scope, cb_mask_toggle, "", 0, 0, null_v.into());
    };
    if st
        .get_index(scope, ST_MASK_SAVED)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return mk_step_fn(scope, cb_mask_toggle, "", 0, 0, null_v.into());
    }
    let obj_ctor =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let win_slot = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let saved = v8::Array::new(scope, 0);
    let mut sidx = 0u32;
    for &name in WORKER_MAIN_ONLY {
        let Some(oc) = obj_ctor else {
            break;
        };
        let kv = v8_str(scope, name);
        let Some(d_v) = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[global.into(), kv.into()],
        ) else {
            continue;
        };
        let Ok(d_obj) = Local::<v8::Object>::try_from(d_v) else {
            continue;
        };
        let cfg = get_prop(scope, d_obj, "configurable")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let wr = get_prop(scope, d_obj, "writable")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let entry = v8::Array::new(scope, 4);
        entry.set_index(scope, 0, kv.into());
        if cfg {
            let u = v8::undefined(scope);
            let f = v8::Boolean::new(scope, false);
            entry.set_index(scope, 1, d_v);
            entry.set_index(scope, 2, u.into());
            entry.set_index(scope, 3, f.into());
        } else if wr {
            let null_v = v8::null(scope);
            let val =
                get_prop(scope, d_obj, "value").unwrap_or_else(|| v8::undefined(scope).into());
            let f = v8::Boolean::new(scope, false);
            entry.set_index(scope, 1, null_v.into());
            entry.set_index(scope, 2, val);
            entry.set_index(scope, 3, f.into());
        } else {
            let mut matched_slot = false;
            if let Some(ws) = win_slot {
                if ws.has(scope, kv.into()).unwrap_or(false) {
                    let cur =
                        get_prop(scope, ws, name).unwrap_or_else(|| v8::undefined(scope).into());
                    let t = v8::Boolean::new(scope, true);
                    entry.set_index(scope, 1, d_v);
                    entry.set_index(scope, 2, cur);
                    entry.set_index(scope, 3, t.into());
                    matched_slot = true;
                }
            }
            if !matched_slot {
                continue;
            }
        }
        saved.set_index(scope, sidx, entry.into());
        sidx += 1;
    }
    apply_main_mask(scope, global, saved);
    st.set_index(scope, ST_MASK_SAVED, saved.into());
    let pair = v8::Array::new(scope, 2);
    let slot_v = v8::Integer::new(scope, slot);
    pair.set_index(scope, 0, slot_v.into());
    pair.set_index(scope, 1, saved.into());
    mk_step_fn(scope, cb_mask_toggle, "", 0, 1, pair.into())
}

pub(super) fn unmask_main_thread_globals<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
) -> Local<'s, v8::Function> {
    let null_v = v8::null(scope);
    let Some(st) = get_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return mk_step_fn(scope, cb_mask_toggle, "", 0, 0, null_v.into());
    };
    let Some(saved) = st
        .get_index(scope, ST_MASK_SAVED)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return mk_step_fn(scope, cb_mask_toggle, "", 0, 0, null_v.into());
    };
    st.set_index(scope, ST_MASK_SAVED, null_v.into());
    restore_main_mask(scope, global, saved);
    let pair = v8::Array::new(scope, 2);
    let slot_v = v8::Integer::new(scope, slot);
    pair.set_index(scope, 0, slot_v.into());
    pair.set_index(scope, 1, saved.into());
    mk_step_fn(scope, cb_mask_toggle, "", 0, 2, pair.into())
}

fn build_worker_iface_ctor<'s>(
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
    let proto = get_prop(scope, ctor_obj, "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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

pub(super) fn ensure_worker_ifaces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(existing) = get_prop(scope, global, "__diting_workerIfaces")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let et_ctor =
        get_prop(scope, global, "EventTarget").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        super::worker_classic_d1m::cb_worker_proto_get,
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
    let d_perf_g = v8::Integer::new(scope, 42);
    let d_perf_s = v8::Integer::new(scope, 43);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(
            scope,
            super::worker_classic_d1m::cb_worker_proto_get,
            "get performance",
            0,
            Some(d_perf_g.into()),
        ),
        make_native_fn(
            scope,
            super::worker_classic_d1m::cb_worker_proto_get,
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
    install_hidden_val(scope, global, "__diting_workerIfaces", bag.into());
    Some(bag)
}

pub(super) fn build_worker_surface<'s>(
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
    for &k in SURFACE_COPIES {
        let kv = v8_str(scope, k);
        if global.has(scope, kv.into()) == Some(true) {
            if let Some(v) = global.get(scope, kv.into()) {
                set_prop(scope, surf, k, v);
            }
        }
    }
    if let Some(gc) =
        get_prop(scope, global, "crypto").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        stamp_worker_priv_state(scope, surf, "diting#wgs_crypto", gc);
    }

    let win_to = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "timeOrigin"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let clock_ms = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_clock_ms", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(win_to + 1.0);
    let worker_to = (clock_ms - 0.05).max(win_to + 0.05);
    let to_v = v8::Number::new(scope, worker_to);
    let perf = if let Some(inst) = super::perf_api_d1n::create_iframe_performance(scope, global) {
        if let Some(ps) = call_global(scope, global, "__diting_liftSlot", &[inst.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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

    let loc_obj =
        get_prop(scope, global, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        let parsed = get_prop(tc, global, "URL")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|u| {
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
        let null_s = v8_str(scope, "null");
        set_prop(scope, wloc_state, "origin", null_s.into());
    } else if let Some(rest) = parse_target
        .strip_prefix("blob:")
        .or_else(|| parse_target.strip_prefix("BLOB:"))
    {
        resolved_origin = url::Url::parse(rest)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string());
        let bo = v8_str(scope, &resolved_origin);
        set_prop(scope, wloc_state, "origin", bo.into());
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
    if let Some(gnav) =
        get_prop(scope, global, "navigator").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for k in [
            "hardwareConcurrency",
            "userAgent",
            "appVersion",
            "platform",
            "language",
            "languages",
            "deviceMemory",
            "userAgentData",
        ] {
            if let Some(v) = get_prop(scope, gnav, k) {
                set_prop(scope, wnav_state, k, v);
            }
        }
    }
    let f_v = v8::Boolean::new(scope, false);
    let t_v = v8::Boolean::new(scope, true);
    set_prop(scope, wnav_state, "webdriver", f_v.into());
    set_prop(scope, wnav_state, "onLine", t_v.into());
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

    let parent_sec = get_prop(scope, global, "isSecureContext")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    let sec_v = v8::Boolean::new(scope, parent_sec);
    let w_orig_v = v8_str(scope, &resolved_origin);
    set_prop(scope, surf, "isSecureContext", sec_v.into());
    set_prop(scope, surf, "origin", w_orig_v.into());
    set_prop(scope, surf, "importScripts", import_scripts);
    super::worker_net_d1m::attach_worker_extra_surface(scope, global, surf, kind, &resolved_origin);
    surf
}

pub(super) fn worker_self_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let handler = v8::Object::new(scope);
    let f_has = mk_fn(scope, cb_scope_proxy, "has", 2, 4);
    let f_get = mk_fn(scope, cb_scope_proxy, "get", 2, 1);
    let f_set = mk_fn(scope, cb_scope_proxy, "set", 3, 2);
    let f_del = mk_fn(scope, cb_scope_proxy, "deleteProperty", 2, 3);
    set_prop(scope, handler, "has", f_has.into());
    set_prop(scope, handler, "get", f_get.into());
    set_prop(scope, handler, "set", f_set.into());
    set_prop(scope, handler, "deleteProperty", f_del.into());
    super::dispatch::new_platform_proxy(scope, target, handler)
        .map(Local::<v8::Object>::from)
        .unwrap_or(target)
}

pub(super) fn worker_scope_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    let handler = v8::Object::new(scope);
    let f_has = mk_fn(scope, cb_scope_proxy, "has", 2, 0);
    let f_get = mk_fn(scope, cb_scope_proxy, "get", 2, 1);
    let f_set = mk_fn(scope, cb_scope_proxy, "set", 3, 2);
    let f_del = mk_fn(scope, cb_scope_proxy, "deleteProperty", 2, 3);
    set_prop(scope, handler, "has", f_has.into());
    set_prop(scope, handler, "get", f_get.into());
    set_prop(scope, handler, "set", f_set.into());
    set_prop(scope, handler, "deleteProperty", f_del.into());
    v8::Proxy::new(scope, target, handler)
        .map(|p| p.into())
        .unwrap_or_else(|| target.into())
}

pub(super) fn make_import_scripts_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'s, v8::Object>,
    slot: i32,
    import_shim: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    let pair = v8::Array::new(scope, 2);
    let sv = v8::Integer::new(scope, slot);
    pair.set_index(scope, 0, sv.into());
    pair.set_index(scope, 1, import_shim);
    make_native_fn(
        scope,
        cb_import_scripts_call,
        "importScripts",
        0,
        Some(pair.into()),
    )
    .unwrap()
}

pub(super) unsafe extern "C" fn cb_scope_proxy(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let op = args.data().int32_value(scope).unwrap_or(0);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let prop = args.get(1);
    let prop_str = prop.is_string().then(|| prop.to_rust_string_lossy(scope));
    let prop_is_main = prop_str.as_deref().is_some_and(is_main_only);
    let prop_is_internal = prop_str
        .as_deref()
        .is_some_and(|s| s.starts_with("__diting") || s.starts_with("__MT"));
    match op {
        // 0: `with (__diting_wscope)` has trap — claims WORKER_MAIN_ONLY so bare
        // `typeof window` / `typeof document` resolve to `undefined` instead of
        // falling out to the main-thread `window` global.
        0 => {
            let has = if target.has(scope, prop).unwrap_or(false) || prop_is_main {
                true
            } else if !prop_is_internal && prop.is_string() {
                global.has(scope, prop).unwrap_or(false)
            } else {
                false
            };
            rv.set(v8::Boolean::new(scope, has).into());
        }
        // 4: `self` / `globalThis` Proxy has trap — `"window" in self === false`.
        4 => {
            let has = if target.has(scope, prop).unwrap_or(false) {
                true
            } else if prop_is_main {
                false
            } else if !prop_is_internal && prop.is_string() {
                global.has(scope, prop).unwrap_or(false)
            } else {
                false
            };
            rv.set(v8::Boolean::new(scope, has).into());
        }
        1 => {
            if !prop_is_internal && target.has(scope, prop).unwrap_or(false) {
                if let Some(v) = target.get(scope, prop) {
                    rv.set(v);
                }
            } else if prop_is_main || prop_is_internal {
                rv.set(v8::undefined(scope).into());
            } else if prop.is_string() && global.has(scope, prop).unwrap_or(false) {
                if let Some(v) = global.get(scope, prop) {
                    rv.set(v);
                }
            } else {
                rv.set(v8::undefined(scope).into());
            }
        }
        2 => {
            let mut val = args.get(2);
            if matches!(
                prop_str.as_deref(),
                Some("onconnect" | "onmessage" | "onmessageerror" | "onerror")
            ) && !val.is_object()
            {
                val = v8::null(scope).into();
            }
            let _ = target.set(scope, prop, val);
            rv.set(v8::Boolean::new(scope, true).into());
        }
        3 => {
            let had_own = Local::<v8::Name>::try_from(prop)
                .ok()
                .and_then(|n| target.has_own_property(scope, n))
                .unwrap_or(false);
            let _ = target.delete(scope, prop);
            if !had_own
                && !prop_is_main
                && !prop_is_internal
                && prop_str
                    .as_deref()
                    .is_some_and(|s| !SURFACE_COPIES.contains(&s))
            {
                v8::tc_scope!(let tc, scope);
                let _ = global.delete(tc, prop);
            }
            rv.set(v8::Boolean::new(scope, true).into());
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_mask_toggle(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some((op, payload)) = unpack_step_data(scope, args.data()) else {
        return;
    };
    if op == 0 {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Ok(pair) = Local::<v8::Array>::try_from(payload) else {
        return;
    };
    let slot = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(saved) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = get_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if op == 1 {
        let null_v = v8::null(scope);
        st.set_index(scope, ST_MASK_SAVED, null_v.into());
        restore_main_mask(scope, global, saved);
    } else if op == 2 {
        apply_main_mask(scope, global, saved);
        st.set_index(scope, ST_MASK_SAVED, saved.into());
    }
}

pub(super) unsafe extern "C" fn cb_surface_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    match kind {
        0 => {
            let to = get_prop(scope, args.this(), "timeOrigin")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let clock_ms = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| call_method(scope, ops, "op_clock_ms", &[]))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or(to + 0.1);
            let ms = ((clock_ms - to).max(0.01) * 10.0).round() / 10.0;
            rv.set(v8::Number::new(scope, ms.max(0.01)).into());
        }
        1 => {
            if let Some(v) = get_prop(scope, args.this(), "href") {
                rv.set(v);
            }
        }
        2 => {
            let err = get_prop(scope, global, "DOMException")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| {
                    let s = v8_str(scope, "NotFoundError");
                    c.new_instance(scope, &[s.into()])
                })
                .map(|o| o.into())
                .unwrap_or_else(|| {
                    let s = v8_str(scope, "NotFoundError");
                    v8::Exception::error(scope, s)
                });
            if let Some(p) = promise_reject(scope, global, err) {
                rv.set(p);
            }
        }
        3 => {
            let arr = v8::Array::new(scope, 0);
            if let Some(p) = promise_resolve(scope, global, arr.into()) {
                rv.set(p);
            }
        }
        4 => {
            super::convert::throw_type_error(scope, "Illegal constructor");
        }
        _ => {}
    }
}

fn load_import_script_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    url: &str,
) -> Option<(Local<'s, v8::Value>, String)> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("blob:") {
        let (caller_origin, caller_part) = super::worker_d1m::context_partition_key(scope, global);
        if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            url,
            &caller_origin,
            &caller_part,
        ) {
            if !entry.mime.trim().is_empty() && !is_worker_js_mime(&entry.mime) {
                return None;
            }
            let s = String::from_utf8_lossy(&entry.bytes);
            return Some((v8_str(scope, &s).into(), url.to_string()));
        }
        if let Some(bo) = get_prop(scope, global, "__blobObjs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|m| get_prop(scope, m, url))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let btype = get_prop(scope, bo, "type")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !btype.trim().is_empty() && !is_worker_js_mime(&btype) {
                return None;
            }
            if let Some(bv) = get_prop(scope, bo, "_bytes") {
                if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bv) {
                    let mut raw = vec![0u8; view.byte_length()];
                    view.copy_contents(&mut raw);
                    let s = String::from_utf8_lossy(&raw);
                    return Some((v8_str(scope, &s).into(), url.to_string()));
                }
            }
        }
        return None;
    }
    if lower.starts_with("data:") {
        let dmime = extract_data_url_mime(url);
        if dmime.is_empty() || !is_worker_js_mime(&dmime) {
            return None;
        }
        v8::tc_scope!(let tc, scope);
        let uv = v8_str(tc, url);
        return call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
            .filter(|v| v.is_string() && !tc.has_caught())
            .map(|t| (t, url.to_string()));
    }
    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        return None;
    }
    v8::tc_scope!(let tc, scope);
    let ops = get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let page_origin = get_prop(tc, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(tc, l, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    let uv = v8_str(tc, url);
    let mv = v8_str(tc, "GET");
    // Bound synchronous importScripts network wait below the 8s V8 script
    // watchdog so a slow/stalled remote worker chunk throws a catchable JS
    // error instead of terminating the page's event loop.
    let hv = v8_str(tc, r#"{"__diting_sync_timeout_ms":"4000"}"#);
    let bv = v8_str(tc, "");
    let pov = v8_str(tc, &page_origin);
    let mode = v8_str(tc, "no-cors");
    let creds = v8_str(tc, "same-origin");
    let parsed = call_method(
        tc,
        ops,
        "op_fetch_url_sync",
        &[
            uv.into(),
            mv.into(),
            hv.into(),
            bv.into(),
            pov.into(),
            mode.into(),
            creds.into(),
        ],
    )
    .and_then(|v| Local::<v8::String>::try_from(v).ok())
    .and_then(|s| v8::json::parse(tc, s))
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if tc.has_caught() {
        return None;
    }
    if get_prop(tc, parsed, "blocked").is_some_and(|v| v.boolean_value(tc))
        || get_prop(tc, parsed, "corsBlocked").is_some_and(|v| v.boolean_value(tc))
    {
        return None;
    }
    let status = get_prop(tc, parsed, "status")
        .and_then(|v| v.int32_value(tc))
        .unwrap_or(0);
    if !(200..300).contains(&status) {
        return None;
    }
    let mut ct_val = String::new();
    let mut nosniff = false;
    if let Some(hdrs) =
        get_prop(tc, parsed, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(keys) = hdrs.get_own_property_names(tc, Default::default()) {
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(tc, i) {
                    let ks = k.to_rust_string_lossy(tc);
                    if ks.eq_ignore_ascii_case("content-type") {
                        if let Some(cv) = hdrs.get(tc, k) {
                            ct_val = cv.to_rust_string_lossy(tc);
                        }
                    } else if ks.eq_ignore_ascii_case("x-content-type-options") {
                        if let Some(cv) = hdrs.get(tc, k) {
                            if cv
                                .to_rust_string_lossy(tc)
                                .split(',')
                                .any(|p| p.trim().eq_ignore_ascii_case("nosniff"))
                            {
                                nosniff = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if (!ct_val.trim().is_empty() && !is_worker_js_mime(&ct_val))
        || (nosniff && !is_worker_js_mime(&ct_val))
    {
        return None;
    }
    let final_url = get_prop(tc, parsed, "final_url")
        .filter(|v| v.is_string() && v.boolean_value(tc))
        .or_else(|| get_prop(tc, parsed, "url").filter(|v| v.is_string() && v.boolean_value(tc)))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| url.to_string());
    let b64 = get_prop(tc, parsed, "bodyBase64")
        .filter(|v| v.is_string())
        .unwrap_or_else(|| v8_str(tc, "").into());
    let bytes = call_global(tc, global, "_base64ToUint8Array", &[b64])?;
    let td_ctor = get_prop(tc, global, "TextDecoder")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let utf8 = v8_str(tc, "utf-8");
    let td = td_ctor.new_instance(tc, &[utf8.into()])?;
    let text = call_method(tc, td, "decode", &[bytes])?;
    if tc.has_caught() || !text.is_string() {
        return None;
    }
    Some((text, final_url))
}

pub(super) fn make_module_reject_import_scripts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Value> {
    let flag = v8::Boolean::new(scope, false);
    make_native_fn(
        scope,
        cb_import_scripts_call,
        "importScripts",
        0,
        Some(flag.into()),
    )
    .unwrap()
    .into()
}

fn strict_resolve_import_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    shim: Local<'_, v8::Object>,
) -> Option<String> {
    let worker_url = get_prop(scope, shim, "_url")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let try_parse = |sc: &mut v8::PinScope<'_, '_>, u: &str, b: Option<&str>| -> Option<String> {
        v8::tc_scope!(let tc, sc);
        let u_ctor =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let uv = v8_str(tc, u);
        let inst = match b {
            Some(base_s) => {
                let bv = v8_str(tc, base_s);
                u_ctor.new_instance(tc, &[uv.into(), bv.into()])
            }
            None => u_ctor.new_instance(tc, &[uv.into()]),
        };
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        inst.and_then(|o| get_prop(tc, o, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
    };
    if let Some(ref wu) = worker_url {
        if let Some(href) = try_parse(scope, raw, Some(wu)) {
            return Some(href);
        }
        if raw.starts_with('/') {
            if let Some(rest) = wu
                .strip_prefix("blob:")
                .or_else(|| wu.strip_prefix("BLOB:"))
            {
                if let Ok(parsed) = url::Url::parse(rest) {
                    let origin_base = format!("{}/", parsed.origin().ascii_serialization());
                    if let Some(href) = try_parse(scope, raw, Some(&origin_base)) {
                        return Some(href);
                    }
                }
            }
        }
        return None;
    }
    let page_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    try_parse(scope, raw, page_href.as_deref())
}

pub(super) unsafe extern "C" fn cb_import_scripts_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.data().is_boolean() {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let slot = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(shim) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    // HTML §10.2.5.1 step 2-4: stringify & parse ALL URLs upfront before fetching or executing any.
    let argc = args.length();
    if argc == 0 {
        return;
    }
    let mut raw_urls = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let Some(js_s) = args.get(i).to_string(scope) else {
            return;
        };
        raw_urls.push(js_s.to_rust_string_lossy(scope));
    }
    let blob_objs =
        get_prop(scope, global, "__blobObjs").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    type ImportScriptTarget<'s> = (String, String, Option<Option<Local<'s, v8::Value>>>);
    let mut resolved_targets: Vec<ImportScriptTarget<'_>> = Vec::with_capacity(raw_urls.len());
    for raw in raw_urls {
        let Some(u) = strict_resolve_import_url(scope, global, &raw, shim) else {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The URL '{raw}' is invalid."
                ),
                "SyntaxError",
            );
            return;
        };
        let prepared_blob = if u.to_ascii_lowercase().starts_with("blob:") {
            let (caller_origin, caller_part) =
                super::worker_d1m::context_partition_key(scope, global);
            let snap = if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
                scope,
                &u,
                &caller_origin,
                &caller_part,
            ) {
                if entry.mime.trim().is_empty() || is_worker_js_mime(&entry.mime) {
                    let s = String::from_utf8_lossy(&entry.bytes);
                    Some(v8_str(scope, &s).into())
                } else {
                    None
                }
            } else {
                blob_objs
                    .and_then(|bo| get_prop(scope, bo, &u))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| {
                        let mime_ok = get_prop(scope, b, "type")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .is_none_or(|t| t.trim().is_empty() || is_worker_js_mime(&t));
                        if !mime_ok {
                            return None;
                        }
                        let bv = get_prop(scope, b, "_bytes")?;
                        let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
                        let mut bytes = vec![0u8; view.byte_length()];
                        view.copy_contents(&mut bytes);
                        let s = String::from_utf8_lossy(&bytes);
                        Some(v8_str(scope, &s).into())
                    })
            };
            Some(snap)
        } else {
            None
        };
        resolved_targets.push((raw, u, prepared_blob));
    }

    let wself =
        get_prop(scope, shim, "_workerSelf").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let wself_raw =
        get_prop(scope, shim, "_workerRaw").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let scope_chain = get_prop(scope, shim, "_workerScopeChain");
    let worker_origin = wself_raw
        .and_then(|ws| get_prop(scope, ws, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    for (raw, u, prepared_blob) in resolved_targets {
        let loaded_opt: Option<(Local<v8::Value>, String)> = match prepared_blob {
            Some(snap) => snap.map(|t| (t, u.clone())),
            None => get_prop(scope, shim, "_imported")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &u))
                .filter(|v| v.is_string())
                .map(|t| (t, u.clone()))
                .or_else(|| {
                    let (loaded, final_url) = load_import_script_sync(scope, global, &u)?;
                    if final_url == u {
                        let imp_map = get_prop(scope, shim, "_imported")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .unwrap_or_else(|| {
                                let m = v8::Object::new(scope);
                                set_prop(scope, shim, "_imported", m.into());
                                m
                            });
                        set_prop(scope, imp_map, &u, loaded);
                    }
                    Some((loaded, final_url))
                }),
        };
        let Some((text_v, final_url)) = loaded_opt else {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to load."
                ),
                "NetworkError",
            );
            return;
        };
        let lower_final = final_url.to_ascii_lowercase();
        let muted_errors = (lower_final.starts_with("http:") || lower_final.starts_with("https:"))
            && (worker_origin == "null"
                || (!worker_origin.is_empty()
                    && url::Url::parse(&final_url)
                        .ok()
                        .map(|p| p.origin().ascii_serialization())
                        .is_some_and(|fo| fo != worker_origin)));
        let code_s = text_v.to_rust_string_lossy(scope);
        if let (Some(ws), Some(ws_raw), Some(sc)) = (wself, wself_raw, scope_chain) {
            let res = eval_classic_worker_script(
                scope,
                global,
                slot,
                ws,
                ws_raw,
                sc,
                &code_s,
                Some(&final_url),
                !muted_errors,
            );
            if !matches!(res, ClassicEvalResult::Ok) {
                if muted_errors {
                    throw_dom_exception(
                        scope,
                        &format!(
                            "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to execute."
                        ),
                        "NetworkError",
                    );
                }
                return;
            }
        } else if let Some(ev) =
            get_prop(scope, global, "eval").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if ev.call(scope, global.into(), &[text_v]).is_none() {
                return;
            }
        }
    }
}
