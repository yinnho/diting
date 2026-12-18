//! Phase D1h: `structuredClone` helpers split out of `clone_worker_d1h.rs`.

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue,
    ValueDeserializerHelper, ValueSerializerHelper,
};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::dom_wrap_sel_d1h::mk_fn;

const PRIV_SC_INTRINSICS: &str = "diting:sc_intrinsics";
const PRIV_SC_TRANSFER_RS: &str = "diting:sc_transfer_rs";
pub(crate) const PRIV_IB_DETACHED: &str = "diting:ib_detached";
pub(crate) const PRIV_OC_DETACHED: &str = "diting:oc_detached";

const CACHED_INTRINSICS: &[&str] = &[
    "ArrayBuffer",
    "DataView",
    "RegExp",
    "Boolean",
    "Number",
    "String",
    "Object",
    "Error",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "File",
    "Blob",
    "FileList",
    "_makeFileList",
    "MessagePort",
    "ImageData",
    "ImageBitmap",
    "OffscreenCanvas",
    "Uint8ClampedArray",
    "ReadableStream",
    "Node",
    "DOMException",
    "__diting_ctorMint",
    "__diting_liftSlot",
    "FormData",
    "Navigator",
    "Location",
    "Worker",
    "SharedWorker",
    "XMLHttpRequest",
    "MessageChannel",
    "AbortController",
    "AbortSignal",
    "Event",
    "EventTarget",
    "PerformanceEntry",
    "PerformanceObserver",
    "PerformanceObserverEntryList",
];

/// Snapshot all realm intrinsic constructors used by `structuredClone` onto a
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
    super::v8_util::set_priv_val(scope, global, PRIV_SC_INTRINSICS, cache.into());
}

fn sc_intrinsic_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cache) = super::v8_util::get_priv_val(scope, global, PRIV_SC_INTRINSICS)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    sc_intrinsic_val(scope, global, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

pub(crate) fn sc_intrinsic_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    sc_intrinsic_val(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

struct ScSerializerDelegate;

impl v8::ValueSerializerImpl for ScSerializerDelegate {
    fn throw_data_clone_error<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        message: Local<'s, v8::String>,
    ) {
        let msg = message.to_rust_string_lossy(scope);
        throw_dom_exception(scope, &msg, "DataCloneError");
    }
}

struct ScSabSerializerDelegate;

impl v8::ValueSerializerImpl for ScSabSerializerDelegate {
    fn throw_data_clone_error<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        message: Local<'s, v8::String>,
    ) {
        let msg = message.to_rust_string_lossy(scope);
        throw_dom_exception(scope, &msg, "DataCloneError");
    }

    fn get_shared_array_buffer_id<'s>(
        &self,
        _scope: &mut v8::PinScope<'s, '_>,
        _shared_array_buffer: Local<'s, v8::SharedArrayBuffer>,
    ) -> Option<u32> {
        Some(0)
    }
}

struct ScDeserializerDelegate;
impl v8::ValueDeserializerImpl for ScDeserializerDelegate {}

fn clone_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buf: Local<'s, v8::ArrayBuffer>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    let bv: Local<v8::Value> = buf.into();
    if seen.has(scope, bv).unwrap_or(false) {
        return seen.get(scope, bv);
    }
    if buf.was_detached() {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': An ArrayBuffer is detached and could not be cloned.",
            "DataCloneError",
        );
        return None;
    }
    let ctx = scope.get_current_context();
    let ser = v8::ValueSerializer::new(scope, Box::new(ScSerializerDelegate));
    ser.write_header();
    ser.write_value(ctx, bv)?;
    let bytes = ser.release();
    let deser = v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), &bytes);
    deser.read_header(ctx)?;
    let copy = deser.read_value(ctx)?;
    let _ = seen.set(scope, bv, copy);
    Some(copy)
}

fn clone_array_buffer_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    obj: Local<'s, v8::Object>,
    view: Local<'s, v8::ArrayBufferView>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    let ctx = scope.get_current_context();
    if let Some(ab) = view.buffer(scope) {
        if ab.was_detached() {
            throw_dom_exception(
                scope,
                "Failed to execute 'structuredClone': An ArrayBuffer is detached and could not be cloned.",
                "DataCloneError",
            );
            return None;
        }
        // Serialize the view via V8's native ValueSerializer referencing `ab`
        // as transfer id 0 so V8 natively validates OOB views (throwing
        // DataCloneError via our delegate) and preserves the exact
        // `is_length_tracking` bit & intrinsic TypedArray/DataView subclass.
        let ser = v8::ValueSerializer::new(scope, Box::new(ScSerializerDelegate));
        ser.write_header();
        ser.transfer_array_buffer(0, ab);
        ser.write_value(ctx, value)?;
        let bytes = ser.release();

        let cloned_ab_v = clone_array_buffer(scope, ab, seen)?;
        let cloned_ab = Local::<v8::ArrayBuffer>::try_from(cloned_ab_v).ok()?;
        let deser = v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), &bytes);
        deser.read_header(ctx)?;
        deser.transfer_array_buffer(0, cloned_ab);
        let copy = deser.read_value(ctx)?;
        let _ = seen.set(scope, value, copy);
        return Some(copy);
    }

    // SharedArrayBuffer-backed view
    let sab_v = get_prop(scope, obj, "buffer").filter(|v| v.is_shared_array_buffer())?;
    if !is_cross_origin_isolated(scope, global) {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': SharedArrayBuffer transfer requires cross-origin isolation.",
            "DataCloneError",
        );
        return None;
    }
    let sab = Local::<v8::SharedArrayBuffer>::try_from(sab_v).ok()?;
    let ser = v8::ValueSerializer::new(scope, Box::new(ScSabSerializerDelegate));
    ser.write_header();
    ser.write_value(ctx, value)?;
    let bytes = ser.release();
    let deser = v8::ValueDeserializer::new(scope, Box::new(ScDeserializerDelegate), &bytes);
    deser.read_header(ctx)?;
    deser.transfer_shared_array_buffer(0, sab);
    let copy = deser.read_value(ctx)?;
    let _ = seen.set(scope, value, copy);
    Some(copy)
}

fn is_cross_origin_isolated(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "crossOriginIsolated").is_some_and(|v| v.boolean_value(scope))
}

fn mint_cloned_image_bitmap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ib_ctor = sc_intrinsic_fn(scope, global, "ImageBitmap")?;
    let mint = sc_intrinsic_val(scope, global, "__diting_ctorMint")
        .unwrap_or_else(|| v8::undefined(scope).into());
    let bmp = ib_ctor.new_instance(scope, &[mint])?;
    let w = get_prop(scope, src, "width")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let h = get_prop(scope, src, "height")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if let Some(lift) = sc_intrinsic_fn(scope, global, "__diting_liftSlot") {
        if let Some(slot) = lift
            .call(scope, global.into(), &[bmp.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let wv = v8::Number::new(scope, w);
            let hv = v8::Number::new(scope, h);
            set_prop(scope, slot, "width", wv.into());
            set_prop(scope, slot, "height", hv.into());
        }
    }
    Some(bmp)
}

fn neuter_image_bitmap(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) {
    super::v8_util::set_priv_bool(scope, src, PRIV_IB_DETACHED, true);
    if let Some(lift) = sc_intrinsic_fn(scope, global, "__diting_liftSlot") {
        if let Some(slot) = lift
            .call(scope, global.into(), &[src.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, slot, "width", z.into());
            set_prop(scope, slot, "height", z.into());
        }
    }
}

fn mint_transferred_offscreen_canvas<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let oc_ctor = sc_intrinsic_fn(scope, global, "OffscreenCanvas")?;
    let w = get_prop(scope, src, "width").unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    let h = get_prop(scope, src, "height").unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    oc_ctor.new_instance(scope, &[w, h])
}

fn transfer_readable_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let rs_ctor = sc_intrinsic_fn(scope, global, "ReadableStream")?;
    let helper = match super::v8_util::get_priv_val(scope, global, PRIV_SC_TRANSFER_RS)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let fc = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let body = v8_str(
                scope,
                "const reader = orig.getReader();\
                 return new RS({\
                   pull(c) {\
                     return reader.read().then(r => {\
                       if (r && r.done) { c.close(); } else { c.enqueue(r ? r.value : undefined); }\
                     }, e => { c.error(e); });\
                   },\
                   cancel(reason) { return reader.cancel(reason); }\
                 });",
            );
            let p1 = v8_str(scope, "RS");
            let p2 = v8_str(scope, "orig");
            let f = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &[p1.into(), p2.into(), body.into()])
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            })?;
            super::v8_util::set_priv_val(scope, global, PRIV_SC_TRANSFER_RS, f.into());
            f
        }
    };
    helper
        .call(scope, global.into(), &[rs_ctor.into(), src.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn structured_clone_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    structured_clone_with_transfer(scope, global, value, None, false)
}

#[derive(Default)]
struct TransferSet<'s> {
    abs: Vec<Local<'s, v8::ArrayBuffer>>,
    ports: Vec<Local<'s, v8::Object>>,
    image_bitmaps: Vec<Local<'s, v8::Object>>,
    offscreen_canvases: Vec<Local<'s, v8::Object>>,
    readable_streams: Vec<Local<'s, v8::Object>>,
}

fn collect_transfer_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw_opt: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<TransferSet<'s>> {
    let Some(raw) = raw_opt.filter(|v| !v.is_null_or_undefined()) else {
        return Some(TransferSet::default());
    };
    let Ok(obj) = Local::<v8::Object>::try_from(raw) else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': Second argument is not an object.",
        );
        return None;
    };
    let iter_sym = v8::Symbol::get_iterator(scope);
    let seq_val: Local<v8::Value> = if allow_seq
        && obj
            .get(scope, iter_sym.into())
            .is_some_and(|m| m.is_function())
    {
        obj.into()
    } else {
        let tk = v8_str(scope, "transfer");
        let tv = obj.get(scope, tk.into())?;
        if tv.is_undefined() {
            return Some(TransferSet::default());
        }
        tv
    };
    let Ok(seq_obj) = Local::<v8::Object>::try_from(seq_val) else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': transfer list is not iterable.",
        );
        return None;
    };
    let Some(iter_fn) = seq_obj
        .get(scope, iter_sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': transfer list is not iterable.",
        );
        return None;
    };
    let iter_obj = iter_fn
        .call(scope, seq_obj.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mp_ctor = sc_intrinsic_fn(scope, global, "MessagePort");
    let ib_ctor = sc_intrinsic_fn(scope, global, "ImageBitmap");
    let oc_ctor = sc_intrinsic_fn(scope, global, "OffscreenCanvas");
    let rs_ctor = sc_intrinsic_fn(scope, global, "ReadableStream");
    let seen_tx = v8::Set::new(scope);
    let mut tx = TransferSet::default();
    const MAX_TRANSFER_LIST: usize = 4096;
    let mut count = 0usize;
    loop {
        if (count & 0xff) == 0 && scope.is_execution_terminating() {
            return None;
        }
        let step = call_method(scope, iter_obj, "next", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
            break;
        }
        count += 1;
        if count > MAX_TRANSFER_LIST {
            let msg = v8_str(
                scope,
                "Failed to execute 'structuredClone': Transfer list exceeds maximum length.",
            );
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return None;
        }
        let item = get_prop(scope, step, "value")?;
        if !item.is_object() || item.is_null() {
            super::convert::throw_type_error(
                scope,
                "Failed to execute 'structuredClone': Transfer list item is not an object.",
            );
            return None;
        }
        if seen_tx.has(scope, item).unwrap_or(false) {
            throw_dom_exception(
                scope,
                "Failed to execute 'structuredClone': Transfer list contains duplicate transferable.",
                "DataCloneError",
            );
            return None;
        }
        let _ = seen_tx.add(scope, item);
        if !item.is_shared_array_buffer() {
            if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(item) {
                if ab.was_detached() {
                    throw_dom_exception(
                        scope,
                        "Failed to execute 'structuredClone': ArrayBuffer in transfer list is already detached.",
                        "DataCloneError",
                    );
                    return None;
                }
                tx.abs.push(ab);
                continue;
            }
        }
        if let Some(mpc) = mp_ctor {
            if item.instance_of(scope, mpc.into()).unwrap_or(false) {
                if let Ok(po) = Local::<v8::Object>::try_from(item) {
                    if super::message_port_d1k::is_port_neutered(scope, global, po) {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': MessagePort in transfer list is already detached.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.ports.push(po);
                    continue;
                }
            }
        }
        if let Some(ibc) = ib_ctor {
            if item.instance_of(scope, ibc.into()).unwrap_or(false) {
                if let Ok(ibo) = Local::<v8::Object>::try_from(item) {
                    if super::v8_util::get_priv_bool(scope, ibo, PRIV_IB_DETACHED) {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': ImageBitmap in transfer list is already detached.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.image_bitmaps.push(ibo);
                    continue;
                }
            }
        }
        if let Some(occ) = oc_ctor {
            if item.instance_of(scope, occ.into()).unwrap_or(false) {
                if let Ok(oco) = Local::<v8::Object>::try_from(item) {
                    let has_ctx =
                        get_prop(scope, oco, "_ctx").is_some_and(|v| !v.is_null_or_undefined());
                    if super::v8_util::get_priv_bool(scope, oco, PRIV_OC_DETACHED) || has_ctx {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': OffscreenCanvas in transfer list cannot be transferred.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.offscreen_canvases.push(oco);
                    continue;
                }
            }
        }
        if let Some(rsc) = rs_ctor {
            if item.instance_of(scope, rsc.into()).unwrap_or(false) {
                if let Ok(rso) = Local::<v8::Object>::try_from(item) {
                    let locked =
                        get_prop(scope, rso, "locked").is_some_and(|v| v.boolean_value(scope));
                    if locked {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'structuredClone': ReadableStream in transfer list is locked.",
                            "DataCloneError",
                        );
                        return None;
                    }
                    tx.readable_streams.push(rso);
                    continue;
                }
            }
        }
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': Value in transfer list is not transferable.",
            "DataCloneError",
        );
        return None;
    }
    Some(tx)
}

pub(crate) fn structured_clone_with_transfer_ports<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Array>)> {
    let tx = collect_transfer_list(scope, global, transfer_or_opts, allow_seq)?;
    let seen = v8::Map::new(scope);
    let mut port_pairs: Vec<(Local<'s, v8::Object>, Local<'s, v8::Object>)> =
        Vec::with_capacity(tx.ports.len());
    for port in &tx.ports {
        let new_port = super::message_port_d1k::mint_transferred_port(scope, global, *port)?;
        let pv: Local<v8::Value> = (*port).into();
        let _ = seen.set(scope, pv, new_port.into());
        port_pairs.push((*port, new_port));
    }
    for ib in &tx.image_bitmaps {
        let new_ib = mint_cloned_image_bitmap(scope, global, *ib)?;
        let _ = seen.set(scope, (*ib).into(), new_ib.into());
    }
    for oc in &tx.offscreen_canvases {
        let new_oc = mint_transferred_offscreen_canvas(scope, global, *oc)?;
        let _ = seen.set(scope, (*oc).into(), new_oc.into());
    }
    for rs in &tx.readable_streams {
        let new_rs = transfer_readable_stream(scope, global, *rs)?;
        let _ = seen.set(scope, (*rs).into(), new_rs.into());
    }
    let cloned = structured_clone_rec(scope, global, value, seen, 0)?;
    for ab in tx.abs {
        let _ = ab.detach(None);
    }
    for ib in tx.image_bitmaps {
        neuter_image_bitmap(scope, global, ib);
    }
    for oc in tx.offscreen_canvases {
        super::v8_util::set_priv_bool(scope, oc, PRIV_OC_DETACHED, true);
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, oc, "width", z.into());
        set_prop(scope, oc, "height", z.into());
    }
    super::message_port_d1k::commit_port_transfers(scope, global, &port_pairs);
    let ports_arr = v8::Array::new(scope, port_pairs.len() as i32);
    for (idx, (_, new_port)) in port_pairs.iter().enumerate() {
        ports_arr.set_index(scope, idx as u32, (*new_port).into());
    }
    Some((cloned, ports_arr))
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

const MAX_CLONE_DEPTH: usize = 256;

/// Non-recursive built-in leaf clone & uncloneable-platform-object rejection.
/// Kept `#[inline(never)]` so recursive `structured_clone_rec` frames stay tiny
/// and cannot exhaust the native stack before `MAX_CLONE_DEPTH`.
/// Returns `None` if `value` is not handled here (fall through to Map/Set/Object),
/// `Some(Some(v))` if cloned, or `Some(None)` if an exception was thrown.
#[inline(never)]
fn try_clone_builtin_leaf<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    obj: Local<'s, v8::Object>,
    seen: Local<'_, v8::Map>,
    depth: usize,
) -> Option<Option<Local<'s, v8::Value>>> {
    // ArrayBufferView (DataView / TypedArray)
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value) {
        return Some(clone_array_buffer_view(
            scope, global, value, obj, view, seen,
        ));
    }

    // ArrayBuffer
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(value) {
        return Some(clone_array_buffer(scope, ab, seen));
    }

    // SharedArrayBuffer
    if value.is_shared_array_buffer() {
        if !is_cross_origin_isolated(scope, global) {
            throw_dom_exception(
                scope,
                "Failed to execute 'structuredClone': SharedArrayBuffer cannot be cloned without cross-origin isolation.",
                "DataCloneError",
            );
            return Some(None);
        }
        return Some(Some(value));
    }

    // OPFS FileSystemHandle (FileSystemFileHandle / FileSystemDirectoryHandle)
    if let Some(cloned_h) = super::opfs_d1q::try_clone_opfs_handle(scope, global, obj) {
        let _ = seen.set(scope, value, cloned_h);
        return Some(Some(cloned_h));
    }

    // FileList
    if let Some(fl_ctor) = sc_intrinsic_obj(scope, global, "FileList") {
        if value.instance_of(scope, fl_ctor).unwrap_or(false) {
            let len = get_prop(scope, obj, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let items = v8::Array::new(scope, len as i32);
            for i in 0..len {
                if let Some(item) = obj.get_index(scope, i) {
                    let Some(cl) = structured_clone_rec(scope, global, item, seen, depth + 1)
                    else {
                        return Some(None);
                    };
                    items.set_index(scope, i, cl);
                }
            }
            let Some(mk_fl) = sc_intrinsic_fn(scope, global, "_makeFileList") else {
                return Some(None);
            };
            let Some(copy) = mk_fl.call(scope, global.into(), &[items.into()]) else {
                return Some(None);
            };
            let _ = seen.set(scope, value, copy);
            return Some(Some(copy));
        }
    }

    // File
    if let Some(file_ctor) = sc_intrinsic_fn(scope, global, "File") {
        if value.instance_of(scope, file_ctor.into()).unwrap_or(false) {
            let bytes = get_prop(scope, obj, "_bytes")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| {
                    let ab = v8::ArrayBuffer::new(scope, 0);
                    v8::Uint8Array::new(scope, ab, 0, 0).unwrap().into()
                });
            let parts = v8::Array::new(scope, 1);
            parts.set_index(scope, 0, bytes);
            let nm = get_prop(scope, obj, "name")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            let opts = v8::Object::new(scope);
            let tp = get_prop(scope, obj, "type")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, opts, "type", tp);
            if let Some(lm) = get_prop(scope, obj, "lastModified") {
                set_prop(scope, opts, "lastModified", lm);
            }
            let Some(copy) = file_ctor.new_instance(scope, &[parts.into(), nm, opts.into()]) else {
                return Some(None);
            };
            let _ = seen.set(scope, value, copy.into());
            return Some(Some(copy.into()));
        }
    }

    // Blob
    if let Some(blob_ctor) = sc_intrinsic_fn(scope, global, "Blob") {
        if value.instance_of(scope, blob_ctor.into()).unwrap_or(false) {
            let bytes = get_prop(scope, obj, "_bytes")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| {
                    let ab = v8::ArrayBuffer::new(scope, 0);
                    v8::Uint8Array::new(scope, ab, 0, 0).unwrap().into()
                });
            let parts = v8::Array::new(scope, 1);
            parts.set_index(scope, 0, bytes);
            let opts = v8::Object::new(scope);
            let tp = get_prop(scope, obj, "type")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, opts, "type", tp);
            let Some(copy) = blob_ctor.new_instance(scope, &[parts.into(), opts.into()]) else {
                return Some(None);
            };
            let _ = seen.set(scope, value, copy.into());
            return Some(Some(copy.into()));
        }
    }

    // ImageBitmap (serializable & transferable)
    if let Some(ib_ctor) = sc_intrinsic_obj(scope, global, "ImageBitmap") {
        if value.instance_of(scope, ib_ctor).unwrap_or(false) {
            if super::v8_util::get_priv_bool(scope, obj, PRIV_IB_DETACHED) {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'structuredClone': ImageBitmap is detached.",
                    "DataCloneError",
                );
                return Some(None);
            }
            let Some(copy) = mint_cloned_image_bitmap(scope, global, obj) else {
                return Some(None);
            };
            let _ = seen.set(scope, value, copy.into());
            return Some(Some(copy.into()));
        }
    }

    // Date
    if let Ok(dt) = Local::<v8::Date>::try_from(value) {
        let ms = dt.value_of();
        let Some(copy) = v8::Date::new(scope, ms) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy.into());
        return Some(Some(copy.into()));
    }

    // RegExp
    if value.is_reg_exp() {
        let Some(re_ctor) = sc_intrinsic_fn(scope, global, "RegExp") else {
            return Some(None);
        };
        let src = get_prop(scope, obj, "source").unwrap_or_else(|| v8_str(scope, "").into());
        let fl = get_prop(scope, obj, "flags").unwrap_or_else(|| v8_str(scope, "").into());
        let Some(copy) = re_ctor.new_instance(scope, &[src, fl]) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy.into());
        return Some(Some(copy.into()));
    }

    // ImageData
    if let Some(cloned_id) =
        super::worker_net_d1m::try_clone_imagedata(scope, global, obj, value, seen)
    {
        return Some(Some(cloned_id));
    }

    // Reject DOM Nodes, Window objects, un-transferred MessagePorts / OffscreenCanvas /
    // ReadableStream, and non-serializable platform objects.
    if obj.strict_equals(global.into())
        || get_prop(scope, obj, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
        || sc_intrinsic_obj(scope, global, "Node")
            .is_some_and(|nc| value.instance_of(scope, nc).unwrap_or(false))
        || sc_intrinsic_obj(scope, global, "MessagePort")
            .is_some_and(|mc| value.instance_of(scope, mc).unwrap_or(false))
        || sc_intrinsic_obj(scope, global, "OffscreenCanvas")
            .is_some_and(|oc| value.instance_of(scope, oc).unwrap_or(false))
        || sc_intrinsic_obj(scope, global, "ReadableStream")
            .is_some_and(|rs| value.instance_of(scope, rs).unwrap_or(false))
        || super::worker_net_d1m::is_uncloneable_platform_obj(scope, global, obj, value)
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': object could not be cloned.",
            "DataCloneError",
        );
        return Some(None);
    }

    None
}

#[inline(never)]
fn try_clone_hook_boxed_or_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    obj: Local<'s, v8::Object>,
    seen: Local<'_, v8::Map>,
    depth: usize,
) -> Option<Option<Local<'s, v8::Value>>> {
    // Platform clone hooks (before Error so native DOMException hits its hook!)
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    if let Some(tag_v) = obj.get(scope, sym_tag.into()) {
        if tag_v.is_string() {
            if let Some(hooks) = get_prop(scope, global, "__diting_clone_hooks")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(hook) = hooks
                    .get(scope, tag_v)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    return Some(hook.call(scope, hooks.into(), &[value, seen.into()]));
                }
            }
        }
    }

    // Boxed primitives (Boolean, Number, String, BigInt) per HTML StructuredSerialize
    if value.is_boolean_object() {
        let b = call_method(scope, obj, "valueOf", &[])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let bv = v8::Boolean::new(scope, b);
        let Some(ctor) = sc_intrinsic_fn(scope, global, "Boolean") else {
            return Some(None);
        };
        let Some(copy) = ctor.new_instance(scope, &[bv.into()]) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy.into());
        return Some(Some(copy.into()));
    }
    if value.is_number_object() {
        let n = call_method(scope, obj, "valueOf", &[])
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::NAN);
        let nv = v8::Number::new(scope, n);
        let Some(ctor) = sc_intrinsic_fn(scope, global, "Number") else {
            return Some(None);
        };
        let Some(copy) = ctor.new_instance(scope, &[nv.into()]) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy.into());
        return Some(Some(copy.into()));
    }
    if value.is_string_object() {
        let s = call_method(scope, obj, "valueOf", &[])
            .and_then(|v| v.to_string(scope))
            .unwrap_or_else(|| v8_str(scope, ""));
        let Some(ctor) = sc_intrinsic_fn(scope, global, "String") else {
            return Some(None);
        };
        let Some(copy) = ctor.new_instance(scope, &[s.into()]) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy.into());
        return Some(Some(copy.into()));
    }
    if value.is_big_int_object() {
        let bi = call_method(scope, obj, "valueOf", &[])
            .unwrap_or_else(|| v8::BigInt::new_from_i64(scope, 0).into());
        let Some(obj_fn) = sc_intrinsic_fn(scope, global, "Object") else {
            return Some(None);
        };
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let Some(copy) = obj_fn.call(scope, undef, &[bi]) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, copy);
        return Some(Some(copy));
    }

    // Error (HTML StructuredSerialize [[ErrorData]]: select standard intrinsic Error constructor)
    let is_err = value.is_native_error()
        || sc_intrinsic_obj(scope, global, "Error")
            .is_some_and(|ec| value.instance_of(scope, ec).unwrap_or(false));
    if is_err {
        let nm_str = get_prop(scope, obj, "name")
            .filter(|v| !v.is_undefined())
            .and_then(|v| {
                v8::tc_scope!(let tc, scope);
                v.to_string(tc).map(|s| s.to_rust_string_lossy(tc))
            })
            .unwrap_or_else(|| "Error".to_string());
        let ctor_name = match nm_str.as_str() {
            "EvalError" | "RangeError" | "ReferenceError" | "SyntaxError" | "TypeError"
            | "URIError" => nm_str.as_str(),
            _ => "Error",
        };
        let Some(ctor) = sc_intrinsic_fn(scope, global, ctor_name)
            .or_else(|| sc_intrinsic_fn(scope, global, "Error"))
        else {
            return Some(None);
        };
        let mk_str = v8_str(scope, "message");
        let has_own_msg = obj.has_own_property(scope, mk_str.into()).unwrap_or(false);
        let msg_opt =
            get_prop(scope, obj, "message").filter(|v| !v.is_undefined() && !v.is_symbol());
        let Some(e) = (if has_own_msg {
            let Some(ms) = msg_opt
                .unwrap_or_else(|| v8_str(scope, "").into())
                .to_string(scope)
            else {
                return Some(None);
            };
            ctor.new_instance(scope, &[ms.into()])
        } else if let Some(mv) = msg_opt {
            let Some(ms) = mv.to_string(scope) else {
                return Some(None);
            };
            if ms.length() == 0 {
                ctor.new_instance(scope, &[])
            } else {
                ctor.new_instance(scope, &[ms.into()])
            }
        } else {
            ctor.new_instance(scope, &[])
        }) else {
            return Some(None);
        };
        let _ = seen.set(scope, value, e.into());
        if let Some(st) = get_prop(scope, obj, "stack").filter(|v| !v.is_undefined()) {
            let sk = v8_str(scope, "stack");
            let mut d = v8::PropertyDescriptor::new_from_value_writable(st, true);
            d.set_enumerable(false);
            d.set_configurable(true);
            let _ = e.define_property(scope, sk.into(), &d);
        }
        let ck_str = v8_str(scope, "cause");
        if obj.has_own_property(scope, ck_str.into()).unwrap_or(false) {
            if let Some(cause) = obj.get(scope, ck_str.into()) {
                let Some(cc) = structured_clone_rec(scope, global, cause, seen, depth + 1) else {
                    return Some(None);
                };
                let mut d = v8::PropertyDescriptor::new_from_value_writable(cc, true);
                d.set_enumerable(false);
                d.set_configurable(true);
                let _ = e.define_property(scope, ck_str.into(), &d);
            }
        }
        return Some(Some(e.into()));
    }

    None
}

fn structured_clone_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    seen: Local<'_, v8::Map>,
    depth: usize,
) -> Option<Local<'s, v8::Value>> {
    if depth >= MAX_CLONE_DEPTH {
        let msg = v8_str(scope, "Maximum call stack size exceeded");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    if value.is_function()
        || value.is_symbol()
        || value.is_proxy()
        || value.is_promise()
        || value.is_weak_map()
        || value.is_weak_set()
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': value could not be cloned.",
            "DataCloneError",
        );
        return None;
    }
    if value.is_null() || !value.is_object() {
        return Some(value);
    }
    if seen.has(scope, value).unwrap_or(false) {
        return seen.get(scope, value);
    }
    let obj = Local::<v8::Object>::try_from(value).ok()?;

    if let Some(res) = try_clone_builtin_leaf(scope, global, value, obj, seen, depth) {
        return res;
    }

    // Map
    if let Ok(src_map) = Local::<v8::Map>::try_from(value) {
        let m = v8::Map::new(scope);
        let _ = seen.set(scope, value, m.into());
        let pairs = src_map.as_array(scope);
        let len = pairs.length();
        let mut i = 0;
        while i + 1 < len {
            let k = pairs.get_index(scope, i)?;
            let v = pairs.get_index(scope, i + 1)?;
            let ck = structured_clone_rec(scope, global, k, seen, depth + 1)?;
            let cv = structured_clone_rec(scope, global, v, seen, depth + 1)?;
            let _ = m.set(scope, ck, cv);
            i += 2;
        }
        return Some(m.into());
    }

    // Set
    if let Ok(src_set) = Local::<v8::Set>::try_from(value) {
        let s = v8::Set::new(scope);
        let _ = seen.set(scope, value, s.into());
        let items = src_set.as_array(scope);
        for i in 0..items.length() {
            let v = items.get_index(scope, i)?;
            let cv = structured_clone_rec(scope, global, v, seen, depth + 1)?;
            let _ = s.add(scope, cv);
        }
        return Some(s.into());
    }

    if let Some(res) = try_clone_hook_boxed_or_error(scope, global, value, obj, seen, depth) {
        return res;
    }

    // Plain object or Array (preserving sparse array `length` in O(1) per HTML
    // StructuredSerializeInternal).
    let out: Local<v8::Object> = if let Ok(src_arr) = Local::<v8::Array>::try_from(value) {
        let dst = v8::Array::new(scope, 0);
        let src_len = src_arr.length();
        if src_len > 0 {
            let lk = v8_str(scope, "length");
            let lv = v8::Integer::new_from_unsigned(scope, src_len);
            let _ = dst.set(scope, lk.into(), lv.into());
        }
        dst.into()
    } else {
        v8::Object::new(scope)
    };
    let _ = seen.set(scope, value, out.into());

    let args = v8::GetPropertyNamesArgsBuilder::new()
        .mode(v8::KeyCollectionMode::OwnOnly)
        .property_filter(v8::PropertyFilter::ONLY_ENUMERABLE)
        .build();
    if let Some(keys) = obj.get_own_property_names(scope, args) {
        for i in 0..keys.length() {
            let Some(kv) = keys.get_index(scope, i) else {
                continue;
            };
            if kv.is_symbol() {
                continue;
            }
            let val = obj.get(scope, kv)?;
            let cloned = structured_clone_rec(scope, global, val, seen, depth + 1)?;
            if let Some(kn) = kv.to_string(scope) {
                let _ = out.create_data_property(scope, kn.into(), cloned);
            } else {
                let _ = out.set(scope, kv, cloned);
            }
        }
    }

    Some(out.into())
}

pub(super) unsafe extern "C" fn cb_structured_clone(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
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
    if let Some(res) = structured_clone_with_transfer(scope, global, args.get(0), opts, false) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

pub fn install_structured_clone(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "structuredClone") {
        if existing.boolean_value(scope) {
            return;
        }
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f = mk_fn(scope, cb_structured_clone, "structuredClone", 1, undef);
    set_prop(scope, global, "structuredClone", f.into());
    super::finalize_ladders::mark_self_arity(scope, f, "Window", "structuredClone", 1, false);
}
