//! `structuredClone` entry point, cached realm intrinsic lookup, and transfer
//! helpers (`ImageBitmap`, `OffscreenCanvas`, `ReadableStream`).
//!
//! All structured-clone graph walking lives in [`crate::worker_wire`].

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_fn, as_obj, prop_bool, webidl_cb};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop};
use v8::{self, Local};

const PRIV_SC_INTRINSICS: &str = "diting:sc_intrinsics";
pub(crate) const PRIV_IB_DETACHED: &str = "diting:ib_detached";
pub(crate) const PRIV_OC_DETACHED: &str = "diting:oc_detached";

#[rustfmt::skip]
const CACHED_INTRINSICS: &[&str] = &[
    "ArrayBuffer", "DataView", "RegExp", "Boolean", "Number", "String", "Object", "Error",
    "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError", "File",
    "Blob", "FileList", "_makeFileList", "MessagePort", "ImageData", "ImageBitmap",
    "OffscreenCanvas", "Uint8ClampedArray", "ReadableStream", "Node", "DOMException",
    "DOMRect", "DOMRectReadOnly", "DOMPoint", "DOMPointReadOnly", "DOMMatrix",
    "DOMMatrixReadOnly", "FormData", "Navigator",
    "Location", "Worker", "SharedWorker", "XMLHttpRequest", "MessageChannel", "AbortController",
    "AbortSignal", "Event", "EventTarget", "PerformanceEntry", "PerformanceObserver",
    "PerformanceObserverEntryList",
];

/// Snapshot all realm intrinsic constructors used by structured-clone onto a
/// V8 private symbol on `global` so deleting `globalThis.Blob`,
/// `globalThis.MessagePort`, etc. cannot break serialization/deserialization.
pub(crate) fn cache_sc_intrinsics(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let null_v = v8::null(scope);
    let cache = v8::Object::with_prototype_and_properties(scope, null_v.into(), &[], &[]);
    for &name in CACHED_INTRINSICS {
        if let Some(v) = get_prop(scope, global, name).filter(|v| !v.is_undefined()) {
            set_prop(scope, cache, name, v);
        }
    }
    crate::webidl::core::v8_util::set_priv_val(scope, global, PRIV_SC_INTRINSICS, cache.into());
}

fn sc_intrinsic_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cache) =
        crate::webidl::core::v8_util::get_priv_val(scope, global, PRIV_SC_INTRINSICS)
            .and_then(as_obj)
    {
        if let Some(v) = get_prop(scope, cache, name).filter(|v| !v.is_undefined()) {
            return Some(v);
        }
    }
    get_prop(scope, global, name).filter(|v| !v.is_undefined())
}

pub(crate) fn sc_intrinsic_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    sc_intrinsic_val(scope, global, name).and_then(as_fn)
}

pub(crate) fn sc_intrinsic_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    sc_intrinsic_val(scope, global, name).and_then(as_obj)
}

pub(crate) fn mint_image_bitmap_dims<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    width: f64,
    height: f64,
) -> Option<Local<'s, v8::Object>> {
    let bmp = crate::webidl::window::console_img::alloc_image_bitmap_raw(scope, global)?;
    let slot = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, bmp);
    let wv = v8::Number::new(scope, width);
    let hv = v8::Number::new(scope, height);
    set_prop(scope, slot, "width", wv.into());
    set_prop(scope, slot, "height", hv.into());
    Some(bmp)
}

pub(crate) fn neuter_image_bitmap(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) {
    crate::webidl::core::v8_util::set_priv_bool(scope, src, PRIV_IB_DETACHED, true);
    let slot = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, src);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, slot, "width", z.into());
    set_prop(scope, slot, "height", z.into());
}

pub(crate) fn neuter_offscreen_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Object>,
) {
    crate::webidl::core::v8_util::set_priv_bool(scope, src, PRIV_OC_DETACHED, true);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, src, "width", z.into());
    set_prop(scope, src, "height", z.into());
}

webidl_cb!(fn cb_transfer_rs_on_read(scope, args) -> Option<()> {
    let ctrl = as_obj(args.data())?;
    let r = args.get(0);
    if let Some(ro) = as_obj(r) {
        if prop_bool(scope, ro, "done") {
            let _ = call_method(scope, ctrl, "close", &[]);
            return None;
        }
        let val = get_prop(scope, ro, "value").unwrap_or_else(|| v8::undefined(scope).into());
        let _ = call_method(scope, ctrl, "enqueue", &[val]);
    } else {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = call_method(scope, ctrl, "enqueue", &[undef]);
    }
});

webidl_cb!(fn cb_transfer_rs_on_err(scope, args) -> Option<()> {
    let ctrl = as_obj(args.data())?;
    let err = args.get(0);
    let _ = call_method(scope, ctrl, "error", &[err]);
});

webidl_cb!(fn cb_transfer_rs_pull(scope, args, mut rv) -> Option<()> {
    let reader = as_obj(args.data())?;
    let ctrl = args.get(0);
    let prom = call_method(scope, reader, "read", &[])?;
    if let Some(po) = as_obj(prom) {
        let on_ok = mk_fn(scope, cb_transfer_rs_on_read, "", 1, ctrl);
        let on_err = mk_fn(scope, cb_transfer_rs_on_err, "", 1, ctrl);
        if let Some(chained) = call_method(scope, po, "then", &[on_ok.into(), on_err.into()]) {
            rv.set(chained);
            return None;
        }
    }
    rv.set(prom);
});

webidl_cb!(fn cb_transfer_rs_cancel(scope, args, mut rv) -> Option<()> {
    let reader = as_obj(args.data())?;
    let res = if args.length() > 0 {
        let reason = args.get(0);
        call_method(scope, reader, "cancel", &[reason])
    } else {
        call_method(scope, reader, "cancel", &[])
    };
    rv_opt(&mut rv, res);
});

pub(crate) fn transfer_readable_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let rs_ctor = sc_intrinsic_fn(scope, global, "ReadableStream")?;
    let reader = call_method(scope, src, "getReader", &[]).and_then(as_obj)?;
    let source = v8::Object::new(scope);
    let pull_f = mk_fn(scope, cb_transfer_rs_pull, "pull", 1, reader.into());
    let cancel_f = mk_fn(scope, cb_transfer_rs_cancel, "cancel", 1, reader.into());
    set_prop(scope, source, "pull", pull_f.into());
    set_prop(scope, source, "cancel", cancel_f.into());
    rs_ctor.new_instance(scope, &[source.into()])
}

pub(crate) fn structured_clone_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    structured_clone_with_transfer(scope, global, value, None, false)
}

pub(crate) fn structured_clone_with_transfer_ports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    crate::worker_wire::clone_in_realm_with_transfer_ports(
        scope,
        global,
        value,
        transfer_or_opts,
        allow_seq,
    )
}

pub(crate) fn structured_clone_with_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<Local<'s, v8::Value>> {
    structured_clone_with_transfer_ports(scope, global, value, transfer_or_opts, allow_seq)
        .map(|(c, _)| c)
}

webidl_cb!(pub(crate) fn cb_structured_clone(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "structuredClone",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let opts = (args.length() >= 2).then(|| args.get(1));
    rv_opt(
        &mut rv,
        structured_clone_with_transfer(scope, global, args.get(0), opts, false),
    );
});

pub fn install_structured_clone(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "structuredClone") {
        if existing.boolean_value(scope) {
            return;
        }
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f = mk_fn(scope, cb_structured_clone, "structuredClone", 1, undef);
    set_prop(scope, global, "structuredClone", f.into());
}
